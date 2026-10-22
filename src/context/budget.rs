use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::chat::{Chat, Error, Result};
use crate::config::{Config, Kind};
use crate::prompt::Inputs;

use super::{LoreBudget, PromptEstimate, ProviderCounts, Snapshot};

pub const ESTIMATOR_MARGIN: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Budget {
    pub context_size: i64,
    pub generation_reserve: i64,
    pub margin: i64,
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
    pub used: i64,
    pub limit: i64,
    pub remaining: i64,
    pub over: bool,
    pub lore: Option<LoreBudget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetRow {
    pub label: &'static str,
    pub value: i64,
    pub of: Option<i64>,
}

impl PromptBudget {
    pub fn rows(&self) -> Vec<BudgetRow> {
        let limits = self.budget;
        let row = |label, value| BudgetRow { label, value, of: None };
        let lore = self.lore.map(|lore| BudgetRow { label: "Lore budget", value: lore.used, of: Some(lore.budget) });
        [
            row("Context size", limits.context_size),
            row("Generation reserve", limits.generation_reserve),
            row("Estimator margin", limits.margin),
            row("Effective budget", limits.effective),
        ]
        .into_iter()
        .chain(lore)
        .chain([row("Remaining", self.remaining)])
        .collect()
    }
}

pub fn effective_context_size(chat: &Chat, config: &Config) -> Result<Option<i64>> {
    Ok(chat.state.setting(config, Kind::Connection, "context_size")?.value.as_i64())
}

pub fn fetch_chat_connection_context_size(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> Option<i64> {
    let auto_update =
        chat.state.setting(config, Kind::Connection, "context_size_auto_update").ok()?.value.as_bool().unwrap_or(false);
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

pub fn ensure_chat_context_size(chat: &mut Chat, config: &Config, provider: &dyn ProviderCounts) -> Result<()> {
    if effective_context_size(chat, config)?.is_none() {
        update_chat_connection_context_size(chat, config, provider)?;
        if effective_context_size(chat, config)?.is_none() {
            return Err(Error::UnknownContextSize);
        }
    }
    Ok(())
}

pub fn freeze_context_budget(chat: &Chat, config: &Config, inputs: &Inputs) -> Result<Option<Budget>> {
    let Some(context_size) = effective_context_size(chat, config)? else {
        return Ok(None);
    };
    let reserve =
        chat.state.setting(config, Kind::samplers(inputs.protocol), "max_tokens")?.value.as_i64().unwrap_or_default();
    let margin = inputs.provider.adapter().estimator_margin(inputs.protocol);
    Ok(Some(Budget::new(context_size, reserve, margin)))
}

pub fn build_prompt_budget(snapshot: &Snapshot, estimate: &PromptEstimate) -> Option<PromptBudget> {
    let budget = snapshot.budget?;
    let (used, limit) = match &snapshot.measured_count {
        Some(count) => (count.value.unwrap_or_default(), budget.effective + budget.margin),
        None => (estimate.total, budget.effective),
    };
    let (remaining, over) = (limit - used, used > limit);
    Some(PromptBudget { budget, used, limit, remaining, over, lore: snapshot.lore.budget })
}
