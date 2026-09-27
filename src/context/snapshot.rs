
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::chat::{Chat, Result, Timestamp};
use crate::config::Config;
use crate::prompt::{Candidate, Inputs};

use super::{Budget, Estimate, EvictionRun, collect_context_candidates};

/// What a generation asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    /// A new reply.
    Completion,
    /// Another alternate of the last turn, generated without it.
    CompletionSwipe,
    /// The last message continued, left open.
    CompletionContinue,
}

/// A generation's candidates partitioned into those the prompt holds and those it evicted.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Every candidate, in prompt order.
    pub candidates: Vec<Candidate>,
    /// The indices into `candidates` of those the prompt holds, in prompt order.
    pub selected: Vec<usize>,
    /// The runs of candidates the planner evicted, each recorded once.
    pub rejected: Vec<EvictionRun>,
}

impl Plan {
    /// A plan selecting every one of `candidates`, rejecting none.
    pub fn new(candidates: Vec<Candidate>) -> Plan {
        let selected = (0..candidates.len()).collect();
        Plan {
            candidates,
            selected,
            rejected: Vec::new(),
        }
    }

    /// The selected candidates, in prompt order.
    pub fn selected_items(&self) -> Vec<Candidate> {
        self.selected
            .iter()
            .map(|&index| self.candidates[index].clone())
            .collect()
    }
}

/// What one generation's prompt is built, estimated, and planned from.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// A fresh random (version 4) uuid.
    pub id: String,
    pub plan: Plan,
    pub inputs: Inputs,
    /// The budget the plan keeps the prompt within, when the connection has a context size.
    pub budget: Option<Budget>,
    /// The whole prompt's count, when a provider or a vocabulary could count it.
    pub measured_count: Option<Estimate>,
    /// The prompt tokens the backend reported using.
    pub backend_count: Option<i64>,
    /// The model the backend reported serving, when it names one.
    pub served_model: Option<String>,
    /// The provider the backend reported serving from, when it names one.
    pub served_provider: Option<String>,
    /// How many times the planner counted the prompt.
    pub preflight_passes: usize,
    /// Why the backend refused the prompt as too long, when this snapshot was planned again
    /// after that refusal.
    pub overflow_retry: Option<String>,
    pub request_type: RequestType,
    /// The turn a swipe leaves out of the prompt.
    pub skipped_turn_id: Option<String>,
    pub time_created: Timestamp,
}

impl Snapshot {
    /// A snapshot of `chat` under the frozen `inputs` and `budget`, created now, its candidates
    /// collected leaving out `skipped_turn`, and all of them selected.
    pub fn new(
        chat: &Chat,
        config: &Config,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<&str>,
    ) -> Result<Snapshot> {
        let candidates = collect_context_candidates(chat, config, &inputs, skipped_turn)?;
        Ok(Snapshot::from_plan(
            Plan::new(candidates),
            inputs,
            budget,
            request_type,
            skipped_turn,
        ))
    }

    /// A snapshot of `plan` under the frozen `inputs` and `budget`, created now.
    pub fn from_plan(
        plan: Plan,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<&str>,
    ) -> Snapshot {
        Snapshot {
            id: Uuid::new_v4().to_string(),
            plan,
            inputs,
            budget,
            measured_count: None,
            backend_count: None,
            served_model: None,
            served_provider: None,
            preflight_passes: 0,
            overflow_retry: None,
            request_type,
            skipped_turn_id: skipped_turn.map(str::to_owned),
            time_created: Timestamp::now(),
        }
    }
}
