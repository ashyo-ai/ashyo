use serde::{Deserialize, Serialize};

use crate::prompt::Candidate;

use super::{Estimate, sum_context_estimates};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionKind {
    #[default]
    EvictedRange,
}

impl RejectionKind {
    pub fn label(self) -> &'static str {
        match self {
            RejectionKind::EvictedRange => "Evicted messages",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionPolicy {
    #[default]
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionStrategy {
    /// Lowest priority first: the example messages.
    Priority,
    /// Oldest first: a contiguous run of chat messages.
    #[default]
    OldestFirst,
}

impl EvictionStrategy {
    /// Why the run was evicted.
    pub fn label(self) -> &'static str {
        match self {
            EvictionStrategy::OldestFirst => "Evicted oldest-first to fit the context budget.",
            EvictionStrategy::Priority => "Evicted by priority to fit the context budget.",
        }
    }
}

/// A field a record lacks reads as its default.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EvictionRun {
    pub kind: RejectionKind,
    pub first_source_id: Option<String>,
    pub last_source_id: Option<String>,
    pub count: usize,
    /// Their estimates' tokens summed.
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
