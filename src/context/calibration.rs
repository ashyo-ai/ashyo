
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::{Add, Div, Mul, Sub};

use super::{Method, Snapshot};

/// The most samples kept per model and provider, the newest.
const ENVELOPE_SAMPLE_LIMIT: usize = 32;

/// An exact rational number, in lowest terms with a positive denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ratio {
    numerator: i128,
    denominator: i128,
}

fn gcd(a: i128, b: i128) -> i128 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl Ratio {
    /// `numerator / denominator`, which must not be zero.
    fn new(numerator: i128, denominator: i128) -> Ratio {
        let divisor = gcd(numerator, denominator) * denominator.signum();
        Ratio {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        }
    }

    pub fn abs(self) -> Ratio {
        Ratio {
            numerator: self.numerator.abs(),
            ..self
        }
    }

    /// The least integer not below it.
    pub fn ceil(self) -> i64 {
        (-(-self.numerator).div_euclid(self.denominator)) as i64
    }
}

impl From<i64> for Ratio {
    fn from(value: i64) -> Ratio {
        Ratio {
            numerator: value.into(),
            denominator: 1,
        }
    }
}

impl Add for Ratio {
    type Output = Ratio;

    fn add(self, other: Ratio) -> Ratio {
        Ratio::new(
            self.numerator * other.denominator + other.numerator * self.denominator,
            self.denominator * other.denominator,
        )
    }
}

impl Sub for Ratio {
    type Output = Ratio;

    fn sub(self, other: Ratio) -> Ratio {
        Ratio::new(
            self.numerator * other.denominator - other.numerator * self.denominator,
            self.denominator * other.denominator,
        )
    }
}

impl Mul for Ratio {
    type Output = Ratio;

    fn mul(self, other: Ratio) -> Ratio {
        Ratio::new(
            self.numerator * other.numerator,
            self.denominator * other.denominator,
        )
    }
}

impl Div for Ratio {
    type Output = Ratio;

    fn div(self, other: Ratio) -> Ratio {
        Ratio::new(
            self.numerator * other.denominator,
            self.denominator * other.numerator,
        )
    }
}

impl Ord for Ratio {
    fn cmp(&self, other: &Ratio) -> Ordering {
        (self.numerator * other.denominator).cmp(&(other.numerator * self.denominator))
    }
}

impl PartialOrd for Ratio {
    fn partial_cmp(&self, other: &Ratio) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The overhead a backend reported beyond the tokenized items of a prompt of `messages`
/// messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sample {
    pub messages: i64,
    pub overhead: i64,
}

/// A least-squares line through samples: `fixed` plus `envelope` per message, with the largest
/// distance of a sample from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fit {
    pub fixed: Ratio,
    pub envelope: Ratio,
    pub residual: Ratio,
}

impl Fit {
    /// The overhead the fit predicts for `messages` messages.
    pub fn predict(&self, messages: i64) -> Ratio {
        self.fixed + self.envelope * Ratio::from(messages)
    }
}

/// The samples of a model and provider, newest first, and their fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub samples: Vec<Sample>,
    /// None until the samples hold two distinct message counts.
    pub fit: Option<Fit>,
}

/// The least-squares fit of `samples`, if they hold two distinct message counts.
fn fit_envelope_samples(samples: &[Sample]) -> Option<Fit> {
    let first = samples.first()?.messages;
    if samples.iter().all(|sample| sample.messages == first) {
        return None;
    }
    let size = Ratio::from(samples.len() as i64);
    let sum =
        |value: fn(&Sample) -> Ratio| samples.iter().map(value).fold(Ratio::from(0), Add::add);
    let mean_messages = sum(|sample| Ratio::from(sample.messages)) / size;
    let mean_overhead = sum(|sample| Ratio::from(sample.overhead)) / size;
    let mut variance = Ratio::from(0);
    let mut covariance = Ratio::from(0);
    for sample in samples {
        let messages = Ratio::from(sample.messages) - mean_messages;
        variance = variance + messages * messages;
        covariance = covariance + messages * (Ratio::from(sample.overhead) - mean_overhead);
    }
    let envelope = covariance / variance;
    let fixed = mean_overhead - envelope * mean_messages;
    let fit = Fit {
        fixed,
        envelope,
        residual: Ratio::from(0),
    };
    let residual = samples
        .iter()
        .map(|sample| (Ratio::from(sample.overhead) - fit.predict(sample.messages)).abs())
        .fold(Ratio::from(0), Ratio::max);
    Some(Fit { residual, ..fit })
}

