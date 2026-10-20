#![allow(dead_code)]

use serde::Serialize;
use serde_json::{Map, Value, json};

pub fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

pub fn changed<T: Serialize + Default>(value: &T) -> Value {
    let base = map(json!(T::default()));
    let mut fields = map(json!(value));
    fields.retain(|key, field| base.get(key) != Some(field));
    Value::Object(fields)
}
