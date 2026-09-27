//! Streamed response bodies: server-sent events, and the delta each one carries.

use std::io::{self, BufRead};

use serde_json::Value;

use super::{Error, Result};

/// What a stream event carries.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    /// The stream ended.
    Done,
    /// The provider reported an error.
    Failed(String),
    Delta(Delta),
}

/// The text and usage one stream event adds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Delta {
    pub content: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub prompt_tokens: u64,
    /// The model that served the request.
    pub model: Option<String>,
    /// The provider that served the request.
    pub provider: Option<String>,
}

/// Read the next event: the `data:` lines up to a blank line, each stripped of the prefix and
/// leading spaces and joined by newlines. Blank lines before any data and other lines are
/// skipped. None at the end of the body.
pub(crate) fn read_event(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut data: Vec<String> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                break;
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.trim_start_matches(' ').to_owned());
        }
    }
    Ok((!data.is_empty()).then(|| data.join("\n")))
}

/// `data`'s `key`, absent when null or false.
fn value<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key)
        .filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

fn string(data: &Value, key: &str) -> Option<String> {
    value(data, key).and_then(Value::as_str).map(str::to_owned)
}

fn count(data: &Value, key: &str) -> u64 {
    value(data, key).and_then(Value::as_u64).unwrap_or(0)
}

fn non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The message of a stream event's error: its message and code, either alone, or a generic
/// message; a string error is its own message.
fn error_message(error: &Value) -> String {
    match error {
        Value::Object(_) => {
            let message = non_empty(value(error, "message"));
            let code = value(error, "code").map(|code| match code {
                Value::String(code) => code.clone(),
                code => code.to_string(),
            });
            match (message, code) {
                (Some(message), Some(code)) => format!("{message} ({code})"),
                (Some(message), None) => message.to_owned(),
                (None, Some(code)) => format!("Provider returned stream error code {code}."),
                (None, None) => "Provider returned a stream error.".to_owned(),
            }
        }
        Value::String(message) => message.clone(),
        error => error.to_string(),
    }
}

/// Decode an event: none, or `[DONE]`, ends the stream, as does one with neither a token nor a
/// choice. An `error` fails it. A `token` is text-completions content; otherwise the first
/// choice's text or delta carries the content, its delta the reasoning, and the event's usage
/// the token counts.
pub(crate) fn decode(event: Option<&str>) -> Result<Event> {
    let Some(event) = event.filter(|event| *event != "[DONE]") else {
        return Ok(Event::Done);
    };
    let data: Value = serde_json::from_str(event).map_err(Error::Decode)?;
    if let Some(error) = value(&data, "error") {
        return Ok(Event::Failed(error_message(error)));
    }
    let mut delta = Delta {
        model: string(&data, "model"),
        provider: string(&data, "provider"),
        ..Delta::default()
    };
    if let Some(Value::String(token)) = value(&data, "token") {
        delta.content = token.clone();
        return Ok(Event::Delta(delta));
    }
    let Some(choice) = value(&data, "choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return Ok(Event::Done);
    };
    let choice_delta = value(choice, "delta");
    let content = value(choice, "text").or_else(|| choice_delta.and_then(|d| value(d, "content")));
    delta.content = content
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    delta.reasoning = choice_delta
        .and_then(|d| string(d, "reasoning"))
        .unwrap_or_default();
    delta.finish_reason = string(choice, "finish_reason");
    if let Some(usage) = value(&data, "usage") {
        delta.completion_tokens = count(usage, "completion_tokens");
        delta.prompt_tokens = count(usage, "prompt_tokens");
        delta.reasoning_tokens = value(usage, "completion_tokens_details")
            .map_or(0, |details| count(details, "reasoning_tokens"));
    }
    Ok(Event::Delta(delta))
}
