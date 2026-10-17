use serde_json::{Map, Value, json};

use super::{Conversation, Entry, Said};
use crate::chat::{Role, SWIPE_LIMIT, Timestamp};

const HEADER_KEYS: [&str; 3] = ["chat_metadata", "user_name", "character_name"];
const NARRATOR: &str = "narrator";
const COMMENT: &str = "comment";

fn put(object: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        object.insert(key.to_owned(), value.into());
    }
}

fn stamp(timestamp: Option<Timestamp>) -> Option<String> {
    timestamp.map(|timestamp| timestamp.to_string())
}

fn extra(said: &Said, enabled: bool) -> Value {
    let mut extra = Map::new();
    let kind = if enabled { NARRATOR } else { COMMENT };
    put(&mut extra, "type", (said.role == Role::System).then_some(kind));
    put(&mut extra, "api", said.provider.clone());
    put(&mut extra, "model", said.model.clone());
    put(&mut extra, "reasoning", said.reasoning.clone());
    put(&mut extra, "token_count", said.tokens);
    put(&mut extra, "reasoning_duration", said.reasoning_ms);
    put(&mut extra, "time_to_first_token", said.first_token_ms);
    Value::Object(extra)
}

fn swipe_info(said: &Said, enabled: bool) -> Value {
    let mut info = Map::new();
    put(&mut info, "send_date", stamp(said.created));
    put(&mut info, "gen_started", stamp(said.started));
    put(&mut info, "gen_finished", stamp(said.finished));
    put(&mut info, "extra", Some(extra(said, enabled)));
    Value::Object(info)
}

fn line(entry: &Entry) -> String {
    let said = entry.shown();
    let mut message = Map::new();
    put(&mut message, "name", Some(said.name()));
    put(&mut message, "is_user", Some(said.role == Role::User));
    put(&mut message, "is_system", Some(!entry.enabled));
    put(&mut message, "send_date", stamp(said.created));
    put(&mut message, "mes", Some(said.content.as_str()));
    put(&mut message, "extra", Some(extra(said, entry.enabled)));
    if entry.said.len() > 1 {
        let swipes: Vec<&str> = entry.said.iter().map(|said| said.content.as_str()).collect();
        let infos: Vec<Value> = entry.said.iter().map(|said| swipe_info(said, entry.enabled)).collect();
        put(&mut message, "swipe_id", Some(entry.shown));
        put(&mut message, "swipes", Some(swipes));
        put(&mut message, "swipe_info", Some(infos));
    }
    put(&mut message, "gen_started", stamp(said.started));
    put(&mut message, "gen_finished", stamp(said.finished));
    Value::Object(message).to_string()
}

pub(super) fn write(entries: &[Entry]) -> String {
    let header = json!({"chat_metadata": {}, "user_name": "unused", "character_name": "unused"});
    let lines = std::iter::once(header.to_string()).chain(entries.iter().map(line));
    lines.collect::<Vec<_>>().join("\n")
}

pub(super) fn is_header(value: &Value) -> bool {
    let object = value.as_object();
    object.is_some_and(|object| HEADER_KEYS.iter().any(|key| object.contains_key(*key)) && !object.contains_key("mes"))
}

fn text(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn read_stamp(fields: &Map<String, Value>, key: &str) -> Option<Timestamp> {
    fields.get(key).and_then(Value::as_str).and_then(Timestamp::from_iso)
}

fn said(role: Role, name: Option<String>, content: String, fields: &Map<String, Value>, now: Timestamp) -> Said {
    let empty = Map::new();
    let extra = fields.get("extra").and_then(Value::as_object).unwrap_or(&empty);
    let created = read_stamp(fields, "gen_started").or_else(|| read_stamp(fields, "send_date")).unwrap_or(now);
    let first_token =
        extra.get("time_to_first_token").and_then(Value::as_f64).filter(|milliseconds| *milliseconds >= 0.0);
    Said {
        reasoning: text(extra, "reasoning"),
        created: Some(created),
        replied: first_token.and_then(|milliseconds| created.later_by(milliseconds / 1000.0)),
        provider: text(extra, "api"),
        model: text(extra, "model"),
        ..Said::new(role, name, content)
    }
}

fn entry(value: &Value, now: Timestamp) -> Option<Entry> {
    let object = value.as_object()?;
    let flag = |key: &str| object.get(key).and_then(Value::as_bool).unwrap_or(false);
    let kind = object.get("extra").and_then(|extra| extra.get("type")).and_then(Value::as_str);
    let role = match kind {
        _ if flag("is_user") => Role::User,
        Some(NARRATOR | COMMENT) => Role::System,
        _ => Role::Assistant,
    };
    let enabled = !flag("is_system") && kind != Some(COMMENT);
    let name = text(object, "name");
    let content = match object.get("mes") {
        None | Some(Value::Null) => String::new(),
        Some(mes) => mes.as_str()?.to_owned(),
    };
    let top = said(role, name.clone(), content, object, now);
    let Some(swipes) = object.get("swipes").and_then(Value::as_array).filter(|swipes| !swipes.is_empty()) else {
        return Some(Entry { enabled, shown: 0, said: vec![top] });
    };
    if swipes.len() > SWIPE_LIMIT {
        return None;
    }
    let shown = object.get("swipe_id").and_then(Value::as_u64).and_then(|at| usize::try_from(at).ok());
    let shown = shown.filter(|&at| at < swipes.len()).unwrap_or(0);
    let infos = object.get("swipe_info").and_then(Value::as_array);
    let empty = Map::new();
    let mut top = Some(top);
    let said = (swipes.iter().enumerate())
        .map(|(at, swipe)| {
            let content = swipe.as_str()?.to_owned();
            if at == shown {
                return top.take();
            }
            let info = infos.and_then(|infos| infos.get(at)).and_then(Value::as_object).unwrap_or(&empty);
            Some(said(role, name.clone(), content, info, now))
        })
        .collect::<Option<Vec<Said>>>()?;
    Some(Entry { enabled, shown, said })
}

pub(super) fn read(messages: &[Value], now: Timestamp) -> Option<Conversation> {
    messages.iter().map(|message| entry(message, now)).collect::<Option<_>>().map(Conversation)
}
