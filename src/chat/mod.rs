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
mod records;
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
use uuid::Uuid;

pub use content::Text;
pub(crate) use database::{Reader, file_name, hex};
pub use database::{Records, Store, hash};
pub use domain::{Branched, Chat, LABEL_LIMIT, collapse_extra_whitespace};
pub use error::{Error, Result};
pub(crate) use load::Finished;
pub use load::Unloaded;
#[cfg(test)]
pub(crate) use load::{LOADS, READ_TURNS, READS};
pub use place::Joins;
pub(crate) use read::parse_settings;
pub use read::parse_state;
pub(crate) use records::{ItemRow, RECORD_VERSION, RecordRows};
pub use settings::{Setting, SettingsPatch};
pub use timestamp::Timestamp;
pub(crate) use turn::{participant, token_count};
pub(crate) use unsaved::Commit;
pub use unsaved::Unsaved;
pub(crate) use walk::shared_positions;
pub use write::state_to_string;

pub const SWIPE_LIMIT: usize = u16::MAX as usize;

pub type Hash = [u8; 16];

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: Meta,
    pub state: State,
    pub turns: Vec<Arc<Turn>>,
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
    pub lore: LoreSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaf: Option<Uuid>,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LoreSettings {
    pub books: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub label: Option<String>,
    pub enabled: bool,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub active_message: Option<u16>,
    pub alternates: Vec<Message>,
    pub shares: Option<Stretch>,
    pub copy_of: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stretch {
    pub first: Uuid,
    pub last: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Spot {
    pub turn: Uuid,
    pub via: Option<Uuid>,
}

impl Spot {
    pub fn owned(turn: Uuid) -> Spot {
        Spot { turn, via: None }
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
    Model(Box<ModelMessage>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HumanMessage {
    pub id: Uuid,
    pub role: Role,
    pub participant: Arc<str>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u32>,
    pub content_hash: Option<Hash>,
    pub moved: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelMessage {
    pub id: Uuid,
    pub role: Role,
    pub participant: Arc<str>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u32>,
    pub content_hash: Option<Hash>,
    pub provider: Option<Arc<str>>,
    pub model: Option<Arc<str>>,
    pub reasoning: Arc<Text>,
    pub completion_tokens: u32,
    pub reasoning_tokens: u32,
    pub reasoning_hash: Option<Hash>,
    pub timing: Timing,
    pub finish_reason: Option<String>,
    pub moved: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timing {
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub content: Option<u32>,
    pub completion: Option<u32>,
    pub reasoning: Option<u32>,
}

pub fn default_chats_dir() -> Result<PathBuf> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let base = absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("share")))
        .ok_or(Error::NoDataDir)?;
    Ok(base.join("ashyo").join("chats"))
}
