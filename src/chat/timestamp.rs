use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub jiff::Timestamp);

impl Timestamp {
    pub fn now() -> Timestamp {
        let microseconds = jiff::Timestamp::now().as_microsecond();
        Timestamp(jiff::Timestamp::from_microsecond(microseconds).expect("now is in range"))
    }

    pub(crate) fn parse(text: &str) -> Option<Timestamp> {
        let timestamp = Timestamp(text.parse().ok()?);
        (timestamp.to_string() == text).then_some(timestamp)
    }

    pub(crate) fn from_iso(text: &str) -> Option<Timestamp> {
        let microseconds = text.parse::<jiff::Timestamp>().ok()?.as_microsecond();
        jiff::Timestamp::from_microsecond(microseconds).ok().map(Timestamp)
    }

    pub(crate) fn later_by(self, seconds: f64) -> Option<Timestamp> {
        let microseconds = self.0.as_microsecond().checked_add((seconds * 1_000_000.0).round() as i64)?;
        jiff::Timestamp::from_microsecond(microseconds).ok().map(Timestamp)
    }

    pub(crate) fn milliseconds_since(self, earlier: Timestamp) -> u64 {
        u64::try_from((self.0.as_microsecond() - earlier.0.as_microsecond()) / 1000).unwrap_or(0)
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
