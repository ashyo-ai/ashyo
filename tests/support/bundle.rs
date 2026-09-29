#![allow(dead_code)]

use ashyo::chat::{
    Bundle, HumanMessage, Message, ModelMessage, ParticipantSelection, Participants, Prompt, Role, SamplerSelection,
    Samplers, Selection, State, TemplateSelection, Timestamp, Turn,
};
use ashyo::runtime::Paths;
use serde_json::Map;

/// `text` in RFC 3339.
pub fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

/// Saying hi, at ten on the second of August.
pub fn human(id: &str, role: Role, participant: &str) -> HumanMessage {
    HumanMessage {
        id: id.to_owned(),
        role,
        participant: participant.to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: format!("{id} says hi"),
        content_tokens: None,
        content_hash: None,
    }
}

pub fn message(id: &str, role: Role, participant: &str) -> Message {
    Message::Human(human(id, role, participant))
}

pub fn user(id: &str) -> Message {
    message(id, Role::User, "User")
}

/// Saying hi after a thought, by the shipped assistant over KoboldCPP.
pub fn model(id: &str, content_duration: f64, reasoning_duration: f64) -> ModelMessage {
    ModelMessage {
        id: id.to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: format!("{id} says hi"),
        content_tokens: None,
        content_hash: None,
        provider: Some("koboldcpp".to_owned()),
        model: None,
        reasoning: "hmm".to_owned(),
        completion_tokens: 0,
        reasoning_tokens: 0,
        reasoning_hash: None,
        content_duration,
        reasoning_duration,
        reply_received_time: None,
        finish_reason: None,
    }
}

pub fn generated(id: &str, content_duration: f64, reasoning_duration: f64) -> Message {
    Message::Model(model(id, content_duration, reasoning_duration))
}

/// Enabled, from no parent, `active` when there are alternates.
pub fn turn(id: &str, alternates: Vec<Message>, active: usize) -> Turn {
    Turn {
        id: id.to_owned(),
        parent: None,
        label: None,
        enabled: true,
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        active_message: (!alternates.is_empty()).then_some(active),
        alternates,
    }
}

/// A user message per id, the first active.
pub fn user_turn(id: &str, messages: &[&str]) -> Turn {
    turn(id, messages.iter().map(|id| user(id)).collect(), 0)
}

pub fn selection() -> Selection {
    Selection { preset: None, overrides: Map::new() }
}

pub fn sampler_selection() -> SamplerSelection {
    SamplerSelection { preset: None, overrides: Map::new(), hidden_groups: Vec::new() }
}

pub fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection { preset: name.to_owned(), overrides: Map::new() }
}

/// Selects nothing else, and has no leaf.
pub fn participants_state(persona: &str, character: &str) -> State {
    State {
        connection: selection(),
        samplers: Samplers { chat_completions: sampler_selection(), text_completions: sampler_selection() },
        prompt: Prompt {
            system_prompt: selection(),
            context_template: TemplateSelection { preset: None },
            instruct_template: TemplateSelection { preset: None },
        },
        participants: Participants { persona: participant(persona), character: participant(character) },
        leaf: None,
    }
}

pub fn write(paths: &Paths, bundle: &Bundle) {
    bundle.write(&paths.chats_dir.join(&bundle.meta.id)).unwrap();
}
