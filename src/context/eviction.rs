
use serde::{Deserialize, Serialize};

use crate::prompt::Candidate;

use super::{Estimate, sum_context_estimates};

/// What a rejected row of a plan is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionKind {
    /// A run of candidates evicted together.
    EvictedRange,
}

/// Why an eviction run was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionPolicy {
    /// To fit the context budget.
    Budget,
}

/// The order an eviction run was dropped in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionStrategy {
    /// Lowest priority first: the example messages.
    Priority,
    /// Oldest first: a contiguous run of chat messages.
    OldestFirst,
}

/// Candidates evicted together to fit the context budget.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EvictionRun {
    /// The source of the first evicted candidate.
    pub first_source_id: Option<String>,
    /// The source of the last evicted candidate.
    pub last_source_id: Option<String>,
    /// How many candidates were evicted.
    pub count: usize,
    /// Their estimates' tokens summed.
    pub estimate_sum: i64,
    pub policy: EvictionPolicy,
    pub strategy: EvictionStrategy,
}

impl EvictionRun {
    /// The run of `items`, evicted for `policy` in the order `strategy` gives.
    pub fn new(
        items: &[&Candidate],
        policy: EvictionPolicy,
        strategy: EvictionStrategy,
    ) -> EvictionRun {
        let estimates: Vec<Estimate> = items.iter().map(|item| item.estimate).collect();
        EvictionRun {
            first_source_id: items.first().and_then(|item| item.source_id.clone()),
            last_source_id: items.last().and_then(|item| item.source_id.clone()),
            count: items.len(),
            estimate_sum: sum_context_estimates(&estimates),
            policy,
            strategy,
        }
    }
}
