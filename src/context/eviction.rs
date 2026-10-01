use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;

use crate::prompt::Candidate;

use super::{Estimate, sum_context_estimates};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum RejectionKind {
    #[default]
    #[strum(serialize = "Evicted messages")]
    EvictedRange,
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
#[serde(default)]
pub struct EvictionRun {
    pub kind: RejectionKind,
    pub first_source_id: Option<String>,
    pub last_source_id: Option<String>,
    pub count: usize,
    pub estimate_sum: i64,
    pub policy: EvictionPolicy,
    pub strategy: EvictionStrategy,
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
        }
    }
}
