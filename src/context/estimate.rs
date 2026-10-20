use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;

pub const CHAT_MESSAGE_OVERHEAD_TOKENS: i64 = 4;

const WEIGHT_DENOMINATOR: i64 = 84;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    #[default]
    Unknown,
    #[strum(serialize = "Byte classes")]
    ByteClasses,
    #[strum(serialize = "Fixed template overhead")]
    FixedOverhead,
    #[strum(serialize = "Backend token count")]
    TokenCount,
    #[strum(serialize = "Ashyo tokenizer")]
    Tokenizer,
    #[strum(serialize = "Calibrated envelope")]
    Calibrated,
}

crate::labels!(Method);

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Estimate {
    pub value: Option<i64>,
    pub method: Method,
}

impl Estimate {
    pub fn estimated(tokens: i64, method: Method) -> Estimate {
        Estimate { value: Some(tokens), method }
    }

    pub fn measured(tokens: i64, method: Method) -> Estimate {
        Estimate { value: Some(tokens), method }
    }
}

fn weight(character: char) -> i64 {
    match u32::from(character) {
        65536.. => 4 * 42,
        2048.. => 3 * 24,
        128.. => 2 * 14,
        _ if character == ' ' || character.is_ascii_alphabetic() => 21,
        _ if character.is_ascii_digit() => 56,
        _ => 42,
    }
}

pub fn measure_token_weight(text: &str) -> i64 {
    text.chars().map(weight).sum()
}

pub fn estimate_token_weight(weight: i64) -> Estimate {
    Estimate::estimated(-(-weight).div_euclid(WEIGHT_DENOMINATOR), Method::ByteClasses)
}

pub fn sum_context_estimates(estimates: &[Estimate]) -> i64 {
    estimates.iter().map(|estimate| estimate.value.unwrap_or(0)).sum()
}
