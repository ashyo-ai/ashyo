//! Reading the loose JSON a provider or a stream answers with, and JSON values as plain text.

use serde_json::Value;

/// `data`'s `key`, absent when null or false.
pub(crate) fn value<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key)
        .filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

/// `data`'s `key` if it is a string that is not empty.
pub(crate) fn non_empty<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    value(data, key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// `value` as text: a string as itself, any other value as its JSON.
pub(crate) fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
