use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;

use crate::prompt::Candidate;

use super::{Estimate, Numbers, sum_context_estimates};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum RejectionKind {
    #[default]
    #[strum(serialize = "Evicted messages")]
    EvictedRange,
    #[strum(serialize = "Evicted lore entries")]
    EvictedLore,
}

crate::labels!(RejectionKind, EvictionStrategy);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum EvictionStrategy {
    #[strum(serialize = "Evicted before any chat message to fit the context budget.")]
    BeforeAnyChatMessage,
    #[strum(serialize = "Evicted last-listed first to fit the context budget.")]
    LastListedFirst,
    #[default]
    #[strum(serialize = "Evicted oldest-first to fit the context budget.")]
    OldestFirst,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EvictedEntry {
    pub header: String,
    pub estimate: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EvictionRun {
    pub kind: RejectionKind,
    pub count: usize,
    pub estimate_sum: i64,
    pub strategy: EvictionStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<EvictedEntry>,
}

impl EvictionRun {
    pub fn new(items: &[&Candidate], strategy: EvictionStrategy) -> EvictionRun {
        let estimates: Vec<Estimate> = items.iter().map(|item| item.estimate).collect();
        EvictionRun {
            kind: RejectionKind::EvictedRange,
            count: items.len(),
            estimate_sum: sum_context_estimates(&estimates),
            strategy,
            entries: Vec::new(),
        }
    }

    pub fn lore(items: &[&Candidate]) -> EvictionRun {
        let entries = (items.iter())
            .map(|item| EvictedEntry {
                header: item.header(Numbers::Live(None, None)),
                estimate: item.estimate.value.unwrap_or(0),
            })
            .collect();
        EvictionRun {
            kind: RejectionKind::EvictedLore,
            entries,
            ..EvictionRun::new(items, EvictionStrategy::LastListedFirst)
        }
    }
}
