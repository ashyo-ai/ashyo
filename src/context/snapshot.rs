use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;
use uuid::Uuid;

use crate::chat::{Chat, Result, Source, Timestamp};
use crate::config::{Config, GenerationType};
use crate::prompt::{Candidate, Inputs, Macros, Role};

use super::{Budget, Collected, Estimate, EvictionRun, LoreReport, LoreRolls, Transcript, collect_fixed_candidates};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    #[strum(serialize = "Send")]
    Completion,
    #[strum(serialize = "Swipe")]
    CompletionSwipe,
    #[strum(serialize = "Completion Continue")]
    CompletionContinue,
    #[strum(serialize = "/sysgen")]
    Sysgen,
}

impl RequestType {
    pub fn generation_type(self) -> GenerationType {
        match self {
            RequestType::Completion => GenerationType::Send,
            RequestType::CompletionSwipe => GenerationType::Swipe,
            RequestType::CompletionContinue => GenerationType::Continue,
            RequestType::Sysgen => GenerationType::Sysgen,
        }
    }

    pub fn speaker(self) -> Option<Role> {
        match self {
            RequestType::Completion | RequestType::CompletionSwipe => Some(Role::Assistant),
            RequestType::Sysgen => Some(Role::System),
            RequestType::CompletionContinue => None,
        }
    }
}

crate::labels!(RequestType);

#[derive(Clone, Copy)]
pub enum Replan<'a> {
    Overflowed(&'a Snapshot),
    Unbudgeted(&'a Snapshot),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub candidates: Vec<Candidate>,
    pub selected: Vec<usize>,
    pub rejected: Vec<EvictionRun>,
}

impl Plan {
    pub fn new(candidates: Vec<Candidate>) -> Plan {
        let selected = (0..candidates.len()).collect();
        Plan { candidates, selected, rejected: Vec::new() }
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
    pub lore: LoreReport,
    pub measured_count: Option<Estimate>,
    pub backend_count: Option<i64>,
    pub served_model: Option<String>,
    pub served_provider: Option<String>,
    pub streamed_reasoning: bool,
    pub preflight_passes: usize,
    pub overflow_retry: Option<String>,
    pub resent: bool,
    pub request_type: RequestType,
    pub skipped_turn_id: Option<Uuid>,
    pub time_created: Timestamp,
}

impl Snapshot {
    pub fn frame(
        (chat, transcript, macros): (&Chat, &Transcript, &Macros),
        config: &Config,
        mut inputs: Inputs,
        budget: Option<Budget>,
        (request_type, skipped_turn): (RequestType, Option<Uuid>),
        rolls: LoreRolls,
        prompt: Option<&str>,
    ) -> Result<(Snapshot, Option<Candidate>)> {
        let scanned = (transcript, request_type, prompt);
        let Collected { candidates, lore, prompt } =
            collect_fixed_candidates((chat, config), &mut inputs, scanned, (macros, budget), rolls)?;
        let plan = Plan::new(candidates);
        let snapshot = Snapshot::with_source(plan, inputs, budget, request_type, skipped_turn, &chat.source);
        Ok((Snapshot { lore, ..snapshot }, prompt))
    }

    pub fn from_plan(
        plan: Plan,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<Uuid>,
    ) -> Snapshot {
        Snapshot::with_source(plan, inputs, budget, request_type, skipped_turn, &Source::default())
    }

    pub fn with_source(
        plan: Plan,
        inputs: Inputs,
        budget: Option<Budget>,
        request_type: RequestType,
        skipped_turn: Option<Uuid>,
        source: &Source,
    ) -> Snapshot {
        Snapshot {
            id: source.id().to_string(),
            plan,
            inputs,
            budget,
            lore: LoreReport::default(),
            measured_count: None,
            backend_count: None,
            served_model: None,
            served_provider: None,
            streamed_reasoning: false,
            preflight_passes: 0,
            overflow_retry: None,
            resent: false,
            request_type,
            skipped_turn_id: skipped_turn,
            time_created: source.now(),
        }
    }
}
