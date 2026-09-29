use serde_json::{Map, Value, json};

use super::{non_empty, parse_answer, render_text_completions_prompt, request_samplers, value};
use crate::context::Snapshot;

const MODEL_PREFIX: &str = "koboldcpp/";

/// Tries `detail`'s message, then non-empty string `msg`/`message`/`error`, then string `detail`.
pub(super) fn parse_error(json: &Value) -> String {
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

pub(super) fn encode_text_request(snapshot: &Snapshot) -> String {
    let mut body: Map<String, Value> = request_samplers(&snapshot.inputs);
    body.insert(
        "prompt".to_owned(),
        Value::String(render_text_completions_prompt(snapshot)),
    );
    Value::Object(body).to_string()
}

pub(crate) fn encode_token_count(prompt: &str) -> String {
    json!({"prompt": prompt}).to_string()
}

pub(crate) fn decode_count(body: &str) -> Option<i64> {
    value(&parse_answer(body), "value").and_then(Value::as_i64)
}

/// None when stripping KoboldCPP's prefix leaves nothing.
pub(crate) fn decode_current_model(body: &str) -> Option<String> {
    let body = parse_answer(body);
    let model = non_empty(&body, "result").unwrap_or_default();
    let model = model.strip_prefix(MODEL_PREFIX).unwrap_or(model);
    (!model.is_empty()).then(|| model.to_owned())
}
