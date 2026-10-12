use serde_json::{Value, json};

use super::{Conversation, Entry, Said};
use crate::chat::Role;

fn from(role: Role) -> &'static str {
    match role {
        Role::User => "human",
        Role::Assistant => "gpt",
        Role::System => "system",
    }
}

fn role(from: &str) -> Option<Role> {
    match from {
        "human" | "user" => Some(Role::User),
        "gpt" | "assistant" | "model" => Some(Role::Assistant),
        "system" => Some(Role::System),
        _ => None,
    }
}

pub(super) fn write(entries: &[Entry]) -> String {
    let conversations: Vec<Value> = (entries.iter().map(Entry::shown))
        .map(|said| json!({"from": from(said.role), "value": said.content}))
        .collect();
    serde_json::to_string_pretty(&json!({"conversations": conversations})).expect("a JSON value serializes")
}

pub(super) fn read(value: &Value) -> Option<Vec<Conversation>> {
    match value {
        Value::Object(_) => Some(vec![conversation(value)?]),
        Value::Array(conversations) if !conversations.is_empty() => conversations.iter().map(conversation).collect(),
        _ => None,
    }
}

pub(super) fn conversation(value: &Value) -> Option<Conversation> {
    let mut entries = Vec::new();
    for entry in value.get("conversations")?.as_array()? {
        let Some(role) = role(entry.get("from")?.as_str()?) else {
            continue;
        };
        let content = entry.get("value")?.as_str()?.to_owned();
        entries.push(Entry::one(Said::new(role, None, content)));
    }
    Some(Conversation(entries))
}
