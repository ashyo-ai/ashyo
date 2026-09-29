//! Each file in its wire form, atomically.

use std::fs;
use std::path::Path;

use serde::{Serialize, Serializer};

use super::{
    Bundle, Error, HumanMessage, Message, Meta, ModelMessage, Result, Role, State, Timestamp, Turn,
};

#[derive(Serialize)]
struct Tagged<'a, T> {
    kind: &'static str,
    #[serde(flatten)]
    body: &'a T,
}

#[derive(Serialize)]
struct AuthoredWire<'a> {
    id: &'a str,
    role: Role,
    participant: &'a str,
    time_created: Timestamp,
    time_modified: Option<Timestamp>,
    content: &'a str,
    content_tokens: Option<u64>,
    content_hash: &'a Option<String>,
    generated: bool,
}

impl HumanMessage {
    fn wire(&self) -> AuthoredWire<'_> {
        AuthoredWire {
            id: &self.id,
            role: self.role,
            participant: &self.participant,
            time_created: self.time_created,
            time_modified: self.time_modified,
            content: &self.content,
            content_tokens: self.content_tokens,
            content_hash: &self.content_hash,
            generated: false,
        }
    }
}

#[derive(Serialize)]
struct ModelWire<'a> {
    #[serde(flatten)]
    authored: AuthoredWire<'a>,
    provider: &'a Option<String>,
    model: &'a Option<String>,
    reasoning: &'a str,
    completion_tokens: u64,
    reasoning_tokens: u64,
    reasoning_hash: &'a Option<String>,
    content_duration: f64,
    reasoning_duration: f64,
    reply_received_time: Option<Timestamp>,
    finish_reason: &'a Option<String>,
}

impl ModelMessage {
    fn wire(&self) -> ModelWire<'_> {
        ModelWire {
            authored: AuthoredWire {
                id: &self.id,
                role: self.role,
                participant: &self.participant,
                time_created: self.time_created,
                time_modified: self.time_modified,
                content: &self.content,
                content_tokens: self.content_tokens,
                content_hash: &self.content_hash,
                generated: true,
            },
            provider: &self.provider,
            model: &self.model,
            reasoning: &self.reasoning,
            completion_tokens: self.completion_tokens,
            reasoning_tokens: self.reasoning_tokens,
            reasoning_hash: &self.reasoning_hash,
            content_duration: self.content_duration,
            reasoning_duration: self.reasoning_duration,
            reply_received_time: self.reply_received_time,
            finish_reason: &self.finish_reason,
        }
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Message::Human(message) => message.wire().serialize(serializer),
            Message::Model(message) => message.wire().serialize(serializer),
        }
    }
}

/// Compact, on one line, without a trailing newline.
pub fn meta_to_string(meta: &Meta) -> String {
    serde_json::to_string(&Tagged {
        kind: "meta",
        body: meta,
    })
    .expect("meta serializes")
}

/// Two-space indentation, without a trailing newline.
pub fn state_to_string(state: &State) -> String {
    serde_json::to_string_pretty(&Tagged {
        kind: "state",
        body: state,
    })
    .expect("state serializes")
}

pub fn messages_to_string(turns: &[Turn]) -> String {
    turns
        .iter()
        .map(|turn| {
            serde_json::to_string(&Tagged {
                kind: "turn",
                body: turn,
            })
            .expect("a turn serializes")
                + "\n"
        })
        .collect()
}

/// Written to a `tmp` file beside `path`, then renamed into place.
pub(crate) fn write_file(path: &Path, text: &str) -> Result<()> {
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })
}

impl Bundle {
    /// `meta.json` is written last, so a directory that first gains it already holds the other two.
    pub fn write(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir).map_err(|source| Error::Io {
            path: dir.to_owned(),
            source,
        })?;
        write_file(
            &dir.join("messages.jsonl"),
            &messages_to_string(&self.turns),
        )?;
        write_file(&dir.join("state.json"), &state_to_string(&self.state))?;
        write_file(&dir.join("meta.json"), &meta_to_string(&self.meta))
    }
}
