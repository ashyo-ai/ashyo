//! Chats: the [`Chat`] domain object with its turns and messages and its settings read and changed
//! through its selections and overrides, and the bundle, a directory holding one chat in three
//! files, with their typed model and reading and writing them.
//!
//! A bundle lives at `<chats dir>/<chat id>/` and holds `meta.json` (the catalog summary,
//! compact on one line), `state.json` (the chat's config selections, pretty-printed), and
//! `messages.jsonl` (one compact line per turn). A directory without `meta.json` is not a chat.
//! Every field is always written, nulls included, but for a turn's `parent` and `label` and the
//! state's `leaf`, written only when set. References to config items are by name. The
//! bundle's `context/` directory is the context store, which [`crate::context::Store`] reads and
//! writes.

/// `$body` over whichever message `$message` is, bound as `$m`: the fields a human and a model
/// message share, read or written alike.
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
pub(crate) use load::rewrite_state;
pub(crate) use read::parse_settings;
pub use read::{parse_messages, parse_meta, parse_state};
pub use settings::{Setting, SettingsPatch};
pub use timestamp::Timestamp;
pub(crate) use write::write_file;
pub use write::{messages_to_string, meta_to_string, state_to_string};

/// A whole chat bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: Meta,
    pub state: State,
    /// Every turn on every branch, one element per line of `messages.jsonl`.
    pub turns: Vec<Turn>,
}

/// `meta.json`: the summary a chat listing reads without loading the transcript.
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
    /// The selected persona's name.
    pub persona: String,
    /// The distinct participant names of the transcript's user messages, in first-appearance
    /// order.
    pub personas: Vec<String>,
    /// The selected character's name.
    pub character: String,
    /// The distinct participant names of the transcript's assistant messages, in
    /// first-appearance order.
    pub characters: Vec<String>,
}

/// Values overriding a selected item's fields for one chat, keyed by config field name. Reading
/// and writing a bundle does not interpret them; the chat's settings decode and validate each
/// value set.
pub type Overrides = Map<String, Value>;

/// `state.json`: the chat's config selections and their overrides, and the turn the
/// conversation is on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub connection: Selection,
    pub samplers: Samplers,
    pub prompt: Prompt,
    pub participants: Participants,
    /// The id of the turn the conversation is on, the end of the path the transcript shows; none
    /// while the path is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaf: Option<String>,
}

/// An optional selected item, by name, with overrides.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Selection {
    pub preset: Option<String>,
    pub overrides: Overrides,
}

/// The sampler selection of each protocol.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Samplers {
    pub chat_completions: SamplerSelection,
    pub text_completions: SamplerSelection,
}

/// A protocol's optional sampler preset, by name, with overrides and the names of the sampler
/// groups hidden for this chat.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerSelection {
    pub preset: Option<String>,
    pub overrides: Overrides,
    /// Non-empty group names.
    pub hidden_groups: Vec<String>,
}

/// The prompt selections.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prompt {
    pub system_prompt: Selection,
    pub context_template: TemplateSelection,
    pub instruct_template: TemplateSelection,
}

/// An optional selected template, by name, without overrides.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TemplateSelection {
    pub preset: Option<String>,
}

/// The selected persona and character.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Participants {
    pub persona: ParticipantSelection,
    pub character: ParticipantSelection,
}

/// A selected persona or character, by name, with overrides.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParticipantSelection {
    pub preset: String,
    pub overrides: Overrides,
}

/// A line of `messages.jsonl`: a node of the chat's turn tree holding one or more alternate
/// messages (swipes), one of them active.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Turn {
    pub id: String,
    /// The id of the turn it hangs from; none for a turn hanging from the chat itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// A name the user gave the turn: trimmed, non-empty, at most 80 characters, one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub enabled: bool,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    /// The index into `alternates` of the active message; `None` only when there are none.
    pub active_message: Option<usize>,
    pub alternates: Vec<Message>,
}

/// Who authored a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One alternate of a turn: a message a person wrote or one a model generated. Written as one
/// flat object: the authored fields, then `generated`, true exactly for a model message, then a
/// model message's own fields.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Human(HumanMessage),
    Model(ModelMessage),
}

/// A message a person wrote, its role `user` unless given otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct HumanMessage {
    pub id: String,
    pub role: Role,
    /// The persona or character name stamped when the message was created.
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: String,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
}

/// A message a model generated, its role `assistant` unless given otherwise: the authored
/// fields of a [`HumanMessage`] and the generation's own.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelMessage {
    pub id: String,
    pub role: Role,
    /// The persona or character name stamped when the message was created.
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

/// `$XDG_DATA_HOME/ashyo/chats`, else `$HOME/.local/share/ashyo/chats`.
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
