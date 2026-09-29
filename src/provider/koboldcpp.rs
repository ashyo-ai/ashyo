//! A self-hosted backend that counts exact prompts.

use std::collections::HashMap;

use log::warn;
use serde_json::{Map, Value, json};

use super::{
    Adapter, CredentialState, ProviderKey, endpoint, key_credential_state, non_empty, parse_answer,
    render_text_completions_prompt, request_samplers, value,
};
use crate::chat::{Message, ModelMessage};
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::{COLD_START_ESTIMATOR_MARGIN, Method, Snapshot, hash_context_content};
use crate::prompt::{Candidate, CandidateKind, Inputs};
use crate::report::Chain;
use crate::runtime::{Connection, Result, Runtime, counted, learned, stored_count};

pub const KEY: ProviderKey = ProviderKey("koboldcpp");

const MODEL_PREFIX: &str = "koboldcpp/";

/// Each as its sampler key and the name koboldcpp takes it under.
const SAMPLERS: &[(&str, &str)] = &[
    ("adaptive_decay", "adaptive_decay"),
    ("adaptive_target", "adaptive_target"),
    ("add_bos_token", "add_bos_token"),
    ("ban_eos_token", "ban_eos_token"),
    ("banned_tokens", "banned_tokens"),
    ("do_sample", "do_sample"),
    ("dry_allowed_length", "dry_allowed_length"),
    ("dry_base", "dry_base"),
    ("dry_multiplier", "dry_multiplier"),
    ("dry_penalty_last_n", "dry_penalty_last_n"),
    ("dry_sequence_breakers", "dry_sequence_breakers"),
    ("dynamic_temperature", "dynatemp"),
    ("dynamic_temperature_exponent", "dynatemp_exponent"),
    ("dynamic_temperature_max", "temp_max"),
    ("dynamic_temperature_min", "temp_min"),
    ("epsilon_cutoff", "epsilon_cutoff"),
    ("eta_cutoff", "eta_cutoff"),
    ("frequency_penalty", "frequency_penalty"),
    ("grammar_string", "grammar"),
    ("grammar_retain_state", "grammar_retain_state"),
    ("ignore_eos_token", "ignore_eos_token"),
    ("logit_bias", "logit_biases"),
    ("max_tokens", "max_length"),
    ("min_keep", "min_keep"),
    ("min_p", "min_p"),
    ("mirostat_mode", "mirostat"),
    ("mirostat_eta", "mirostat_eta"),
    ("mirostat_tau", "mirostat_tau"),
    ("num_beams", "num_beams"),
    ("presence_penalty", "presence_penalty"),
    ("render_special", "render_special"),
    ("repetition_penalty", "rep_pen"),
    ("repetition_penalty_decay", "rep_pen_decay"),
    ("repetition_penalty_range", "rep_pen_range"),
    ("repetition_penalty_size", "rep_pen_size"),
    ("repetition_penalty_slope", "rep_pen_slope"),
    ("sampler_order", "sampler_order"),
    ("seed", "sampler_seed"),
    ("skip_special_tokens", "skip_special_tokens"),
    ("skew", "skew"),
    ("smoothing_curve", "smoothing_curve"),
    ("smoothing_factor", "smoothing_factor"),
    (
        "spaces_between_special_tokens",
        "spaces_between_special_tokens",
    ),
    ("stop", "stop_sequence"),
    ("temperature", "temperature"),
    ("tfs", "tfs"),
    ("top_a", "top_a"),
    ("top_k", "top_k"),
    ("top_n_sigma", "nsigma"),
    ("top_p", "top_p"),
    ("trim_stop", "trim_stop"),
    ("typical_p", "typical"),
    ("xtc_probability", "xtc_probability"),
    ("xtc_threshold", "xtc_threshold"),
];

/// Learned counts, per runtime.
#[derive(Default)]
struct Counts {
    /// What koboldcpp counts for empty text, included in its text counts, by token-count URL.
    offsets: HashMap<String, i64>,
    /// By token-count URL and content hash.
    fragments: HashMap<(String, String), i64>,
}

pub struct Koboldcpp;

/// Tries `detail`'s message, then non-empty string `msg`/`message`/`error`, then string `detail`.
fn parse_error(json: &Value) -> String {
    let detail = value(json, "detail");
    let message = detail
        .and_then(|detail| value(detail, "msg"))
        .or_else(|| value(json, "msg"))
        .or_else(|| value(json, "message"))
        .or_else(|| value(json, "error"));
    match (message.and_then(Value::as_str), detail) {
        (Some(message), _) if !message.is_empty() => message.to_owned(),
        (_, Some(Value::String(detail))) => detail.clone(),
        _ => "KoboldCPP returned an error.".to_owned(),
    }
}

fn encode_text_request(snapshot: &Snapshot) -> String {
    let mut body: Map<String, Value> = request_samplers(&snapshot.inputs);
    body.insert(
        "prompt".to_owned(),
        Value::String(render_text_completions_prompt(snapshot)),
    );
    Value::Object(body).to_string()
}

fn encode_token_count(prompt: &str) -> String {
    json!({"prompt": prompt}).to_string()
}

fn decode_count(body: &str) -> Option<i64> {
    value(&parse_answer(body), "value").and_then(Value::as_i64)
}

/// None when stripping KoboldCPP's prefix leaves nothing.
fn decode_current_model(body: &str) -> Option<String> {
    let body = parse_answer(body);
    let model = non_empty(&body, "result").unwrap_or_default();
    let model = model.strip_prefix(MODEL_PREFIX).unwrap_or(model);
    (!model.is_empty()).then(|| model.to_owned())
}

