use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::config::{self, Kind};

/// Validation variants carry the field path from its file; in `messages[N]`, N is the line.
#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// The directory has no `meta.json`, so it is not a chat.
    NotAChat {
        dir: PathBuf,
    },
    /// `meta.json` is present but `state.json` or `messages.jsonl` is not.
    MissingFile {
        path: PathBuf,
    },
    /// No chats directory could be derived from `XDG_DATA_HOME` or `HOME`.
    NoDataDir,
    /// `path` is `meta`, `state`, or `messages[N]`.
    Parse {
        path: String,
        source: serde_json::Error,
    },
    /// A present value has the wrong type or is out of range.
    InvalidValue {
        path: String,
    },
    /// `message` says why in the field's label's terms.
    InvalidSetting {
        path: String,
        message: String,
    },
    MissingKey {
        path: String,
    },
    UnknownKey {
        path: String,
    },
    TurnNotFound,
    MessageNotFound,
    InvalidTurnIndex,
    /// A chat was renamed to a name that is blank once its whitespace is collapsed.
    NameRequired,
    /// A turn was labeled with a label that is empty once trimmed.
    LabelRequired,
    /// A turn was labeled with a label of `length` characters, past the 80 a label holds.
    LabelTooLong {
        length: usize,
    },
    /// A turn was labeled with a label holding a control character.
    LabelNotOneLine {
        label: String,
    },
    Config(config::Error),
    NoProvider,
    NoOverrides {
        kind: Kind,
    },
    NoSelection {
        kind: Kind,
    },
    /// The connection has no context size and the provider could not report one.
    UnknownContextSize,
    /// `used` exceeds `limit` even with every droppable item evicted.
    PromptOverBudget {
        used: i64,
        limit: i64,
    },
    EmptyContextRecord {
        message_id: String,
    },
    EmptyContextItemLogLine {
        lines: Vec<String>,
    },
    StreamingInProgress,
    ContinueNeedsTextCompletions,
    ContinueNotNewest,
    ContinueNotModel,
    /// The message to continue holds only whitespace.
    NothingToContinue,
    ReasoningNotModel,
}

impl From<config::Error> for Error {
    fn from(error: config::Error) -> Self {
        Error::Config(error)
    }
}

impl Error {
    /// The field path the error names, if it is a validation error.
    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path }
            | Error::InvalidSetting { path, .. }
            | Error::MissingKey { path }
            | Error::UnknownKey { path } => Some(path),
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

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "chat file {}: {source}", path.display()),
            Error::NotAChat { dir } => write!(f, "{} is not a chat: no meta.json", dir.display()),
            Error::MissingFile { path } => write!(f, "missing chat file {}", path.display()),
            Error::NoDataDir => write!(f, "neither XDG_DATA_HOME nor HOME is set"),
            Error::Parse { path, source } => write!(f, "{path} is not valid JSON: {source}"),
            Error::InvalidValue { path } => write!(f, "invalid value for chat field at {path}"),
            Error::InvalidSetting { message, .. } => f.write_str(message),
            Error::MissingKey { path } => write!(f, "missing required chat key at {path}"),
            Error::UnknownKey { path } => write!(f, "unknown chat key at {path}"),
            Error::TurnNotFound => write!(f, "Turn not found."),
            Error::MessageNotFound => write!(f, "Message not found."),
            Error::InvalidTurnIndex => write!(f, "Invalid turn index."),
            Error::NameRequired => write!(f, "Chat name is required."),
            Error::LabelRequired => write!(f, "Label must not be empty."),
            Error::LabelTooLong { length } => {
                write!(f, "Label is {length} characters; at most 80 are allowed.")
            }
            Error::LabelNotOneLine { label } => write!(
                f,
                "Label {label:?} must be one line without control characters."
            ),
            Error::Config(error) => error.fmt(f),
            Error::NoProvider => write!(f, "Choose a connection provider first."),
            Error::NoOverrides { kind } => write!(f, "A chat keeps no {kind} overrides."),
            Error::NoSelection { kind } => write!(f, "No {kind} is selected."),
            Error::UnknownContextSize => write!(
                f,
                "The provider's context window is unknown and could not be retrieved. \
                 Test the connection or set a context size."
            ),
            Error::PromptOverBudget { used, limit } => write!(
                f,
                "The prompt does not fit the context budget: {used} tokens against the {limit} \
                 that fit. The system prompt and the last user message are never evicted, so \
                 raise the context size, lower the generation reserve, or shorten them."
            ),
            Error::EmptyContextRecord { message_id } => {
                write!(
                    f,
                    "Context record data for message {message_id:?} is empty."
                )
            }
            Error::EmptyContextItemLogLine { lines } => write!(
                f,
                "Context item log lines must all be non-empty strings; got {lines:?}."
            ),
            Error::StreamingInProgress => write!(f, "Streaming in progress."),
            Error::ContinueNeedsTextCompletions => write!(
                f,
                "Continuing a message requires a text-completions connection."
            ),
            Error::ContinueNotNewest => write!(f, "Only the newest message can be continued."),
            Error::ContinueNotModel => write!(f, "Only a model message can be continued."),
            Error::NothingToContinue => write!(f, "There is nothing to continue."),
            Error::ReasoningNotModel => write!(f, "Only a model message has reasoning."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Parse { source, .. } => Some(source),
            Error::Config(error) => Some(error),
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
