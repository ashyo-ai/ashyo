use std::fmt;
use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const SIGN: u64 = 1 << 63;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(NonZeroU64);

impl Timestamp {
    pub fn now() -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::now()).expect("now is in range")
    }

    pub fn from_jiff(time: jiff::Timestamp) -> Option<Timestamp> {
        Timestamp::from_microsecond(time.as_microsecond())
    }

    pub fn from_microsecond(microseconds: i64) -> Option<Timestamp> {
        jiff::Timestamp::from_microsecond(microseconds).ok()?;
        NonZeroU64::new(microseconds as u64 ^ SIGN).map(Timestamp)
    }

    pub fn as_microsecond(self) -> i64 {
        (self.0.get() ^ SIGN) as i64
    }

    pub fn jiff(self) -> jiff::Timestamp {
        jiff::Timestamp::from_microsecond(self.as_microsecond()).expect("a timestamp holds a time jiff supports")
    }

    pub(crate) fn parse(text: &str) -> Option<Timestamp> {
        let timestamp = Timestamp::from_jiff(text.parse().ok()?)?;
        (timestamp.to_string() == text).then_some(timestamp)
    }

    pub(crate) fn from_iso(text: &str) -> Option<Timestamp> {
        Timestamp::from_jiff(text.parse().ok()?)
    }

    pub(crate) fn later_by(self, seconds: f64) -> Option<Timestamp> {
        Timestamp::from_microsecond(self.as_microsecond().checked_add((seconds * 1_000_000.0).round() as i64)?)
    }

    pub(crate) fn milliseconds_since(self, earlier: Timestamp) -> u64 {
        u64::try_from((self.as_microsecond() - earlier.as_microsecond()) / 1000).unwrap_or(0)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.6}", self.jiff())
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({self})")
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
