use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// RFC 3339 UTC with exactly six fractional digits; finer precision truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub jiff::Timestamp);

impl Timestamp {
    /// Truncated to the microsecond so that it writes without loss.
    pub fn now() -> Timestamp {
        let microseconds = jiff::Timestamp::now().as_microsecond();
        Timestamp(jiff::Timestamp::from_microsecond(microseconds).expect("now is in range"))
    }

    /// Any other spelling is rejected so every timestamp read writes back byte for byte.
    pub(crate) fn parse(text: &str) -> Option<Timestamp> {
        let timestamp = Timestamp(text.parse().ok()?);
        (timestamp.to_string() == text).then_some(timestamp)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.6}", self.0)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let text = String::deserialize(deserializer)?;
        Timestamp::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("not a canonical timestamp: {text:?}")))
    }
}
