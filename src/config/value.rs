use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::{self, Deserialize, DeserializeOwned, Deserializer, Error as _};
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

pub(crate) fn out_of_range<E: de::Error>(min: Option<Number>, max: Option<Number>) -> E {
    refuse(Refusal::OutOfRange { min, max });
    E::custom("outside the field's range")
}

pub(crate) fn logit_bias<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, f64>>, D::Error> {
    const BOUND: f64 = 100.0;
    let biases = Option::<BTreeMap<String, f64>>::deserialize(deserializer)?;
    if biases.iter().flat_map(BTreeMap::values).all(|bias| (-BOUND..=BOUND).contains(bias)) {
        return Ok(biases);
    }
    Err(out_of_range(Some(Number::Real(-BOUND)), Some(Number::Real(BOUND))))
}
