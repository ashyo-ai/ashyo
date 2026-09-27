
use crate::chat::{Chat, Result};
use crate::config::Config;
use crate::prompt::{Candidate, Inputs};

use super::{Estimate, collect_context_candidates};

/// What a generation asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestType {
    /// A new reply.
    Completion,
    /// The last message continued, left open.
    CompletionContinue,
}

/// A generation's candidates and which of them the prompt holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Every candidate, in prompt order.
    pub candidates: Vec<Candidate>,
    /// The indices into `candidates` of those the prompt holds, in prompt order.
    pub selected: Vec<usize>,
}

impl Plan {
    /// A plan selecting every one of `candidates`.
    pub fn new(candidates: Vec<Candidate>) -> Plan {
        let selected = (0..candidates.len()).collect();
        Plan {
            candidates,
            selected,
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

/// What one generation's prompt is built and estimated from.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub plan: Plan,
    pub inputs: Inputs,
    /// The whole prompt's count, when a provider or a vocabulary could count it.
    pub measured_count: Option<Estimate>,
    /// The prompt tokens the backend reported using.
    pub backend_count: Option<i64>,
    /// The model the backend reported serving, when it names one.
    pub served_model: Option<String>,
    /// The provider the backend reported serving from, when it names one.
    pub served_provider: Option<String>,
    pub request_type: RequestType,
}

impl Snapshot {
    /// A snapshot of `chat` under the frozen `inputs`, its candidates collected leaving out
    /// `skipped_turn`, and all of them selected.
    pub fn new(
        chat: &Chat,
        config: &Config,
        inputs: Inputs,
        request_type: RequestType,
        skipped_turn: Option<&str>,
    ) -> Result<Snapshot> {
        let candidates = collect_context_candidates(chat, config, &inputs, skipped_turn)?;
        Ok(Snapshot {
            plan: Plan::new(candidates),
            inputs,
            measured_count: None,
            backend_count: None,
            served_model: None,
            served_provider: None,
            request_type,
        })
    }
}
