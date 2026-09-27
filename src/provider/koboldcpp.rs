//! KoboldCPP: text completions, and its token-count, current-model, and max-context endpoints'
//! answers.

use serde_json::{Map, Value, json};

use super::{non_empty, parse_answer, render_text_completions_prompt, request_samplers, value};
use crate::context::Snapshot;

/// The prefix KoboldCPP names its loaded model with.
const MODEL_PREFIX: &str = "koboldcpp/";

/// The message of an error body: the message of its `detail`, else its own `msg`, `message`,
/// or `error`, if it is a string that is not empty; else `detail` when that is a string; else
/// a generic message.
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

/// The text-completions request: the samplers, then the rendered prompt.
pub(super) fn encode_text_request(snapshot: &Snapshot) -> String {
    let mut body: Map<String, Value> = request_samplers(&snapshot.inputs);
    body.insert(
        "prompt".to_owned(),
        Value::String(render_text_completions_prompt(snapshot)),
    );
    Value::Object(body).to_string()
}

/// The token-count request for `prompt`.
pub(crate) fn encode_token_count(prompt: &str) -> String {
    json!({"prompt": prompt}).to_string()
}

/// The count a token-count or max-context answer holds, its `value`.
pub(crate) fn decode_count(body: &str) -> Option<i64> {
    value(&parse_answer(body), "value").and_then(Value::as_i64)
}

/// The model a current-model answer names, its `result` without KoboldCPP's prefix; none when
/// that leaves nothing.
pub(crate) fn decode_current_model(body: &str) -> Option<String> {
    let body = parse_answer(body);
    let model = non_empty(&body, "result").unwrap_or_default();
    let model = model.strip_prefix(MODEL_PREFIX).unwrap_or(model);
    (!model.is_empty()).then(|| model.to_owned())
}
