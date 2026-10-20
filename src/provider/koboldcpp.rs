use std::collections::HashMap;

use log::warn;
use serde_json::{Map, Value, json};

use super::{
    Adapter, ProviderKey, ServerTokens, Wire, endpoint, first_text, non_empty, parse_answer,
    render_text_completions_prompt, request_samplers, value,
};
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::{COLD_START_ESTIMATOR_MARGIN, Snapshot};
use crate::report::Chain;
use crate::runtime::{Connection, Result, counted, learned};

pub const KEY: ProviderKey = ProviderKey { name: "koboldcpp", label: "KoboldCPP" };

const MODEL_PREFIX: &str = "koboldcpp/";

const RENAMED: &[(&str, &str)] = &[
    ("dynamic_temperature_exponent", "dynatemp_exponent"),
    ("dynamic_temperature_range", "dynatemp_range"),
    ("grammar_string", "grammar"),
    ("ignore_eos_token", "bypass_eos"),
    ("max_tokens", "max_length"),
    ("mirostat_mode", "mirostat"),
    ("repetition_penalty", "rep_pen"),
    ("repetition_penalty_range", "rep_pen_range"),
    ("repetition_penalty_slope", "rep_pen_slope"),
    ("seed", "sampler_seed"),
    ("stop", "stop_sequence"),
    ("top_n_sigma", "nsigma"),
    ("typical_p", "typical"),
];

pub struct Koboldcpp;

fn decode_count(body: &str) -> Option<i64> {
    value(&parse_answer(body), "value").and_then(Value::as_i64)
}

fn token_count(connection: &Connection, text: &str) -> Result<Option<i64>> {
    let Some(url) = connection.url(EndpointIntent::TokenCount)? else {
        return Ok(None);
    };
    let body = connection.http_post(&url, &json!({"prompt": text}).to_string(), "Token count failed.")?;
    Ok(decode_count(&body))
}

fn count_offset(connection: &Connection, url: &str) -> Result<Option<i64>> {
    let runtime = connection.runtime;
    let kept = runtime.provider_state(KEY, |offsets: &mut HashMap<String, i64>| offsets.get(url).copied());
    if let Some(offset) = kept {
        return Ok(Some(offset));
    }
    let probe = token_count(connection, "")?;
    if let Some(offset) = probe {
        runtime.provider_state(KEY, |offsets: &mut HashMap<String, i64>| offsets.insert(url.to_owned(), offset));
    }
    Ok(probe)
}

impl Adapter for Koboldcpp {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::{Abort, CurrentModel, MaxContext, TextCompletions, TokenCount};
        Provider {
            key: KEY,
            category: ProviderCategory::SelfHosted,
            address: "127.0.0.1".to_owned(),
            port: Some(5001),
            ssl: false,
            endpoints: vec![
                endpoint(TextCompletions, "api/extra/generate/stream"),
                endpoint(CurrentModel, "api/v1/model"),
                endpoint(TokenCount, "api/extra/tokencount"),
                endpoint(Abort, "api/extra/abort"),
                endpoint(MaxContext, "api/extra/true_max_context_length"),
            ],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        &["address", "port"]
    }

    fn wire(&self, protocol: Protocol) -> Option<Wire> {
        (protocol == Protocol::TextCompletions).then_some(Wire { renamed: RENAMED, skipped: &[] })
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        let mut body: Map<String, Value> = request_samplers(&snapshot.inputs);
        body.insert("prompt".to_owned(), Value::String(render_text_completions_prompt(snapshot)));
        Value::Object(body).to_string()
    }

    fn parse_error(&self, json: &Value) -> String {
        let paths: &[&[&str]] = &[&["detail", "msg"], &["msg"], &["message"], &["error"], &["detail"]];
        first_text(json, paths).map_or_else(|| "KoboldCPP returned an error.".to_owned(), str::to_owned)
    }

    fn estimator_margin(&self, protocol: Protocol) -> i64 {
        match protocol {
            Protocol::TextCompletions => 0,
            Protocol::ChatCompletions => COLD_START_ESTIMATOR_MARGIN,
        }
    }

    fn provider_model(&self, connection: &Connection) -> Result<Option<String>> {
        let Some(url) = connection.url(EndpointIntent::CurrentModel)? else {
            return Ok(None);
        };
        let body = parse_answer(&connection.http_get(&url, "Model detection failed.")?);
        let model = non_empty(&body, "result").unwrap_or_default();
        let model = model.strip_prefix(MODEL_PREFIX).unwrap_or(model);
        Ok((!model.is_empty()).then(|| model.to_owned()))
    }

    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let url = connection.url(EndpointIntent::MaxContext).ok()??;
        let body = connection.http_get(&url, "Context window detection failed.");
        decode_count(&learned(body, "Fetching the context size")?)
    }

    fn server_tokens(&self) -> Option<ServerTokens> {
        Some(|connection, text, _| token_count(connection, text))
    }

    fn count_content_tokens(&self, connection: &Connection, text: &str) -> Option<i64> {
        if text.is_empty() {
            return None;
        }
        let count = || -> Result<Option<i64>> {
            let Some(url) = connection.url(EndpointIntent::TokenCount)? else {
                return Ok(None);
            };
            let Some(offset) = count_offset(connection, &url)? else {
                return Ok(None);
            };
            Ok(token_count(connection, text)?.map(|count| (count - offset).max(0)))
        };
        counted(count(), "Counting content with KoboldCPP").flatten()
    }

    fn abort_generation(&self, connection: &Connection) {
        if let Ok(Some(url)) = connection.url(EndpointIntent::Abort)
            && let Err(error) = connection.http_post(&url, "{}", "Abort failed.")
        {
            warn!("Asking KoboldCPP to abort failed: {}", Chain(&error));
        }
    }
}
