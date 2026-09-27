
use std::collections::BTreeMap;

use serde_json::Value;

/// A field type stored as one JSON value: decoded on load, encoded on save, compared by value
/// for the sparse write rule.
pub(crate) trait Scalar: Clone + PartialEq {
    /// Decode `value`, or `None` if it has the wrong JSON type.
    fn decode(value: &Value) -> Option<Self>;
    fn encode(&self) -> Value;

    /// The JSON form a request writes: a real keeps its fractional part.
    fn encode_exact(&self) -> Value {
        self.encode()
    }
}

impl Scalar for bool {
    fn decode(value: &Value) -> Option<Self> {
        value.as_bool()
    }

    fn encode(&self) -> Value {
        Value::Bool(*self)
    }
}

impl Scalar for i64 {
    fn decode(value: &Value) -> Option<Self> {
        value.as_i64()
    }

    fn encode(&self) -> Value {
        Value::from(*self)
    }
}

impl Scalar for f64 {
    /// Any JSON number decodes, so an integer loads into a real-valued field.
    fn decode(value: &Value) -> Option<Self> {
        value.as_f64()
    }

    fn encode(&self) -> Value {
        const EXACT: f64 = 9_007_199_254_740_992.0;
        if self.fract() == 0.0 && self.abs() < EXACT {
            Value::from(*self as i64)
        } else {
            Value::from(*self)
        }
    }

    fn encode_exact(&self) -> Value {
        Value::from(*self)
    }
}

impl Scalar for String {
    fn decode(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }

    fn encode(&self) -> Value {
        Value::String(self.clone())
    }
}

impl Scalar for Value {
    fn decode(value: &Value) -> Option<Self> {
        Some(value.clone())
    }

    fn encode(&self) -> Value {
        self.clone()
    }
}

impl<T: Scalar> Scalar for Option<T> {
    fn decode(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(None),
            other => T::decode(other).map(Some),
        }
    }

    fn encode(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::encode)
    }

    fn encode_exact(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::encode_exact)
    }
}

impl<T: Scalar> Scalar for Vec<T> {
    fn decode(value: &Value) -> Option<Self> {
        value.as_array()?.iter().map(T::decode).collect()
    }

    fn encode(&self) -> Value {
        Value::Array(self.iter().map(T::encode).collect())
    }

    fn encode_exact(&self) -> Value {
        Value::Array(self.iter().map(T::encode_exact).collect())
    }
}

impl<T: Scalar> Scalar for BTreeMap<String, T> {
    fn decode(value: &Value) -> Option<Self> {
        value
            .as_object()?
            .iter()
            .map(|(key, value)| T::decode(value).map(|value| (key.clone(), value)))
            .collect()
    }

    fn encode(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(key, value)| (key.clone(), value.encode()))
                .collect(),
        )
    }

    fn encode_exact(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(key, value)| (key.clone(), value.encode_exact()))
                .collect(),
        )
    }
}

/// Implements [`Scalar`] through serde for closed enums whose JSON form is a snake_case string.
macro_rules! serde_scalar {
    ($($type:ty),* $(,)?) => {
        $(
            impl $crate::config::value::Scalar for $type {
                fn decode(value: &serde_json::Value) -> Option<Self> {
                    serde_json::from_value(value.clone()).ok()
                }

                fn encode(&self) -> serde_json::Value {
                    serde_json::to_value(self).expect("enum serializes to a string")
                }
            }
        )*
    };
}

pub(crate) use serde_scalar;

/// A blank string means no value.
pub(crate) fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.filter(|text| {
        !text
            .trim_matches([' ', '\t', '\n', '\r', '\x0c'])
            .is_empty()
    })
}

pub(crate) fn version_valid(value: &i64) -> bool {
    *value == super::VERSION
}

pub(crate) fn positive_integer(value: &i64) -> bool {
    *value > 0
}

pub(crate) fn positive_integer_or_null(value: &Option<i64>) -> bool {
    value.is_none_or(|value| value > 0)
}

pub(crate) fn non_negative_integer(value: &i64) -> bool {
    *value >= 0
}

pub(crate) fn port_or_null(value: &Option<i64>) -> bool {
    value.is_none_or(|value| (1..=65535).contains(&value))
}

/// Seeds and `top_k` both accept `-1` as "unset".
pub(crate) fn at_least_minus_one(value: &i64) -> bool {
    *value >= -1
}

pub(crate) fn mirostat_mode(value: &i64) -> bool {
    (0..=2).contains(value)
}

pub(crate) fn unit_interval(value: &f64) -> bool {
    (0.0..=1.0).contains(value)
}

pub(crate) fn positive_real(value: &f64) -> bool {
    *value > 0.0
}

pub(crate) fn non_negative_real(value: &f64) -> bool {
    *value >= 0.0
}

pub(crate) fn temperature(value: &f64) -> bool {
    (0.0..=2.0).contains(value)
}

pub(crate) fn openai_penalty(value: &f64) -> bool {
    (-2.0..=2.0).contains(value)
}

pub(crate) fn logit_bias(value: &Option<BTreeMap<String, f64>>) -> bool {
    value
        .as_ref()
        .is_none_or(|biases| biases.values().all(|bias| (-100.0..=100.0).contains(bias)))
}
