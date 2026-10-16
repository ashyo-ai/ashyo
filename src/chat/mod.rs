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
mod content;
mod database;
mod domain;
mod error;
mod load;
mod place;
mod read;
mod settings;
mod timestamp;
mod turn;
mod unsaved;
mod walk;
mod write;

use std::env;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value};

pub use content::Text;
pub use database::{Database, sweep};
pub(crate) use database::{
    Done, Reader, Texts, commit, file_name, hash, hash_bytes, hex, listing, remove_files, rewrite_state, vacuum,
};
pub use domain::{Branched, Chat, LABEL_LIMIT, collapse_extra_whitespace};
pub use error::{Error, Result};
pub(crate) use load::Finished;
pub use load::Unloaded;
#[cfg(test)]
pub(crate) use load::{LOADS, READ_TURNS, READS};
pub use place::Joins;
pub(crate) use read::parse_settings;
pub use read::parse_state;
pub use settings::{Setting, SettingsPatch};
pub use timestamp::Timestamp;
pub(crate) use turn::participant;
pub(crate) use unsaved::Commit;
pub use unsaved::Unsaved;
pub(crate) use walk::shared_positions;
pub use write::state_to_string;

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: Meta,
    pub state: State,
    pub turns: Vec<Turn>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub time_saved: Option<Timestamp>,
    pub duration: u64,
    pub turn_count: u64,
    pub last_message_excerpt: String,
    pub persona: String,
    pub personas: Vec<String>,
    pub character: String,
    pub characters: Vec<String>,
}

pub type Overrides = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub connection: Selection,
    pub samplers: Samplers,
    pub prompt: Prompt,
    pub participants: Participants,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaf: Option<String>,
    #[serde(skip_serializing_if = "TreeViewKind::is_all")]
    pub tree_view: TreeViewKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeViewKind {
    #[default]
    All,
    ActiveBranch,
}

impl TreeViewKind {
    fn is_all(&self) -> bool {
        *self == TreeViewKind::All
    }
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
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prompt {
    pub system_prompt: Selection,
    pub context_template: TemplateSelection,
    pub instruct_template: TemplateSelection,
}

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

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: String,
    pub parent: Option<String>,
    pub label: Option<String>,
    pub enabled: bool,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub active_message: Option<usize>,
    pub alternates: Vec<Message>,
    pub shares: Option<Stretch>,
    pub copy_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stretch {
    pub first: String,
    pub last: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Spot {
    pub turn: String,
    pub via: Option<String>,
}

impl Spot {
    pub fn owned(turn: &str) -> Spot {
        Spot { turn: turn.to_owned(), via: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
}

pub const SYSTEM_NAME: &str = "System";

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Human(HumanMessage),
    Model(ModelMessage),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HumanMessage {
    pub id: String,
    pub role: Role,
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
    pub moved: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelMessage {
    pub id: String,
    pub role: Role,
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning: String,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub reasoning_hash: Option<String>,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
    pub finish_reason: Option<String>,
    pub moved: bool,
}

pub fn default_chats_dir() -> Result<PathBuf> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let base = absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("share")))
        .ok_or(Error::NoDataDir)?;
    Ok(base.join("ashyo").join("chats"))
}
