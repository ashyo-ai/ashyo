use std::io;
use std::path::PathBuf;

use super::LABEL_LIMIT;
use crate::config::{self, Kind, Refusal};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("chat file {}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
    #[error("{} is not a chat: no meta.json", .dir.display())]
    NotAChat { dir: PathBuf },
    #[error("missing chat file {}", .path.display())]
    MissingFile { path: PathBuf },
    #[error("chat database {}: {error}", .path.display())]
    Database { path: PathBuf, error: rusqlite::Error },
    #[error("chat database {} records no format version", .path.display())]
    Unversioned { path: PathBuf },
    #[error("chat {} has format version {version}, newer than the {known} this app reads", .path.display())]
    NewerFormat { path: PathBuf, version: usize, known: usize },
    #[error("neither XDG_DATA_HOME nor HOME is set")]
    NoDataDir,
    #[error("{path} is not valid JSON: {error}")]
    Parse { path: String, error: serde_json::Error },
    #[error("invalid value for chat field at {path}")]
    InvalidValue { path: String, reason: Refusal },
    #[error("missing required chat key at {path}")]
    MissingKey { path: String },
    #[error("unknown chat key at {path}")]
    UnknownKey { path: String },
    #[error("Turn not found.")]
    TurnNotFound,
    #[error("Message not found.")]
    MessageNotFound,
    #[error("Invalid turn index.")]
    InvalidTurnIndex,
    #[error("Chat name is required.")]
    NameRequired,
    #[error("Label must not be empty.")]
    LabelRequired,
    #[error("Label is {width} columns wide; at most {LABEL_LIMIT} are allowed.")]
    LabelTooLong { width: usize },
    #[error("Label {label:?} must be one line without control characters.")]
    LabelNotOneLine { label: String },
    #[error("{0}")]
    Config(#[from] config::Error),
    #[error("Choose a connection provider first.")]
    NoProvider,
    #[error("A chat keeps no {kind} overrides.")]
    NoOverrides { kind: Kind },
    #[error("No {kind} is selected.")]
    NoSelection { kind: Kind },
    #[error(
        "The provider's context window is unknown and could not be retrieved. \
         Test the connection or set a context size."
    )]
    UnknownContextSize,
    #[error(
        "The prompt does not fit the context budget: {used} tokens against the {limit} \
         that fit. The system prompt and the last user message are never evicted, so \
         raise the context size, lower the generation reserve, or shorten them."
    )]
    PromptOverBudget { used: i64, limit: i64 },
    #[error("Context record data for message {message_id:?} is empty.")]
    EmptyContextRecord { message_id: String },
    #[error("Context item log lines must all be non-empty strings; got {lines:?}.")]
    EmptyContextItemLogLine { lines: Vec<String> },
    #[error("Streaming in progress.")]
    StreamingInProgress,
    #[error("Continuing a message requires a text-completions connection.")]
    ContinueNeedsTextCompletions,
    #[error("Only the newest message can be continued.")]
    ContinueNotNewest,
    #[error("Only a model message can be continued.")]
    ContinueNotModel,
    #[error("There is nothing to continue.")]
    NothingToContinue,
    #[error("Only a model message has reasoning.")]
    ReasoningNotModel,
}

impl Error {
    pub fn is_refusal(&self) -> bool {
        match self {
            Error::Config(error) => error.is_refusal(),
            Error::NameRequired
            | Error::LabelRequired
            | Error::LabelTooLong { .. }
            | Error::LabelNotOneLine { .. }
            | Error::NoProvider
            | Error::NoOverrides { .. }
            | Error::NoSelection { .. }
            | Error::UnknownContextSize
            | Error::PromptOverBudget { .. }
            | Error::StreamingInProgress
            | Error::ContinueNeedsTextCompletions
            | Error::ContinueNotNewest
            | Error::ContinueNotModel
            | Error::NothingToContinue
            | Error::ReasoningNotModel => true,
            Error::Io { .. }
            | Error::NotAChat { .. }
            | Error::MissingFile { .. }
            | Error::Database { .. }
            | Error::Unversioned { .. }
            | Error::NewerFormat { .. }
            | Error::NoDataDir
            | Error::Parse { .. }
            | Error::InvalidValue { .. }
            | Error::MissingKey { .. }
            | Error::UnknownKey { .. }
            | Error::TurnNotFound
            | Error::MessageNotFound
            | Error::InvalidTurnIndex
            | Error::EmptyContextRecord { .. }
            | Error::EmptyContextItemLogLine { .. } => false,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path, .. } | Error::MissingKey { path } | Error::UnknownKey { path } => Some(path),
            Error::Config(error) => error.path(),
            Error::Io { .. }
            | Error::NotAChat { .. }
            | Error::MissingFile { .. }
            | Error::Database { .. }
            | Error::Unversioned { .. }
            | Error::NewerFormat { .. }
            | Error::NoDataDir
            | Error::Parse { .. }
            | Error::TurnNotFound
            | Error::MessageNotFound
            | Error::InvalidTurnIndex
            | Error::NameRequired
            | Error::LabelRequired
            | Error::LabelTooLong { .. }
            | Error::LabelNotOneLine { .. }
            | Error::NoProvider
            | Error::NoOverrides { .. }
            | Error::NoSelection { .. }
            | Error::UnknownContextSize
            | Error::PromptOverBudget { .. }
            | Error::EmptyContextRecord { .. }
            | Error::EmptyContextItemLogLine { .. }
            | Error::StreamingInProgress
            | Error::ContinueNeedsTextCompletions
            | Error::ContinueNotNewest
            | Error::ContinueNotModel
            | Error::NothingToContinue
            | Error::ReasoningNotModel => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
