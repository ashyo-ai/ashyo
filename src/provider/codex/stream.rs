//! The Responses stream's events as the runtime applies them.

use serde_json::Value;

use super::SERVED_PROVIDER;
use crate::json::{non_empty, plain, value};
use crate::transport::{Delta, Error, Event, Result};

fn text(data: &Value, key: &str) -> String {
    non_empty(data, key).unwrap_or_default().to_owned()
}

fn count(data: Option<&Value>, key: &str) -> u64 {
    data.and_then(|data| value(data, key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn content(text: String) -> Event {
    Event::Delta(Delta {
        content: text,
        ..Delta::default()
    })
}

fn reasoning(text: String) -> Event {
    Event::Delta(Delta {
        reasoning: text,
        ..Delta::default()
    })
}

/// The finished response's usage and model, with `finish_reason`, served by OpenAI; the last
/// event, which ends the stream whether or not the connection closes.
fn finished(data: &Value, finish_reason: Option<String>) -> Event {
    let response = value(data, "response");
    let usage = response.and_then(|response| value(response, "usage"));
    let details = usage.and_then(|usage| value(usage, "output_tokens_details"));
    Event::Last(Delta {
        finish_reason,
        prompt_tokens: count(usage, "input_tokens"),
        completion_tokens: count(usage, "output_tokens"),
        reasoning_tokens: count(details, "reasoning_tokens"),
        model: response.and_then(|response| non_empty(response, "model").map(str::to_owned)),
        provider: Some(SERVED_PROVIDER.to_owned()),
        ..Delta::default()
    })
}

/// The event's `error`, else its response's, read for its message and code, either nested one
/// deeper under `error`; the code leads.
fn failure(data: &Value) -> String {
    let error = value(data, "error")
        .or_else(|| value(data, "response").and_then(|response| value(response, "error")))
        .unwrap_or(data);
    let nested = value(error, "error");
    let field = |key: &str| {
        (non_empty(error, key).map(str::to_owned))
            .or_else(|| value(error, key).filter(|v| v.is_number()).map(plain))
            .or_else(|| {
                nested
                    .and_then(|nested| non_empty(nested, key))
                    .map(str::to_owned)
            })
    };
    let message = field("message").unwrap_or_else(|| "The response failed.".to_owned());
    match field("code") {
        Some(code) => format!("{message} ({code})"),
        None => message,
    }
}

/// None or `[DONE]` ends the stream, and so do `response.completed` and `response.incomplete`
/// after their delta; an event of a type the runtime does not apply is an empty delta.
pub fn decode_event(event: Option<&str>) -> Result<Event> {
    let Some(event) = event.filter(|event| *event != "[DONE]") else {
        return Ok(Event::Done);
    };
    let data: Value = serde_json::from_str(event).map_err(Error::Decode)?;
    let kind = value(&data, "type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Ok(match kind {
        "response.output_text.delta" => content(text(&data, "delta")),
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            reasoning(text(&data, "delta"))
        }
        // A part's deltas carry no break before the next, so every part after the first opens a
        // blank line.
        "response.reasoning_summary_part.added"
            if value(&data, "summary_index").and_then(Value::as_u64) > Some(0) =>
        {
            reasoning("\n\n".to_owned())
        }
        "response.completed" => finished(&data, Some("stop".to_owned())),
        "response.incomplete" => {
            let reason = value(&data, "response")
                .and_then(|response| value(response, "incomplete_details"))
                .and_then(|details| non_empty(details, "reason"))
                .unwrap_or("incomplete");
            finished(&data, Some(reason.to_owned()))
        }
        "response.failed" | "error" => Event::Failed(failure(&data)),
        _ => Event::Delta(Delta::default()),
    })
}
