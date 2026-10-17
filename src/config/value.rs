use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::{Deserialize, DeserializeOwned, Deserializer, Error as _};
use serde_json::Value;

use super::refusal::{Number, Refusal, refuse};
use crate::chat::SWIPE_LIMIT;
use crate::text::is_blank;

pub(crate) fn normalize(value: Value) -> Value {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(real) if number.is_f64() && real.fract() == 0.0 && real.abs() < EXACT => Value::from(real as i64),
            _ => Value::Number(number),
        },
        Value::Array(elements) => Value::Array(elements.into_iter().map(normalize).collect()),
        Value::Object(object) => {
            Value::Object(object.into_iter().map(|(key, value)| (key, normalize(value))).collect())
        }
        other => other,
    }
}

pub(crate) fn decode<T: DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("a config value serializes")
}

pub(crate) fn swipe_list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Vec<T>, D::Error> {
    let items = Vec::<T>::deserialize(deserializer)?;
    if items.len() <= SWIPE_LIMIT {
        return Ok(items);
    }
    refuse(Refusal::TooMany { max: SWIPE_LIMIT });
    Err(D::Error::custom("more entries than a turn holds swipes"))
}

pub(crate) fn optional_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer).map(|value| value.filter(|text| !is_blank(text)))
}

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
    non_negative_integer: i64 => int(0), None;
    non_negative_real: f64 => real(0.0), None;
    at_least_minus_one: i64 => int(-1), None;
    mirostat_mode: i64 => int(0), int(2);
    unit_interval: f64 => real(0.0), real(1.0);
    zero_to_two: f64 => real(0.0), real(2.0);
    openai_penalty: f64 => real(-2.0), real(2.0);
    adaptive_target: f64 => None, real(1.0);
    logit_bias: Option<BTreeMap<String, f64>> => real(-100.0), real(100.0);
}
