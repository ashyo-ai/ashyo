use std::io;
use std::path::PathBuf;

use crate::config::{self, Kind, Refusal};

/// Validation variants carry the field path from its file; in `messages[N]`, N is the line.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("chat file {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The directory has no `meta.json`, so it is not a chat.
    #[error("{} is not a chat: no meta.json", .dir.display())]
    NotAChat { dir: PathBuf },
    /// `meta.json` is present but `state.json` or `messages.jsonl` is not.
    #[error("missing chat file {}", .path.display())]
    MissingFile { path: PathBuf },
    /// No chats directory could be derived from `XDG_DATA_HOME` or `HOME`.
    #[error("neither XDG_DATA_HOME nor HOME is set")]
    NoDataDir,
    /// `path` is `meta`, `state`, or `messages[N]`.
    #[error("{path} is not valid JSON: {source}")]
    Parse { path: String, source: serde_json::Error },
    /// A present value has the wrong type or is out of range.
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
    /// A chat was renamed to a name that is blank once its whitespace is collapsed.
    #[error("Chat name is required.")]
    NameRequired,
    /// A turn was labeled with a label that is empty once trimmed.
    #[error("Label must not be empty.")]
    LabelRequired,
    /// A turn was labeled with a label of `length` characters, past the 80 a label holds.
    #[error("Label is {length} characters; at most 80 are allowed.")]
    LabelTooLong { length: usize },
    /// A turn was labeled with a label holding a control character.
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
    /// The connection has no context size and the provider could not report one.
    #[error(
        "The provider's context window is unknown and could not be retrieved. \
         Test the connection or set a context size."
    )]
    UnknownContextSize,
    /// `used` exceeds `limit` even with every droppable item evicted.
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
    /// The message to continue holds only whitespace.
    #[error("There is nothing to continue.")]
    NothingToContinue,
    #[error("Only a model message has reasoning.")]
    ReasoningNotModel,
}

impl Error {
    /// Whether the request itself made it impossible rather than something going wrong doing it;
    /// shown, not logged.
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
