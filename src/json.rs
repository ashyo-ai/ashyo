use serde_json::Value;

pub(crate) fn value<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

pub(crate) fn non_empty<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    value(data, key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

pub(crate) fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
