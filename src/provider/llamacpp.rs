use serde_json::{Value, json};

use super::openai_compatible::OpenaiCompatible;
use super::{Adapter, Model, ProviderKey, Recovery, ServerTokens, Wire, endpoint, parse_answer, value};
use crate::auth::form;
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::Snapshot;
use crate::runtime::{Connection, Result, Runtime, learned};
use crate::transport::Error;

pub const KEY: ProviderKey = ProviderKey { name: "llamacpp", label: "llama.cpp" };

const FIELDS: &[&str] = &["address", "port", "model", "extra_request_fields"];

pub struct Llamacpp;

fn tokenize(connection: &Connection, text: &str, add_special: bool) -> Result<Option<i64>> {
    let Some(url) = connection.url(EndpointIntent::TokenCount)? else {
        return Ok(None);
    };
    let mut body = json!({"content": text, "add_special": add_special});
    if let Some(model) = connection.model() {
        body["model"] = Value::String(model);
    }
    let answer = connection.http_post(&url, &body.to_string(), "Token count failed.")?;
    let tokens = value(&parse_answer(&answer), "tokens").and_then(Value::as_array).map(Vec::len);
    Ok(tokens.and_then(|tokens| i64::try_from(tokens).ok()))
}

fn decode_context_size(body: &str) -> Option<i64> {
    let body = parse_answer(body);
    let size = |json: &Value| value(json, "n_ctx").and_then(Value::as_i64);
    value(&body, "default_generation_settings").and_then(size).or_else(|| size(&body))
}

fn context_size_url(connection: &Connection) -> Option<String> {
    let url = connection.url(EndpointIntent::MaxContext).ok()??;
    Some(match connection.model() {
        Some(model) => format!("{url}?{}", form(&[("model", &model)])),
        None => url,
    })
}

fn loaded_model(runtime: &Runtime, body: &str) -> Option<String> {
    Llamacpp.decode_model_list(runtime, body).into_iter().next().map(|model| model.id)
}

impl Adapter for Llamacpp {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::{MaxContext, ModelList, TextCompletions, TokenCount};
        Provider {
            key: KEY,
            category: ProviderCategory::SelfHosted,
            address: "127.0.0.1".to_owned(),
            port: Some(8080),
            ssl: false,
            endpoints: vec![
                endpoint(TextCompletions, "v1/completions"),
                endpoint(ModelList, "v1/models"),
                endpoint(TokenCount, "tokenize"),
                endpoint(MaxContext, "props"),
            ],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        FIELDS
    }

    fn wire(&self, protocol: Protocol) -> Option<Wire> {
        match protocol {
            Protocol::TextCompletions => OpenaiCompatible.wire(protocol),
            Protocol::ChatCompletions => None,
        }
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        OpenaiCompatible.encode_request(snapshot)
    }

    fn parse_error(&self, json: &Value) -> String {
        OpenaiCompatible.parse_error(json)
    }

    fn recover(&self, connection: &Connection, error: &Error, snapshot: &Snapshot) -> Recovery {
        OpenaiCompatible.recover(connection, error, snapshot)
    }

    fn offers_loaded_model(&self) -> bool {
        true
    }

    fn estimator_margin(&self, _protocol: Protocol) -> i64 {
        0
    }

    fn canonicalize_model_name(&self, runtime: &Runtime, model: &str) -> Option<&'static str> {
        OpenaiCompatible.canonicalize_model_name(runtime, model)
    }

    fn decode_model_list(&self, runtime: &Runtime, body: &str) -> Vec<Model> {
        OpenaiCompatible.decode_model_list(runtime, body)
    }

    fn provider_model(&self, connection: &Connection) -> Result<Option<String>> {
        if let Some(model) = connection.model() {
            return Ok(Some(model));
        }
        let Some(url) = connection.url(EndpointIntent::ModelList)? else {
            return Ok(None);
        };
        let body = connection.http_get(&url, "Model detection failed.")?;
        Ok(loaded_model(connection.runtime, &body))
    }

    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let url = context_size_url(connection)?;
        let body = connection.http_get(&url, "Context window detection failed.");
        decode_context_size(&learned(body, "Fetching the context size")?)
    }

    fn server_tokens(&self) -> Option<ServerTokens> {
        Some(tokenize)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::support::scratch::runtime;
    use crate::support::staging::{llamacpp_chat, set_connection};

    #[test]
    fn the_window_is_the_default_generation_settings_context_or_else_the_servers() {
        let props = r#"{"default_generation_settings":{"n_ctx":8192},"n_ctx":16384}"#;
        assert_eq!(decode_context_size(props), Some(8192));
        assert_eq!(decode_context_size(r#"{"n_ctx":4096}"#), Some(4096));
    }

    #[test]
    fn the_window_is_asked_for_a_named_model_by_name_and_the_served_model_is_the_named_or_else_the_first_listed() {
        let runtime = runtime("provider-llamacpp-models");
        let id = llamacpp_chat(&runtime, 8080, json!({}));
        let loaded = runtime.connection(&id).unwrap();
        assert_eq!(context_size_url(&loaded).as_deref(), Some("http://127.0.0.1:8080/props"));
        let listing = r#"{"data":[{"id":"first.gguf"},{"id":"org/second.gguf"}]}"#;
        assert_eq!(loaded_model(&runtime, listing).as_deref(), Some("first.gguf"));
        set_connection(&runtime, &id, json!({"model": "org/second.gguf"}));
        let named = runtime.connection(&id).unwrap();
        assert_eq!(context_size_url(&named).as_deref(), Some("http://127.0.0.1:8080/props?model=org%2Fsecond.gguf"));
        assert_eq!(Llamacpp.provider_model(&named).unwrap().as_deref(), Some("org/second.gguf"));
    }
}
