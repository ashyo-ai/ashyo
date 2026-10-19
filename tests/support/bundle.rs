#![allow(dead_code)]

use std::fs;
use std::sync::Arc;

use ashyo::chat::{
    Bundle, HumanMessage, Message, Meta, ModelMessage, ParticipantSelection, Participants, Prompt, Role,
    SamplerSelection, Samplers, Selection, State, Store, TemplateSelection, Timestamp, Timing, TreeViewKind, Turn,
};
use ashyo::config::LoreSettings;
use ashyo::runtime::Paths;
use serde_json::Map;
use uuid::Uuid;

pub fn uuid(name: &str) -> Uuid {
    let hex: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
    assert!(hex.len() <= 20, "{name} is too long for an id");
    let hex = format!("{hex:0<20}");
    Uuid::parse_str(&format!("{}-0000-4000-8000-{}", &hex[..8], &hex[8..])).unwrap()
}

pub fn name(id: Uuid) -> String {
    let bytes = id.as_bytes();
    let named = bytes[..4].iter().chain(&bytes[10..]).copied().take_while(|&byte| byte != 0).collect();
    String::from_utf8(named).unwrap_or_else(|_| id.to_string())
}

pub fn uuids(names: &[&str]) -> Vec<Uuid> {
    names.iter().map(|name| uuid(name)).collect()
}

pub fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort();
    items
}

pub fn shared(turns: Vec<Turn>) -> Vec<Arc<Turn>> {
    turns.into_iter().map(Arc::new).collect()
}

pub fn ts(text: &str) -> Timestamp {
    Timestamp::from_jiff(text.parse::<jiff::Timestamp>().unwrap()).unwrap()
}

pub fn human(id: &str, role: Role, participant: &str) -> HumanMessage {
    HumanMessage {
        id: uuid(id),
        role,
        participant: participant.into(),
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
        id: uuid(id),
        role: Role::Assistant,
        participant: "Assistant".into(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: Arc::new(format!("{id} says hi").into()),
        content_tokens: None,
        content_hash: None,
        provider: Some("koboldcpp".into()),
        model: None,
        reasoning: Arc::new("hmm".into()),
        completion_tokens: 0,
        reasoning_tokens: 0,
        reasoning_hash: None,
        timing: Timing { content_duration, reasoning_duration, reply_received_time: None },
        finish_reason: None,
        moved: false,
    }
}

pub fn generated(id: &str, content_duration: f64, reasoning_duration: f64) -> Message {
    Message::Model(Box::new(model(id, content_duration, reasoning_duration)))
}

pub fn turn(id: &str, alternates: Vec<Message>, active: u16) -> Turn {
    Turn {
        id: uuid(id),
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
    let user = |name: &&str| Message::Human(human(name, Role::User, "User"));
    turn(name, messages.iter().map(user).collect(), 0)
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
        lore: LoreSettings::default(),
        leaf: None,
        tree_view: TreeViewKind::All,
    }
}

pub fn bundle(id: &str, persona: &str, character: &str, mut turns: Vec<Turn>) -> Bundle {
    for index in 1..turns.len() {
        turns[index].parent = Some(turns[index - 1].id);
    }
    let leaf = turns.last().map(|turn| turn.id);
    Bundle {
        meta: Meta {
            id: id.to_owned(),
            name: None,
            time_created: ts("2026-08-02T10:00:00.000000Z"),
            time_modified: None,
            time_saved: None,
            duration: 0,
            turn_count: turns.len() as u64,
            last_message_excerpt: String::new(),
            persona: persona.to_owned(),
            personas: Vec::new(),
            character: character.to_owned(),
            characters: Vec::new(),
        },
        state: State { leaf, ..participants_state(persona, character) },
        turns: shared(turns),
        draft: String::new(),
    }
}

pub fn write(paths: &Paths, bundle: &Bundle) {
    fs::create_dir_all(&paths.chats_dir).unwrap();
    Store::new(paths.chats_dir.join(format!("{}.db", bundle.meta.id))).save(bundle).unwrap();
}
