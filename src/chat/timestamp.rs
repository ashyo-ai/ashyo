//! Timestamps as the chat files write them.

use std::fmt;

use serde::{Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub jiff::Timestamp);

impl Timestamp {
    /// The current instant, truncated to the microsecond so that it writes without loss.
    pub fn now() -> Timestamp {
        let microseconds = jiff::Timestamp::now().as_microsecond();
        Timestamp(jiff::Timestamp::from_microsecond(microseconds).expect("now is in range"))
    }

    /// Parse the written form. Any other spelling, even of a valid RFC 3339 instant, is rejected
    /// so that every timestamp read writes back byte for byte.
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
