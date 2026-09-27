
mod format;
mod inputs;
mod messages;
mod text;

pub(crate) use format::trim_whitespace;
pub use format::{apply_context_formatting, expand_participant_names};
pub use inputs::{Inputs, InstructValues};
pub use messages::ChatMessage;

use crate::chat;
use crate::context::{Collector, Estimate, Provenance};

/// The role a prompt item speaks with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// What a prompt candidate holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateKind {
    SystemPrompt,
    Persona,
    CharacterDescription,
    CharacterPersonality,
    Scenario,
    CharacterExampleMessages,
    ChatMessage,
    /// The instruct template's user filler message, which rendering adds itself.
    UserFillerMessage,
}

impl CandidateKind {
    /// Whether a context-template row renders the candidate into the story string.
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

/// An item that may go into a prompt, in prompt order.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub role: Role,
    /// The persona or character name of who speaks it, if any: the name a speaker prefix shows,
    /// and the identity a past participant differs from the selected persona or character by.
    pub participant: Option<String>,
    /// What groups it: an example message's example block, a chat message's turn.
    pub parent_id: Option<String>,
    pub content: String,
    /// The order the planner drops droppable candidates in, lowest first.
    pub priority: i32,
    /// What it costs in tokens, once estimated.
    pub estimate: Estimate,
    /// What collected it.
    pub provenance: Provenance,
}

impl Candidate {
    /// A candidate of `kind` speaking with `role`, without participant or parent, not yet
    /// estimated.
    pub fn new(
        kind: CandidateKind,
        role: Role,
        content: String,
        priority: i32,
        collector: Collector,
    ) -> Candidate {
        Candidate {
            kind,
            role,
            participant: None,
            parent_id: None,
            content,
            priority,
            estimate: Estimate::default(),
            provenance: Provenance { collector },
        }
    }
}
