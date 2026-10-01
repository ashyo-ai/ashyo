//! The file form of values, and the field validators applied as fields decode.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::{Deserialize, DeserializeOwned, Deserializer, Error as _};
use serde_json::Value;

use super::refusal::{Number, Refusal, refuse};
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

/// The numbers a validator bounds: the value itself, or each it holds.
trait Bounded {
    fn numbers(&self) -> Vec<f64>;
}

impl Bounded for i64 {
    fn numbers(&self) -> Vec<f64> {
        vec![*self as f64]
    }
}

impl Bounded for f64 {
    fn numbers(&self) -> Vec<f64> {
        vec![*self]
    }
}

impl Bounded for Option<i64> {
    fn numbers(&self) -> Vec<f64> {
        self.iter().map(|value| *value as f64).collect()
    }
}

impl Bounded for Option<BTreeMap<String, f64>> {
    fn numbers(&self) -> Vec<f64> {
        self.iter().flat_map(|biases| biases.values().copied()).collect()
    }
}

/// Refused with the bounds it checks, inclusive.
fn bounded<'de, D: Deserializer<'de>, T: Deserialize<'de> + Bounded>(
    deserializer: D,
    min: Option<Number>,
    max: Option<Number>,
) -> Result<T, D::Error> {
    let value = T::deserialize(deserializer)?;
    let within =
        |number: f64| min.is_none_or(|min| number >= min.as_f64()) && max.is_none_or(|max| number <= max.as_f64());
    if value.numbers().into_iter().all(within) {
        return Ok(value);
    }
    refuse(Refusal::OutOfRange { min, max });
    Err(D::Error::custom("outside the field's range"))
}

const fn int(value: i64) -> Option<Number> {
    Some(Number::Integer(value))
}

const fn real(value: f64) -> Option<Number> {
    Some(Number::Real(value))
}

/// Each validator is the `deserialize_with` of the fields it guards; the view specs note the same
/// bounds, which `tests/settings.rs` holds them to.
macro_rules! validators {
    ($($name:ident: $type:ty => $min:expr, $max:expr;)*) => {
        $(
            pub(crate) fn $name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<$type, D::Error> {
                bounded(deserializer, $min, $max)
            }
        )*
    };
}

validators! {
    positive_integer: i64 => int(1), None;
    positive_integer_or_null: Option<i64> => int(1), None;
    port_or_null: Option<i64> => int(1), int(65535);
    at_least_minus_one: i64 => int(-1), None;
    top_k: i64 => int(-1), int(500);
    num_beams: i64 => int(1), int(20);
    dry_allowed_length: i64 => int(0), int(20);
    dry_penalty_last_n: i64 => int(-1), int(8192);
    mirostat_mode: i64 => int(0), int(2);
    token_window: i64 => int(0), int(8192);
    min_keep: i64 => int(0), int(50);
    unit_interval: f64 => real(0.0), real(1.0);
    zero_to_two: f64 => real(0.0), real(2.0);
    zero_to_four: f64 => real(0.0), real(4.0);
    zero_to_five: f64 => real(0.0), real(5.0);
    zero_to_nine: f64 => real(0.0), real(9.0);
    zero_to_ten: f64 => real(0.0), real(10.0);
    zero_to_twenty: f64 => real(0.0), real(20.0);
    one_to_three: f64 => real(1.0), real(3.0);
    openai_penalty: f64 => real(-2.0), real(2.0);
    skew: f64 => real(-5.0), real(5.0);
    adaptive_target: f64 => real(-0.01), real(1.0);
    dynamic_temperature_exponent: f64 => real(0.001), real(10.0);
    logit_bias: Option<BTreeMap<String, f64>> => real(-100.0), real(100.0);
}
