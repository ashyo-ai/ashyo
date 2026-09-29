//! The file form of values, and the field validators applied as fields decode.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::{Deserialize, DeserializeOwned, Deserializer, Error as _};
use serde_json::Value;

use crate::text::is_blank;

/// Integral reals are written without a fractional part; the entries of a
/// text-completions `logit_bias`, which the schema holds as plain JSON, are written as they came.
pub(crate) fn normalize(value: Value) -> Value {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(real) if number.is_f64() && real.fract() == 0.0 && real.abs() < EXACT => Value::from(real as i64),
            _ => Value::Number(number),
        },
        Value::Array(elements) => Value::Array(elements.into_iter().map(normalize).collect()),
        Value::Object(object) => Value::Object(
            (object.into_iter())
                .map(|(key, value)| match value {
                    Value::Array(_) if key == "logit_bias" => (key, value),
                    value => (key, normalize(value)),
                })
                .collect(),
        ),
        other => other,
    }
}

/// A value of type `T`, else none.
pub(crate) fn decode<T: DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("a config value serializes")
}

/// A blank string means no value.
pub(crate) fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.filter(|text| !is_blank(text))
}

/// The `deserialize_with` of a string field a blank string leaves unset.
pub(crate) fn optional_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer).map(normalize_optional_string)
}

fn checked<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
    valid: impl Fn(&T) -> bool,
) -> Result<T, D::Error> {
    let value = T::deserialize(deserializer)?;
    if valid(&value) { Ok(value) } else { Err(D::Error::custom("outside the field's range")) }
}

/// Each validator is the `deserialize_with` of the fields it guards.
macro_rules! validators {
    ($($name:ident: $type:ty => |$value:ident| $valid:expr;)*) => {
        $(
            pub(crate) fn $name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<$type, D::Error> {
                checked(deserializer, |$value: &$type| $valid)
            }
        )*
    };
}

validators! {
    positive_integer: i64 => |value| *value > 0;
    positive_integer_or_null: Option<i64> => |value| value.is_none_or(|value| value > 0);
    non_negative_integer: i64 => |value| *value >= 0;
    port_or_null: Option<i64> => |value| value.is_none_or(|value| (1..=65535).contains(&value));
    at_least_minus_one: i64 => |value| *value >= -1;
    mirostat_mode: i64 => |value| (0..=2).contains(value);
    unit_interval: f64 => |value| (0.0..=1.0).contains(value);
    positive_real: f64 => |value| *value > 0.0;
    non_negative_real: f64 => |value| *value >= 0.0;
    temperature: f64 => |value| (0.0..=2.0).contains(value);
    openai_penalty: f64 => |value| (-2.0..=2.0).contains(value);
    logit_bias: Option<BTreeMap<String, f64>> => |value| {
        value.as_ref().is_none_or(|biases| biases.values().all(|bias| (-100.0..=100.0).contains(bias)))
    };
}
