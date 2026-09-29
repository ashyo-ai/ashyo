//! A bundle is `<chats dir>/<id>/`: `meta.json`, `state.json`, `messages.jsonl`, and `context/`.

/// `$body` over either message kind, bound as `$m`, for the fields both share.
macro_rules! authored {
    ($message:expr, $m:ident => $body:expr) => {
        match $message {
            $crate::chat::Message::Human($m) => $body,
            $crate::chat::Message::Model($m) => $body,
        }
    };
}
pub(crate) use authored;

mod container;
mod domain;
mod error;
mod load;
mod read;
mod settings;
mod timestamp;
mod turn;
mod write;

use std::env;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Map, Value};

pub use domain::Chat;
pub(crate) use domain::collapse_extra_whitespace;
pub use error::{Error, Result};
pub(crate) use load::{rewrite_state, write_state};
pub(crate) use read::parse_settings;
pub use read::{parse_messages, parse_meta, parse_state};
pub use settings::{Setting, SettingsPatch};
pub use timestamp::Timestamp;
pub use write::{messages_to_string, meta_to_string, state_to_string};

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: Meta,
    pub state: State,
    /// One element per line of `messages.jsonl`, every turn on every branch.
    pub turns: Vec<Turn>,
}

/// What a chat listing reads without loading the transcript.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Meta {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub time_saved: Option<Timestamp>,
    /// Whole seconds spent generating the active messages, rounded.
    pub duration: u64,
    pub turn_count: u64,
    pub last_message_excerpt: String,
    pub persona: String,
    /// Distinct user-message participant names, in first-appearance order.
    pub personas: Vec<String>,
    pub character: String,
    /// Distinct assistant-message participant names, in first-appearance order.
    pub characters: Vec<String>,
}

/// Keyed by config field name; the chat's settings, not the bundle I/O, decode and validate them.
pub type Overrides = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub connection: Selection,
    pub samplers: Samplers,
    pub prompt: Prompt,
    pub participants: Participants,
    /// The end of the path the transcript shows; none while the path is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaf: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Selection {
    pub preset: Option<String>,
    pub overrides: Overrides,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Samplers {
    pub chat_completions: SamplerSelection,
    pub text_completions: SamplerSelection,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerSelection {
    pub preset: Option<String>,
    pub overrides: Overrides,
    pub hidden_groups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prompt {
    pub system_prompt: Selection,
    pub context_template: TemplateSelection,
    pub instruct_template: TemplateSelection,
}

/// Without overrides.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TemplateSelection {
    pub preset: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Participants {
    pub persona: ParticipantSelection,
    pub character: ParticipantSelection,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParticipantSelection {
    pub preset: String,
    pub overrides: Overrides,
}

/// A node of the chat's turn tree holding alternate messages (swipes), one of them active.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Turn {
    pub id: String,
    /// None for a turn hanging from the chat itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Trimmed, non-empty, at most 80 characters, one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub enabled: bool,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    /// `None` only when there are no alternates.
    pub active_message: Option<usize>,
    pub alternates: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// Written flat: the authored fields, then `generated` (true exactly for a model), then its own.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Human(HumanMessage),
    Model(ModelMessage),
}

/// Its role is `user` unless given otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct HumanMessage {
    pub id: String,
    pub role: Role,
    /// Stamped when the message was created.
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: String,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
}

/// Its role is `assistant` unless given otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelMessage {
    pub id: String,
    pub role: Role,
    /// Stamped when the message was created.
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: String,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning: String,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub reasoning_hash: Option<String>,
    /// Seconds.
    pub content_duration: f64,
    /// Seconds.
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
    pub finish_reason: Option<String>,
}

pub fn default_chats_dir() -> Result<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("share")))
        .ok_or(Error::NoDataDir)?;
    Ok(base.join("ashyo").join("chats"))
}
