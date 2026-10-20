#![allow(dead_code)]

use std::fs;
use std::sync::Arc;

use ashyo::chat::{Bundle, Message, Meta, ModelReply, Role, State, Store, Timestamp, Timing, Turn};
use ashyo::config::Kind;
use ashyo::runtime::Paths;
use uuid::Uuid;

pub fn uuid(name: &str) -> Uuid {
    assert!(name.len() <= 10, "{name} is too long for an id");
    let mut bytes = [0, 0, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 0];
    for (slot, byte) in (0..4).chain(10..16).zip(name.bytes()) {
        bytes[slot] = byte;
    }
    Uuid::from_bytes(bytes)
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

pub fn message(id: &str, role: Role, participant: &str) -> Message {
    Message {
        id: uuid(id),
        role,
        participant: participant.into(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: Arc::new(format!("{id} says hi").into()),
        content_tokens: None,
        content_hash: None,
        moved: false,
        reply: None,
    }
}

pub fn user(id: &str) -> Message {
    message(id, Role::User, "User")
}

pub fn generated(id: &str, content_duration: f64, reasoning_duration: f64) -> Message {
    let model = ModelReply {
        provider: Some("koboldcpp".into()),
        reasoning: Arc::new("hmm".into()),
        timing: Timing { content_duration, reasoning_duration, reply_received_time: None },
        ..ModelReply::default()
    };
    Message { reply: Some(Box::new(model)), ..message(id, Role::Assistant, "Assistant") }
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
    turn(name, messages.iter().map(|name| user(name)).collect(), 0)
}

pub fn participants_state(persona: &str, character: &str) -> State {
    let mut state = State::default();
    for kind in [Kind::SystemPrompt, Kind::ContextTemplate, Kind::InstructTemplate] {
        state.select(kind, None);
    }
    state.select(Kind::Persona, Some(persona.to_owned()));
    state.select(Kind::Character, Some(character.to_owned()));
    state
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
