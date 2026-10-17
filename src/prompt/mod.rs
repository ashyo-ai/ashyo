mod format;
mod inputs;
mod messages;
mod placement;
mod text;

pub(crate) use crate::text::trim_whitespace;
pub use format::{Macros, apply_context_formatting};
pub use inputs::{Inputs, InstructValues};
pub use messages::ChatMessage;
pub use placement::Placement;

use serde::{Deserialize, Serialize};
use strum::{EnumProperty, IntoStaticStr};

use crate::chat;
use crate::context::{Collector, Estimate, Provenance};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

impl From<chat::Role> for Role {
    fn from(role: chat::Role) -> Self {
        match role {
            chat::Role::User => Role::User,
            chat::Role::Assistant => Role::Assistant,
            chat::Role::System => Role::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, EnumProperty)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    #[strum(serialize = "System prompt", props(overview = "System Prompt"))]
    SystemPrompt,
    #[strum(serialize = "Persona · Description", props(overview = "Persona description"))]
    Persona,
    #[strum(serialize = "Character · Description", props(overview = "Character description"))]
    CharacterDescription,
    #[strum(serialize = "Character · Personality", props(overview = "Character personality"))]
    CharacterPersonality,
    #[strum(serialize = "Character · Scenario", props(overview = "Scenario"))]
    Scenario,
    #[strum(serialize = "Character · Example Messages", props(overview = "Example messages"))]
    CharacterExampleMessages,
    #[strum(serialize = "Lore (early)", props(overview = "Lore (early)"))]
    LoreEarly,
    #[strum(serialize = "Lore (late)", props(overview = "Lore (late)"))]
    LoreLate,
    #[strum(serialize = "Turn", props(overview = "Chat Message"))]
    ChatMessage,
    #[strum(serialize = "User Filler Message", props(overview = "User Filler Message"))]
    UserFillerMessage,
    #[strum(serialize = "/sysgen prompt", props(overview = "/sysgen prompt"))]
    SysgenPrompt,
}

impl CandidateKind {
    fn is_context_row(self) -> bool {
        matches!(
            self,
            CandidateKind::SystemPrompt
                | CandidateKind::Persona
                | CandidateKind::CharacterDescription
                | CandidateKind::CharacterPersonality
                | CandidateKind::Scenario
                | CandidateKind::LoreEarly
                | CandidateKind::LoreLate
        )
    }

    pub fn is_lore(self) -> bool {
        matches!(self, CandidateKind::LoreEarly | CandidateKind::LoreLate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Lore {
    pub entry: usize,
    pub label: String,
    #[serde(skip)]
    pub merge_position: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub source_id: Option<String>,
    pub role: Role,
    pub placement: Placement,
    pub participant: Option<String>,
    pub parent_id: Option<String>,
    pub content: String,
    pub priority: i32,
    pub source_message: Option<chat::Message>,
    pub lore: Option<Lore>,
    pub estimate: Estimate,
    pub provenance: Provenance,
}

impl Candidate {
    pub fn new(kind: CandidateKind, role: Role, content: String, priority: i32, collector: Collector) -> Candidate {
        Candidate {
            kind,
            source_id: None,
            role,
            placement: Placement::Top,
            participant: None,
            parent_id: None,
            content,
            priority,
            source_message: None,
            lore: None,
            estimate: Estimate::default(),
            provenance: Provenance::new(collector),
        }
    }

    pub fn is_context_row(&self) -> bool {
        self.kind.is_context_row() && self.placement.is_top()
    }
}