/// Whether the snapshot selects items and a vocabulary counted every one of them.
fn all_tokenized_context_items(snapshot: &Snapshot) -> bool {
    let plan = &snapshot.plan;
    !plan.selected.is_empty()
        && plan
            .selected
            .iter()
            .all(|&index| plan.candidates[index].estimate.method == Method::Tokenizer)
}

/// The tokens of the snapshot's selected items.
pub fn sum_tokenized_context_items(snapshot: &Snapshot) -> i64 {
    let plan = &snapshot.plan;
    plan.selected
        .iter()
        .map(|&index| plan.candidates[index].estimate.value.unwrap_or(0))
        .sum()
}

/// The envelopes sampled so far, by model and provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Calibration {
    envelopes: BTreeMap<(String, String), Envelope>,
}

impl Calibration {
    /// The envelope of `model` served by `provider`, once sampled.
    pub fn envelope(&self, model: &str, provider: &str) -> Option<&Envelope> {
        self.envelopes.get(&(model.to_owned(), provider.to_owned()))
    }

    /// Add a sample of `overhead` for `messages` messages to the envelope of `model` served by
    /// `provider`, keeping the newest samples, and refit it.
    pub fn record_envelope_sample(
        &mut self,
        model: &str,
        provider: &str,
        messages: i64,
        overhead: i64,
    ) {
        let envelope = self
            .envelopes
            .entry((model.to_owned(), provider.to_owned()))
            .or_insert_with(|| Envelope {
                samples: Vec::new(),
                fit: None,
            });
        envelope.samples.insert(0, Sample { messages, overhead });
        envelope.samples.truncate(ENVELOPE_SAMPLE_LIMIT);
        envelope.fit = fit_envelope_samples(&envelope.samples);
    }

    /// Of the fits of `model`, those of `providers` only unless there are none, the one
    /// predicting the most overhead for `messages` messages; the first found among equals.
    pub fn select_envelope_fit(
        &self,
        model: &str,
        providers: &[String],
        messages: i64,
    ) -> Option<&Fit> {
        let mut best: Option<&Fit> = None;
        for ((fit_model, provider), envelope) in &self.envelopes {
            let Some(fit) = &envelope.fit else {
                continue;
            };
            if fit_model == model
                && (providers.is_empty() || providers.contains(provider))
                && best.is_none_or(|best| fit.predict(messages) > best.predict(messages))
            {
                best = Some(fit);
            }
        }
        best
    }

    /// The fit for the snapshot's model among `providers`, when a vocabulary counted every
    /// selected item: the one predicting the most overhead for the selected items.
    pub fn select_prompt_envelope_fit(
        &self,
        snapshot: &Snapshot,
        providers: &[String],
    ) -> Option<&Fit> {
        if !all_tokenized_context_items(snapshot) {
            return None;
        }
        let model = snapshot.inputs.model.as_deref()?;
        self.select_envelope_fit(model, providers, snapshot.plan.selected.len() as i64)
    }

    /// Sample the snapshot's overhead: the backend's count less the tokenized items, for the
    /// selected items' count, under its model and the provider that served it. Only when the
    /// backend reported a count and a provider, served the model asked for or named none, and a
    /// vocabulary counted every selected item.
    pub fn record_prompt_envelope_sample(&mut self, snapshot: &Snapshot) {
        let (Some(backend), Some(provider), Some(model)) = (
            snapshot.backend_count,
            &snapshot.served_provider,
            &snapshot.inputs.model,
        ) else {
            return;
        };
        let served = snapshot.served_model.as_ref();
        if served.is_none_or(|served| served == model) && all_tokenized_context_items(snapshot) {
            self.record_envelope_sample(
                model,
                provider,
                snapshot.plan.selected.len() as i64,
                backend - sum_tokenized_context_items(snapshot),
            );
        }
    }
}
