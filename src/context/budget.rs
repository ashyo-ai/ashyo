use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::chat::{Chat, Error, Result};
use crate::config::{Config, Kind, Protocol, ProviderKey};
use crate::prompt::Inputs;

use super::{PromptEstimate, ProviderCounts, Snapshot};

/// Assumed shortfall of an estimate against the backend's count until a parity delta is learned.
pub const COLD_START_ESTIMATOR_MARGIN: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Budget {
    pub context_size: i64,
    /// The samplers' `max_tokens`.
    pub generation_reserve: i64,
    pub margin: i64,
    /// Negative when the reserve and margin exceed the context size.
    pub effective: i64,
}

impl Budget {
    pub fn new(context_size: i64, generation_reserve: i64, margin: i64) -> Budget {
        Budget { context_size, generation_reserve, margin, effective: context_size - generation_reserve - margin }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PromptBudget {
    pub budget: Budget,
    /// Its measured count, else its estimate's total.
    pub used: i64,
    /// Negative when it is over.
    pub remaining: i64,
    pub over: bool,
}

/// A line of the budget as the itemization shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetRow {
    pub label: &'static str,
    pub description: &'static str,
    pub value: i64,
}

impl PromptBudget {
    /// Its limits, then the remaining, last.
    pub fn rows(&self) -> [BudgetRow; 5] {
        let limits = self.budget;
        let row = |label, description, value| BudgetRow { label, description, value };
        [
            row("Context size", "The context window the connection is configured for.", limits.context_size),
            row(
                "Generation reserve",
                "Tokens withheld for the reply, taken from the max tokens sampler.",
                limits.generation_reserve,
            ),
            row(
                "Estimator margin",
                "Headroom withheld to absorb estimation error. Zero when the count is exact.",
                limits.margin,
            ),
            row(
                "Effective budget",
                "Context size less the generation reserve and the estimator margin.",
                limits.effective,
            ),
            row("Remaining", "Effective budget less the prompt total.", self.remaining),
        ]
    }
}

/// Through the chat's overrides.
pub fn effective_context_size(chat: &Chat, config: &Config) -> Result<Option<i64>> {
    Ok(chat.setting(config, Kind::Connection, "context_size")?.value.as_i64())
}

/// Only when the connection has none or updates it automatically, and the report is positive.
pub fn fetch_chat_connection_context_size(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> Option<i64> {
    let auto_update =
        chat.setting(config, Kind::Connection, "context_size_auto_update").ok()?.value.as_bool().unwrap_or(false);
    if effective_context_size(chat, config).ok()?.is_none() || auto_update {
        provider.max_context_size().filter(|&size| size > 0)
    } else {
        None
    }
}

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

/// An error when there is still none after asking `provider`.
pub fn ensure_chat_context_size(chat: &mut Chat, config: &Config, provider: &dyn ProviderCounts) -> Result<()> {
    if effective_context_size(chat, config)?.is_none() {
        update_chat_connection_context_size(chat, config, provider)?;
        if effective_context_size(chat, config)?.is_none() {
            return Err(Error::UnknownContextSize);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParityKey {
    pub provider: ProviderKey,
    pub protocol: Protocol,
    pub model: Option<String>,
    /// For text completions only.
    pub instruct_template: Option<String>,
}

impl ParityKey {
    pub fn of(inputs: &Inputs) -> ParityKey {
        ParityKey {
            provider: inputs.provider,
            protocol: inputs.protocol,
            model: inputs.model.clone(),
            instruct_template: inputs.instruct_template.clone(),
        }
    }
}

/// The backend's count less the measured count, the latest per prompt shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParityDeltas {
    deltas: HashMap<ParityKey, i64>,
}

impl ParityDeltas {
    pub fn delta(&self, inputs: &Inputs) -> Option<i64> {
        self.deltas.get(&ParityKey::of(inputs)).copied()
    }

    pub fn record(&mut self, inputs: &Inputs, delta: i64) {
        self.deltas.insert(ParityKey::of(inputs), delta);
    }

    /// Rekey every delta learned under the instruct template `name` to `new_name`.
    pub fn rename_instruct_template(&mut self, name: &str, new_name: &str) {
        let keys: Vec<ParityKey> =
            (self.deltas.keys()).filter(|key| key.instruct_template.as_deref() == Some(name)).cloned().collect();
        for mut key in keys {
            let delta = self.deltas.remove(&key).expect("the key was just listed");
            key.instruct_template = Some(new_name.to_owned());
            self.deltas.insert(key, delta);
        }
    }

    pub fn reconcile_prompt_parity(&mut self, snapshot: &Snapshot) {
        if let (Some(expected), Some(actual)) =
            (snapshot.measured_count.and_then(|count| count.value), snapshot.backend_count)
        {
            self.record(&snapshot.inputs, actual - expected);
        }
    }

    /// The learned delta, else the provider's estimator margin; never below zero.
    fn margin(&self, inputs: &Inputs) -> i64 {
        self.delta(inputs).unwrap_or_else(|| inputs.provider.adapter().estimator_margin(inputs.protocol)).max(0)
    }
}

/// None when the connection has no context size.
pub fn freeze_context_budget(
    chat: &Chat,
    config: &Config,
    inputs: &Inputs,
    parity: &ParityDeltas,
) -> Result<Option<Budget>> {
    let Some(context_size) = effective_context_size(chat, config)? else {
        return Ok(None);
    };
    let reserve =
        chat.setting(config, Kind::samplers(inputs.protocol), "max_tokens")?.value.as_i64().unwrap_or_default();
    Ok(Some(Budget::new(context_size, reserve, parity.margin(inputs))))
}

pub fn build_prompt_budget(snapshot: &Snapshot, estimate: &PromptEstimate) -> Option<PromptBudget> {
    let budget = snapshot.budget?;
    let used = match &snapshot.measured_count {
        Some(count) => count.value.unwrap_or_default(),
        None => estimate.total,
    };
    Some(PromptBudget { budget, used, remaining: budget.effective - used, over: used > budget.effective })
}
