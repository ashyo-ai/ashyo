
use std::iter::Sum;
use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

/// The confidence of an approximated estimate.
pub const ESTIMATED_CONFIDENCE: f64 = 0.5;

/// The confidence of a count the backend reported.
pub const MEASURED_CONFIDENCE: f64 = 1.0;

/// The confidence of a count a vocabulary or a calibrated fit reached.
pub const TOKENIZED_CONFIDENCE: f64 = 0.9;

/// The tokens each chat-completions message's envelope is assumed to add.
pub const CHAT_MESSAGE_OVERHEAD_TOKENS: i64 = 4;

/// The denominator of a [`TokenWeight`]: the least common multiple of the byte-class rates'.
const WEIGHT_DENOMINATOR: i64 = 84;

/// What an estimate counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    #[default]
    Tokens,
}

/// How an estimate was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Not yet estimated.
    #[default]
    Unknown,
    /// The byte-class heuristic.
    ByteClasses,
    /// A fixed number of tokens per message.
    FixedOverhead,
    /// The backend's count.
    TokenCount,
    /// A shipped vocabulary's count.
    Tokenizer,
    /// A calibrated envelope fit's prediction.
    Calibrated,
    /// A backend count less the itemized entries.
    Remainder,
    /// More than one method among combined estimates.
    Mixed,
}

/// How trustworthy an estimate's method is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// The backend reported it for the exact bytes sent.
    Measured,
    /// Tokenized locally, the provider's template approximated.
    Counted,
    /// Approximated from content statistics.
    Estimated,
}

impl Tier {
    /// The tier of an estimate reached by `method`.
    pub fn of(method: Method) -> Tier {
        match method {
            Method::TokenCount => Tier::Measured,
            Method::Tokenizer | Method::Calibrated => Tier::Counted,
            _ => Tier::Estimated,
        }
    }

    /// The weakest of `tiers`: estimated if any is, else counted if any is, else measured;
    /// estimated when there are none.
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

/// A token estimate.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Estimate {
    pub unit: Unit,
    /// The count, once estimated.
    pub value: Option<i64>,
    pub method: Method,
    /// From 0, not estimated, to 1, the backend's count.
    pub confidence: f64,
}

impl Estimate {
    /// `tokens` approximated by `method`.
    pub fn estimated(tokens: i64, method: Method) -> Estimate {
        Estimate {
            unit: Unit::Tokens,
            value: Some(tokens),
            method,
            confidence: ESTIMATED_CONFIDENCE,
        }
    }

    /// `tokens` counted by `method`: tokenized confidence for a vocabulary's count or a
    /// calibrated prediction, else measured confidence.
    pub fn measured(tokens: i64, method: Method) -> Estimate {
        let confidence = match method {
            Method::Tokenizer | Method::Calibrated => TOKENIZED_CONFIDENCE,
            _ => MEASURED_CONFIDENCE,
        };
        Estimate {
            unit: Unit::Tokens,
            value: Some(tokens),
            method,
            confidence,
        }
    }

    /// The tier of the estimate's method.
    pub fn tier(&self) -> Tier {
        Tier::of(self.method)
    }
}

/// The token weight of text: the tokens it is estimated to encode to, exactly, as a count of
/// eighty-fourths of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct TokenWeight(i64);

impl TokenWeight {
    /// The whole tokens the weight rounds up to.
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

/// The class of a character by its UTF-8 length and, for one byte, whether it is a space or a
/// letter, a digit, or another symbol.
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
    /// The tokens per byte of the class, in eighty-fourths: 1/4 for a letter, 2/3 for a digit,
    /// 1/2 for a symbol, 1/6 for a two-byte character, 2/7 for a three-byte one, and 1/2 for a
    /// four-byte one.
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

/// The class of `character` and its bytes.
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

/// The token weight of `text`: each character's bytes at its class's rate.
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

/// The byte-class estimate of `weight`: its whole tokens, rounded up.
pub fn estimate_token_weight(weight: TokenWeight) -> Estimate {
    Estimate::estimated(weight.ceil(), Method::ByteClasses)
}

/// The tokens of `estimates` summed, one not yet estimated counting none.
pub fn sum_context_estimates(estimates: &[Estimate]) -> i64 {
    estimates
        .iter()
        .map(|estimate| estimate.value.unwrap_or(0))
        .sum()
}

/// The method of `estimates`: theirs if they share one, mixed if not, unknown if there are
/// none.
pub fn combine_context_estimate_method(estimates: &[Estimate]) -> Method {
    let mut methods = estimates.iter().map(|estimate| estimate.method);
    match methods.next() {
        None => Method::Unknown,
        Some(first) if methods.all(|method| method == first) => first,
        Some(_) => Method::Mixed,
    }
}

/// The least confidence of `estimates`, at most 1; 0 when there are none.
pub fn combine_context_estimate_confidence(estimates: &[Estimate]) -> f64 {
    if estimates.is_empty() {
        0.0
    } else {
        estimates
            .iter()
            .map(|estimate| estimate.confidence)
            .fold(1.0, f64::min)
    }
}

/// The weakest tier of `estimates`' methods.
pub fn combine_context_estimate_tiers(estimates: &[Estimate]) -> Tier {
    Tier::combine(estimates.iter().map(Estimate::tier))
}
