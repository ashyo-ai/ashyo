//! Why a value is refused: each validator names the bounds it checks, and a decode failing on a
//! value's type names the type it wanted.

use std::cell::Cell;
use std::fmt;

use serde::de::value::{MapDeserializer, SeqDeserializer};
use serde::de::{self, DeserializeOwned, Deserializer, Expected, IntoDeserializer, Unexpected, Visitor};
use serde_json::{Map, Value};

/// A real is written with its fractional part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Integer(i64),
    Real(f64),
}

impl Number {
    pub fn is_integer(self) -> bool {
        matches!(self, Number::Integer(_))
    }

    pub fn is_negative(self) -> bool {
        self.as_f64() < 0.0
    }

    pub(crate) fn as_f64(self) -> f64 {
        match self {
            Number::Integer(value) => value as f64,
            Number::Real(value) => value,
        }
    }
}

impl fmt::Display for Number {
    /// As JSON writes it: `1`, `0.0`, `0.01`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Number::Integer(value) => write!(f, "{value}"),
            Number::Real(value) => write!(f, "{}", Value::from(value)),
        }
    }
}

/// Why a field refuses a value; `WrongType` for any reason the others do not name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Refusal {
    Required,
    NotInteger,
    NotNumber,
    NotBoolean,
    NotOneOf(&'static [&'static str]),
    OutOfRange { min: Option<Number>, max: Option<Number> },
    WrongType,
}

thread_local! {
    /// A validator's refusal, which serde's error cannot carry out of the decode.
    static REFUSED: Cell<Option<Refusal>> = const { Cell::new(None) };
}

/// Called by a validator as it refuses a value.
pub(crate) fn refuse(refusal: Refusal) {
    REFUSED.set(Some(refusal));
}

/// Why `value` does not decode as `T`: a validator's refusal, else the type the decode wanted.
pub(crate) fn refusal<T: DeserializeOwned>(value: Value) -> Refusal {
    REFUSED.set(None);
    let wanted = T::deserialize(Probe(value)).err().map(|Refused(refusal)| refusal);
    REFUSED.take().or(wanted).unwrap_or(Refusal::WrongType)
}

/// Why `fields` does not decode as `T` for its field `key`. A field with options refuses any value
/// not among them by naming them, whatever its type: under
/// `#[serde(flatten)]` serde loses the variants of a value that is not a string, so a string none of
/// them is asks again.
pub(crate) fn field_refusal<T: DeserializeOwned>(mut fields: Map<String, Value>, key: &str) -> Refusal {
    let refused = refusal::<T>(Value::Object(fields.clone()));
    if refused != Refusal::WrongType || fields.get(key).is_none_or(Value::is_string) {
        return refused;
    }
    fields.insert(key.to_owned(), Value::String(String::new()));
    match refusal::<T>(Value::Object(fields)) {
        options @ Refusal::NotOneOf(_) => options,
        _ => refused,
    }
}

#[derive(Debug)]
struct Refused(Refusal);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for Refused {}

impl de::Error for Refused {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Refused(Refusal::WrongType)
    }

    /// A primitive's visitor expects the primitive's name.
    fn invalid_type(unexpected: Unexpected, expected: &dyn Expected) -> Self {
        Refused(match (unexpected, expected.to_string().as_str()) {
            (Unexpected::Unit, _) => Refusal::Required,
            (_, "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64") => Refusal::NotInteger,
            (_, "f32" | "f64") => Refusal::NotNumber,
            (_, "a boolean") => Refusal::NotBoolean,
            _ => Refusal::WrongType,
        })
    }

    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        Refused(Refusal::NotOneOf(expected))
    }
}

/// A JSON value decoded as `serde_json` decodes it, failing with a [`Refusal`].
struct Probe(Value);

impl<'de> IntoDeserializer<'de, Refused> for Probe {
    type Deserializer = Probe;

    fn into_deserializer(self) -> Probe {
        self
    }
}

impl<'de> Deserializer<'de> for Probe {
    type Error = Refused;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Refused> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(value) => visitor.visit_bool(value),
            Value::Number(number) => match (number.as_u64(), number.as_i64(), number.as_f64()) {
                (Some(value), _, _) => visitor.visit_u64(value),
                (_, Some(value), _) => visitor.visit_i64(value),
                (_, _, value) => visitor.visit_f64(value.unwrap_or(f64::NAN)),
            },
            Value::String(text) => visitor.visit_string(text),
            Value::Array(values) => SeqDeserializer::new(values.into_iter().map(Probe)).deserialize_any(visitor),
            Value::Object(object) => MapDeserializer::new(object.into_iter().map(|(key, value)| (key, Probe(value))))
                .deserialize_any(visitor),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Refused> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            value => visitor.visit_some(Probe(value)),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, visitor: V) -> Result<V::Value, Refused> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Refused> {
        match self.0 {
            Value::String(text) => visitor.visit_enum(IntoDeserializer::<Refused>::into_deserializer(text)),
            Value::Null => Err(Refused(Refusal::Required)),
            _ => Err(Refused(Refusal::NotOneOf(variants))),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}
