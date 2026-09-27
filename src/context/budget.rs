
use std::collections::HashMap;

use serde_json::json;

use crate::chat::{Chat, Error, Result};
use crate::config::{Config, Kind, Protocol, ProviderKey};
use crate::prompt::Inputs;

use super::{PromptEstimate, ProviderCounts, Snapshot};

/// The margin an estimate is assumed to fall short of the backend's count by, until a parity
/// delta is learned.
pub const COLD_START_ESTIMATOR_MARGIN: i64 = 500;

/// A generation's token budget, frozen once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Budget {
    pub context_size: i64,
    /// The tokens held back for the reply: the samplers' `max_tokens`.
    pub generation_reserve: i64,
    /// The tokens held back for the estimate falling short of the backend's count.
    pub margin: i64,
    /// What the prompt may use: the context size less the reserve and the margin; negative when
    /// they exceed it.
    pub effective: i64,
}

impl Budget {
    /// The budget of `context_size` less `generation_reserve` and `margin`.
    pub fn new(context_size: i64, generation_reserve: i64, margin: i64) -> Budget {
        Budget {
            context_size,
            generation_reserve,
            margin,
            effective: context_size - generation_reserve - margin,
        }
    }
}

/// A priced prompt's use of its budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PromptBudget {
    pub budget: Budget,
    /// The prompt's tokens: its measured count, else its estimate's total.
    pub used: i64,
    /// The effective budget less what the prompt uses; negative when it is over.
    pub remaining: i64,
    /// Whether the prompt uses more than the effective budget.
    pub over: bool,
}

/// The connection's context size, through the chat's overrides; none when it has none.
pub fn effective_context_size(chat: &Chat, config: &Config) -> Result<Option<i64>> {
    Ok(chat
        .setting(config, Kind::Connection, "context_size")?
        .value
        .as_i64())
}

/// The context size `provider` reports for the connection, when the connection has none or
/// updates it automatically and the provider reports a positive one.
pub fn fetch_chat_connection_context_size(
    chat: &Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
) -> Option<i64> {
    let auto_update = chat
        .setting(config, Kind::Connection, "context_size_auto_update")
        .ok()?
        .value
        .as_bool()
        .unwrap_or(false);
    if effective_context_size(chat, config).ok()?.is_none() || auto_update {
        provider.max_context_size().filter(|&size| size > 0)
    } else {
        None
    }
}

/// Override the connection's context size with the one `provider` reports, when it is fetched.
pub fn update_chat_connection_context_size(
    chat: &mut Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
) -> Result<()> {
    if let Some(size) = fetch_chat_connection_context_size(chat, config, provider) {
        chat.set_setting(config, Kind::Connection, "context_size", &json!(size))?;
    }
    Ok(())
}

/// Give the connection a context size: when it has none, the one `provider` reports; an error
/// when there is still none.
pub fn ensure_chat_context_size(
    chat: &mut Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
) -> Result<()> {
    if effective_context_size(chat, config)?.is_none() {
        update_chat_connection_context_size(chat, config, provider)?;
        if effective_context_size(chat, config)?.is_none() {
            return Err(Error::UnknownContextSize);
        }
    }
    Ok(())
}

/// The margin an estimate for `provider` over `protocol` is assumed to fall short by: none for
/// koboldcpp's text completions, whose backend counts the exact prompt; else the cold-start
/// margin.
pub fn estimator_margin(provider: ProviderKey, protocol: Protocol) -> i64 {
    match (provider, protocol) {
        (ProviderKey::Koboldcpp, Protocol::TextCompletions) => 0,
        _ => COLD_START_ESTIMATOR_MARGIN,
    }
}

/// The shape of a prompt a parity delta is learned for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParityKey {
    pub provider: ProviderKey,
    pub protocol: Protocol,
    pub model: Option<String>,
    /// The instruct template's name, for text completions only.
    pub instruct_template: Option<String>,
}

impl ParityKey {
    /// The shape of the prompt the frozen `inputs` render.
    pub fn of(inputs: &Inputs) -> ParityKey {
        ParityKey {
            provider: inputs.provider,
            protocol: inputs.protocol,
            model: inputs.model.clone(),
            instruct_template: inputs.instruct_template.clone(),
        }
    }
}

/// How far the backend's count of a prompt came out from the count measured for it, the latest
/// per prompt shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParityDeltas {
    deltas: HashMap<ParityKey, i64>,
}

impl ParityDeltas {
    /// The latest delta learned for the shape of the prompt `inputs` render.
    pub fn delta(&self, inputs: &Inputs) -> Option<i64> {
        self.deltas.get(&ParityKey::of(inputs)).copied()
    }

    /// Learn `delta` for the shape of the prompt `inputs` render, replacing the one before.
    pub fn record(&mut self, inputs: &Inputs, delta: i64) {
        self.deltas.insert(ParityKey::of(inputs), delta);
    }

    /// Learn the snapshot's delta: the backend's count less the measured count, when it has
    /// both.
    pub fn reconcile_prompt_parity(&mut self, snapshot: &Snapshot) {
        if let (Some(expected), Some(actual)) = (
            snapshot.measured_count.and_then(|count| count.value),
            snapshot.backend_count,
        ) {
            self.record(&snapshot.inputs, actual - expected);
        }
    }

    /// The margin of a budget for the prompt `inputs` render: its learned delta, else the
    /// estimator margin of its provider and protocol; never below none.
    fn margin(&self, inputs: &Inputs) -> i64 {
        self.delta(inputs)
            .unwrap_or_else(|| estimator_margin(inputs.provider, inputs.protocol))
            .max(0)
    }
}

/// Freeze the budget of a generation in `chat` from the frozen `inputs`: the connection's
/// context size less the samplers' `max_tokens` and the margin `parity` gives the prompt; none
/// when the connection has no context size.
pub fn freeze_context_budget(
    chat: &Chat,
    config: &Config,
    inputs: &Inputs,
    parity: &ParityDeltas,
) -> Result<Option<Budget>> {
    let Some(context_size) = effective_context_size(chat, config)? else {
        return Ok(None);
    };
    let reserve = chat
        .setting(config, Kind::samplers(inputs.protocol), "max_tokens")?
        .value
        .as_i64()
        .unwrap_or_default();
    Ok(Some(Budget::new(
        context_size,
        reserve,
        parity.margin(inputs),
    )))
}

/// The snapshot's use of its budget, priced as `estimate`; none without a budget.
pub fn build_prompt_budget(snapshot: &Snapshot, estimate: &PromptEstimate) -> Option<PromptBudget> {
    let budget = snapshot.budget?;
    let used = match &snapshot.measured_count {
        Some(count) => count.value.unwrap_or_default(),
        None => estimate.total,
    };
    Some(PromptBudget {
        budget,
        used,
        remaining: budget.effective - used,
        over: used > budget.effective,
    })
}
