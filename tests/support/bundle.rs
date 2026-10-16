#![allow(dead_code)]

use std::fs;
use std::sync::Arc;

use ashyo::chat::{
    Bundle, HumanMessage, Message, ModelMessage, ParticipantSelection, Participants, Prompt, Role, SamplerSelection,
    Samplers, Selection, State, TemplateSelection, Timestamp, TreeViewKind, Turn,
};
use ashyo::runtime::Paths;
use serde_json::Map;

pub fn uuid(name: &str) -> String {
    let hex: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
    assert!(hex.len() <= 20, "{name} is too long for an id");
    let hex = format!("{hex:0<20}");
    format!("{}-0000-4000-8000-{}", &hex[..8], &hex[8..])
}

pub fn uuids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| uuid(name)).collect()
}

pub fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

pub fn human(id: &str, role: Role, participant: &str) -> HumanMessage {
    HumanMessage {
        id: id.to_owned(),
        role,
        participant: participant.to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: Arc::new(format!("{id} says hi").into()),
        content_tokens: None,
        content_hash: None,
        moved: false,
    }
}

pub fn message(id: &str, role: Role, participant: &str) -> Message {
    Message::Human(human(id, role, participant))
}

pub fn user(id: &str) -> Message {
    message(id, Role::User, "User")
}

pub fn model(id: &str, content_duration: f64, reasoning_duration: f64) -> ModelMessage {
    ModelMessage {
        id: id.to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: Arc::new(format!("{id} says hi").into()),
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
        moved: false,
    }
}

pub fn generated(id: &str, content_duration: f64, reasoning_duration: f64) -> Message {
    Message::Model(model(id, content_duration, reasoning_duration))
}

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
        shares: None,
        copy_of: None,
    }
}

pub fn user_turn(name: &str, messages: &[&str]) -> Turn {
    let user = |name: &&str| Message::Human(HumanMessage { id: uuid(name), ..human(name, Role::User, "User") });
    turn(&uuid(name), messages.iter().map(user).collect(), 0)
}

pub fn selection() -> Selection {
    Selection { preset: None, overrides: Map::new() }
}

pub fn sampler_selection() -> SamplerSelection {
    SamplerSelection { preset: None, overrides: Map::new() }
}

pub fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection { preset: name.to_owned(), overrides: Map::new() }
}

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
        tree_view: TreeViewKind::All,
    }
}

pub fn write(paths: &Paths, bundle: &Bundle) {
    fs::create_dir_all(&paths.chats_dir).unwrap();
    bundle.save(&paths.chats_dir.join(format!("{}.db", bundle.meta.id))).unwrap();
}
