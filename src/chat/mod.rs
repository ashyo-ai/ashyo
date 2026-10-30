mod content;
mod database;
mod domain;
mod error;
mod load;
mod place;
mod read;
mod records;
mod settings;
mod source;
#[cfg(test)]
pub(crate) mod tests;
mod timestamp;
mod turn;
mod unsaved;
mod walk;
mod write;

use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use strum::{FromRepr, IntoStaticStr, VariantArray};
use uuid::Uuid;

use crate::config::{Kind, LoreSettings};

pub use content::Text;
pub(crate) use database::{Reader, default_name, hex};
pub use database::{Records, Store, hash};
pub(crate) use domain::chat_name;
pub use domain::{Branched, Chat, LABEL_LIMIT, collapse_extra_whitespace};
pub use error::{Error, Result};
pub(crate) use load::Finished;
pub use load::Unloaded;
pub(crate) use read::parse_settings;
pub use read::parse_state;
pub(crate) use records::{ItemRow, RECORD_VERSION, RecordRows};
pub use settings::{Patch, SLOTS, Setting, SettingsPatch, Slot};
pub use source::Source;
pub use timestamp::Timestamp;
pub(crate) use turn::{participant, token_count};
pub(crate) use unsaved::Commit;
pub use unsaved::Unsaved;
pub(crate) use walk::shared_positions;
pub use write::state_to_string;

pub const SWIPE_LIMIT: usize = u16::MAX as usize;

pub const INPUT_LIMIT: usize = 1000;

pub type Hash = [u8; 16];

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: Meta,
    pub state: State,
    pub turns: Vec<Arc<Turn>>,
    pub draft: String,
    pub inputs: Vec<Input>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub text: String,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub duration: u64,
    pub turn_count: u64,
    pub last_message_excerpt: String,
    pub persona: String,
    pub character: String,
}

pub type Overrides = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    #[serde(flatten, serialize_with = "write::selections")]
    pub selections: BTreeMap<Kind, Selection>,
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
    #[expect(clippy::trivially_copy_pass_by_ref)]
    fn is_all(&self) -> bool {
        *self == TreeViewKind::All
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Selection {
    pub preset: Option<String>,
    pub overrides: Overrides,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub label: Option<String>,
    pub hidden: bool,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray, FromRepr)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Role {
    System = 2,
    User = 0,
    Assistant = 1,
}

crate::labels!(Role);

pub const SYSTEM_NAME: &str = "System";

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: Uuid,
    pub role: Role,
    pub participant: Arc<str>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u32>,
    pub content_hash: Option<Hash>,
    pub moved: bool,
    pub greeting: bool,
    pub reply: Option<Box<ModelReply>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelReply {
    pub provider: Option<Arc<str>>,
    pub model: Option<Arc<str>>,
    pub reasoning: Arc<Text>,
    pub completion_tokens: u32,
    pub reasoning_tokens: u32,
    pub reasoning_hash: Option<Hash>,
    pub timing: Timing,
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
