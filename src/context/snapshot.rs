use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;
use uuid::Uuid;

use crate::chat::{Chat, Result, Timestamp};
use crate::config::Config;
use crate::prompt::{Candidate, Inputs};

use super::{Budget, Estimate, EvictionRun, collect_context_candidates, collect_fixed_candidates};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    #[strum(serialize = "Send")]
    Completion,
    #[strum(serialize = "Swipe")]
    CompletionSwipe,
    #[strum(serialize = "Completion Continue")]
    CompletionContinue,
}

impl RequestType {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Elided {
    pub items: usize,
    pub messages: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub candidates: Vec<Candidate>,
    pub selected: Vec<usize>,
    pub rejected: Vec<EvictionRun>,
    pub elided: Elided,
}

impl Plan {
    pub fn new(candidates: Vec<Candidate>) -> Plan {
        let selected = (0..candidates.len()).collect();
        Plan { candidates, selected, rejected: Vec::new(), elided: Elided::default() }
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len() + self.elided.items
    }

    pub fn selected_items(&self) -> Vec<Candidate> {
        self.selected.iter().map(|&index| self.candidates[index].clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub id: String,
    pub plan: Plan,
    pub inputs: Inputs,
    pub budget: Option<Budget>,
    pub measured_count: Option<Estimate>,
    pub backend_count: Option<i64>,
    pub served_model: Option<String>,
    pub served_provider: Option<String>,
    pub preflight_passes: usize,
    pub overflow_retry: Option<String>,
    pub resent: bool,
    pub request_type: RequestType,
    pub skipped_turn_id: Option<String>,
    pub time_created: Timestamp,
}

impl Snapshot {
    pub fn new(
        chat: &Chat,
        config: &Config,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<&str>,
    ) -> Result<Snapshot> {
        let candidates = collect_context_candidates(chat, config, &inputs, skipped_turn)?;
        Ok(Snapshot::from_plan(Plan::new(candidates), inputs, budget, request_type, skipped_turn))
    }

    pub fn frame(
        chat: &Chat,
        config: &Config,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<&str>,
    ) -> Result<Snapshot> {
        let candidates = collect_fixed_candidates(chat, config, &inputs)?;
        Ok(Snapshot::from_plan(Plan::new(candidates), inputs, budget, request_type, skipped_turn))
    }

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
            resent: false,
            request_type,
            skipped_turn_id: skipped_turn.map(str::to_owned),
            time_created: Timestamp::now(),
        }
    }
}
