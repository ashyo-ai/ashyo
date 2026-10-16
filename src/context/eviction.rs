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

impl RejectionKind {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionPolicy {
    #[default]
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum EvictionStrategy {
    #[strum(serialize = "Evicted by priority to fit the context budget.")]
    Priority,
    #[default]
    #[strum(serialize = "Evicted oldest-first to fit the context budget.")]
    OldestFirst,
}

impl EvictionStrategy {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EvictedEntry {
    pub header: String,
    pub estimate: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EvictionRun {
    pub kind: RejectionKind,
    pub first_source_id: Option<String>,
    pub last_source_id: Option<String>,
    pub count: usize,
    pub estimate_sum: i64,
    pub policy: EvictionPolicy,
    pub strategy: EvictionStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<EvictedEntry>,
}

impl EvictionRun {
    pub fn new(items: &[&Candidate], policy: EvictionPolicy, strategy: EvictionStrategy) -> EvictionRun {
        let estimates: Vec<Estimate> = items.iter().map(|item| item.estimate).collect();
        EvictionRun {
            kind: RejectionKind::EvictedRange,
            first_source_id: items.first().and_then(|item| item.source_id.clone()),
            last_source_id: items.last().and_then(|item| item.source_id.clone()),
            count: items.len(),
            estimate_sum: sum_context_estimates(&estimates),
            policy,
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
            ..EvictionRun::new(items, EvictionPolicy::Budget, EvictionStrategy::Priority)
        }
    }
}