/// None when koboldcpp answers without a count.
fn token_count(connection: &Connection, text: &str) -> Result<Option<i64>> {
    let Some(url) = connection.url(EndpointIntent::TokenCount)? else {
        return Ok(None);
    };
    let body = connection.http_post(&url, &encode_token_count(text), "Token count failed.")?;
    Ok(decode_count(&body))
}

/// Asked once and kept.
fn count_offset(connection: &Connection, url: &str) -> Result<Option<i64>> {
    let runtime = connection.runtime;
    let kept = runtime.provider_state(KEY, |counts: &mut Counts| counts.offsets.get(url).copied());
    if let Some(offset) = kept {
        return Ok(Some(offset));
    }
    let probe = token_count(connection, "")?;
    if let Some(offset) = probe {
        runtime.provider_state(KEY, |counts: &mut Counts| {
            counts.offsets.insert(url.to_owned(), offset)
        });
    }
    Ok(probe)
}

/// Kept per token-count URL and content; nothing for empty text.
fn count_fragment_tokens(connection: &Connection, text: &str) -> Option<i64> {
    if text.is_empty() {
        return Some(0);
    }
    let url = connection.url(EndpointIntent::TokenCount).ok()??;
    let key = (url, hash_context_content(text));
    let runtime = connection.runtime;
    let kept = runtime.provider_state(KEY, |counts: &mut Counts| {
        counts.fragments.get(&key).copied()
    });
    if let Some(count) = kept {
        return Some(count);
    }
    let count = Koboldcpp.count_content_tokens(connection, text)?;
    runtime.provider_state(KEY, |counts: &mut Counts| {
        counts.fragments.insert(key, count)
    });
    Some(count)
}

impl Adapter for Koboldcpp {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn label(&self) -> &'static str {
        "KoboldCPP"
    }

    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState {
        key_credential_state(KEY, runtime, account)
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::*;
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

    fn supported_samplers(&self, protocol: Protocol) -> &'static [(&'static str, &'static str)] {
        match protocol {
            Protocol::TextCompletions => SAMPLERS,
            Protocol::ChatCompletions => &[],
        }
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        encode_text_request(snapshot)
    }

    fn parse_error(&self, json: &Value) -> String {
        parse_error(json)
    }

    /// No margin for text completions, whose backend counts the exact prompt.
    fn estimator_margin(&self, protocol: Protocol) -> i64 {
        match protocol {
            Protocol::TextCompletions => 0,
            Protocol::ChatCompletions => COLD_START_ESTIMATOR_MARGIN,
        }
    }

    /// The one koboldcpp reports it loaded.
    fn provider_model(&self, connection: &Connection) -> Result<Option<String>> {
        let Some(url) = connection.url(EndpointIntent::CurrentModel)? else {
            return Ok(None);
        };
        let body = connection.http_get(&url, "Model detection failed.")?;
        Ok(decode_current_model(&body))
    }

    /// The window koboldcpp reports.
    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let url = connection.url(EndpointIntent::MaxContext).ok()??;
        let body = connection.http_get(&url, "Context window detection failed.");
        decode_count(&learned(body, "Fetching the context size")?)
    }

    /// Koboldcpp's count less its empty-text count; none for empty text or when counting fails.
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

    /// As the text-completions prompt renders the candidate, surrounding fragments included.
    fn count_item(
        &self,
        connection: &Connection,
        inputs: &Inputs,
        items: &[Candidate],
        index: usize,
    ) -> Option<i64> {
        let instruct = inputs.instruct.as_ref()?;
        let item = &items[index];
        if item.kind == CandidateKind::ChatMessage {
            let message: &Message = item.source_message.as_ref()?;
            let content = connection.resolve_content_tokens(message)?;
            let (prefix, suffix) = instruct.render_message_parts(inputs, item);
            let prefix = count_fragment_tokens(connection, &prefix)?;
            let suffix = count_fragment_tokens(connection, &suffix)?;
            Some(prefix + content + suffix)
        } else if item.kind.is_context_row() {
            count_fragment_tokens(connection, &inputs.render_context_row_item(items, index)?)
        } else {
            count_fragment_tokens(connection, &instruct.render_message(inputs, item))
        }
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt = render_text_completions_prompt(snapshot);
        if prompt.is_empty() {
            return None;
        }
        let count = counted(token_count(connection, &prompt), "Counting the prompt")??;
        Some((count, Method::TokenCount))
    }

    fn abort_generation(&self, connection: &Connection) {
        if let Ok(Some(url)) = connection.url(EndpointIntent::Abort)
            && let Err(error) = connection.http_post(&url, "{}", "Abort failed.")
        {
            warn!("Asking KoboldCPP to abort failed: {}", Chain(&error));
        }
    }

    /// Koboldcpp reports no usage, so the content and reasoning are counted.
    fn finalize(
        &self,
        connection: &Connection,
        message: &mut ModelMessage,
        _reasoning_tokens_base: u64,
        _snapshot: &Snapshot,
    ) -> Result<()> {
        let count = |text: &str| -> Result<u64> {
            if text.is_empty() {
                return Ok(0);
            }
            Ok(stored_count(token_count(connection, text)?.unwrap_or(0)))
        };
        if !message.content.is_empty() {
            message.completion_tokens = count(&message.content)?;
        }
        if !message.reasoning.is_empty() {
            message.reasoning_tokens = count(&message.reasoning)?;
        }
        Ok(())
    }
}
