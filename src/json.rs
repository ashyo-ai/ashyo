use serde_json::Value;

/// `data`'s `key`, absent when null or false.
pub(crate) fn value<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key)
        .filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

pub(crate) fn non_empty<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    value(data, key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// A string as itself, anything else as its JSON.
pub(crate) fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
