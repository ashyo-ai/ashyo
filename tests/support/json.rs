//! JSON shorthand for the tests.

use serde_json::{Map, Value};

/// The object `value` as a map of its members.
pub fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}
