use std::iter::Sum;
use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

pub const ESTIMATED_CONFIDENCE: f64 = 0.5;

pub const MEASURED_CONFIDENCE: f64 = 1.0;

/// A vocabulary's count or a calibrated fit's prediction.
pub const TOKENIZED_CONFIDENCE: f64 = 0.9;

/// The tokens each chat-completions message's envelope is assumed to add.
pub const CHAT_MESSAGE_OVERHEAD_TOKENS: i64 = 4;

/// The least common multiple of the byte-class rates' denominators.
const WEIGHT_DENOMINATOR: i64 = 84;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    #[default]
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    #[default]
    Unknown,
    ByteClasses,
    FixedOverhead,
    TokenCount,
    Tokenizer,
    Calibrated,
    /// A backend count less the itemized entries.
    Remainder,
    Mixed,
}

impl Method {
    pub fn label(self) -> &'static str {
        match self {
            Method::Unknown => "Unknown",
            Method::ByteClasses => "Byte classes",
            Method::FixedOverhead => "Fixed template overhead",
            Method::TokenCount => "Backend token count",
            Method::Tokenizer => "Ashyo tokenizer",
            Method::Calibrated => "Calibrated envelope",
            Method::Remainder => "Remainder",
            Method::Mixed => "Mixed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tier {
    /// The backend reported it for the exact bytes sent.
    Measured,
    /// Tokenized locally, the provider's template approximated.
    Counted,
    Estimated,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Measured => "Measured",
            Tier::Counted => "Counted",
            Tier::Estimated => "Estimated",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Tier::Measured => "The backend reported this count for the exact bytes sent.",
            Tier::Counted => "Ashyo tokenized this content; the provider's chat template is approximated.",
            Tier::Estimated => "Approximated from content statistics; the true count varies by model.",
        }
    }

    pub fn of(method: Method) -> Tier {
        match method {
            Method::TokenCount => Tier::Measured,
            Method::Tokenizer | Method::Calibrated => Tier::Counted,
            _ => Tier::Estimated,
        }
    }

    /// Estimated when there are none.
    pub fn combine(tiers: impl IntoIterator<Item = Tier>) -> Tier {
        let tiers: Vec<Tier> = tiers.into_iter().collect();
        if tiers.is_empty() || tiers.contains(&Tier::Estimated) {
            Tier::Estimated
        } else if tiers.contains(&Tier::Counted) {
            Tier::Counted
        } else {
            Tier::Measured
        }
    }
}

/// A missing field reads as its default.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Estimate {
    pub unit: Unit,
    pub value: Option<i64>,
    pub method: Method,
    /// From 0, not estimated, to 1, the backend's count.
    pub confidence: f64,
}

impl Estimate {
    pub fn estimated(tokens: i64, method: Method) -> Estimate {
        Estimate { unit: Unit::Tokens, value: Some(tokens), method, confidence: ESTIMATED_CONFIDENCE }
    }

    /// Tokenized confidence for a vocabulary's count or calibrated prediction, else measured.
    pub fn measured(tokens: i64, method: Method) -> Estimate {
        let confidence = match method {
            Method::Tokenizer | Method::Calibrated => TOKENIZED_CONFIDENCE,
            _ => MEASURED_CONFIDENCE,
        };
        Estimate { unit: Unit::Tokens, value: Some(tokens), method, confidence }
    }

    /// The tier of the estimate's method.
    pub fn tier(&self) -> Tier {
        Tier::of(self.method)
    }
}

/// Exact, as a count of eighty-fourths of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct TokenWeight(i64);

impl TokenWeight {
    pub fn ceil(self) -> i64 {
        -(-self.0).div_euclid(WEIGHT_DENOMINATOR)
    }
}

impl Add for TokenWeight {
    type Output = TokenWeight;

    fn add(self, other: TokenWeight) -> TokenWeight {
        TokenWeight(self.0 + other.0)
    }
}

impl Sub for TokenWeight {
    type Output = TokenWeight;

    fn sub(self, other: TokenWeight) -> TokenWeight {
        TokenWeight(self.0 - other.0)
    }
}

impl Sum for TokenWeight {
    fn sum<I: Iterator<Item = TokenWeight>>(weights: I) -> TokenWeight {
        weights.fold(TokenWeight::default(), Add::add)
    }
}

/// By UTF-8 length and, for one byte, whether space, letter, digit, or other symbol.
#[derive(Clone, Copy)]
enum ByteClass {
    Letter,
    Digit,
    Symbol,
    TwoByte,
    ThreeByte,
    FourByte,
}

impl ByteClass {
    /// In 84ths: letter 1/4, digit 2/3, symbol 1/2, 2-byte 1/6, 3-byte 2/7, 4-byte 1/2.
    fn rate(self) -> i64 {
        match self {
            ByteClass::Letter => 21,
            ByteClass::Digit => 56,
            ByteClass::Symbol => 42,
            ByteClass::TwoByte => 14,
            ByteClass::ThreeByte => 24,
            ByteClass::FourByte => 42,
        }
    }
}

fn classify_character_bytes(character: char) -> (ByteClass, i64) {
    match u32::from(character) {
        65536.. => (ByteClass::FourByte, 4),
        2048.. => (ByteClass::ThreeByte, 3),
        128.. => (ByteClass::TwoByte, 2),
        _ if character == ' ' || character.is_ascii_alphabetic() => (ByteClass::Letter, 1),
        _ if character.is_ascii_digit() => (ByteClass::Digit, 1),
        _ => (ByteClass::Symbol, 1),
    }
}

pub fn measure_token_weight(text: &str) -> TokenWeight {
    TokenWeight(
        text.chars()
            .map(|character| {
                let (class, bytes) = classify_character_bytes(character);
                bytes * class.rate()
            })
            .sum(),
    )
}

pub fn estimate_token_weight(weight: TokenWeight) -> Estimate {
    Estimate::estimated(weight.ceil(), Method::ByteClasses)
}

/// One not yet estimated counts none.
pub fn sum_context_estimates(estimates: &[Estimate]) -> i64 {
    estimates.iter().map(|estimate| estimate.value.unwrap_or(0)).sum()
}

/// Unknown when there are none.
pub fn combine_context_estimate_method(estimates: &[Estimate]) -> Method {
    let mut methods = estimates.iter().map(|estimate| estimate.method);
    match methods.next() {
        None => Method::Unknown,
        Some(first) if methods.all(|method| method == first) => first,
        Some(_) => Method::Mixed,
    }
}

/// At most 1; 0 when there are none.
pub fn combine_context_estimate_confidence(estimates: &[Estimate]) -> f64 {
    if estimates.is_empty() { 0.0 } else { estimates.iter().map(|estimate| estimate.confidence).fold(1.0, f64::min) }
}

pub fn combine_context_estimate_tiers(estimates: &[Estimate]) -> Tier {
    Tier::combine(estimates.iter().map(Estimate::tier))
}
