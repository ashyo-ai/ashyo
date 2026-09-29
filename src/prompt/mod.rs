//! Serialization inputs and instruct rendering.

mod format;
mod inputs;
mod messages;
mod text;

pub(crate) use crate::text::trim_whitespace;
pub use format::{apply_context_formatting, expand_participant_names};
pub use inputs::{Inputs, InstructValues};
pub use messages::ChatMessage;

use serde::{Deserialize, Serialize};

use crate::chat;
use crate::context::{Collector, Estimate, Provenance};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
}

impl From<chat::Role> for Role {
    fn from(role: chat::Role) -> Self {
        match role {
            chat::Role::User => Role::User,
            chat::Role::Assistant => Role::Assistant,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    SystemPrompt,
    Persona,
    CharacterDescription,
    CharacterPersonality,
    Scenario,
    CharacterExampleMessages,
    ChatMessage,
    /// Rendering adds it itself.
    UserFillerMessage,
}

impl CandidateKind {
    pub fn is_context_row(self) -> bool {
        matches!(
            self,
            CandidateKind::SystemPrompt
                | CandidateKind::Persona
                | CandidateKind::CharacterDescription
                | CandidateKind::CharacterPersonality
                | CandidateKind::Scenario
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub kind: CandidateKind,
    /// The chat, persona or character name, or message; an eviction run names first and last.
    pub source_id: Option<String>,
    pub role: Role,
    /// Shown by a speaker prefix; a past participant differs from the selected one by it.
    pub participant: Option<String>,
    /// An example message's example block, a chat message's turn.
    pub parent_id: Option<String>,
    pub content: String,
    /// The planner drops droppable candidates lowest first.
    pub priority: i32,
    /// A backend counting the prompt's items reuses its cached token count.
    pub source_message: Option<chat::Message>,
    pub estimate: Estimate,
    pub provenance: Provenance,
}

impl Candidate {
    pub fn new(
        kind: CandidateKind,
        role: Role,
        content: String,
        priority: i32,
        collector: Collector,
    ) -> Candidate {
        Candidate {
            kind,
            source_id: None,
            role,
            participant: None,
            parent_id: None,
            content,
            priority,
            source_message: None,
            estimate: Estimate::default(),
            provenance: Provenance::new(collector),
        }
    }
}
