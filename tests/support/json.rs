use serde_json::{Map, Value};

pub fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}
