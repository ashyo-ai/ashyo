//! Chat bundle read and write errors, and the errors of the chat operations.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::config::{self, Kind};

/// An error raised while reading or writing a chat bundle, or by a chat operation.
///
/// Every validation variant carries the offending field path rooted at its file, such as
/// `meta.name`, `state.samplers.chat_completions.preset`, or `messages[2].alternates[0].content`,
/// where the index after `messages` is the line.
#[derive(Debug)]
pub enum Error {
    /// A bundle file could not be read, written, or renamed into place.
    Io { path: PathBuf, source: io::Error },
    /// The directory has no `meta.json`, so it is not a chat.
    NotAChat { dir: PathBuf },
    /// `meta.json` is present but `state.json` or `messages.jsonl` is not.
    MissingFile { path: PathBuf },
    /// No chats directory could be derived from `XDG_DATA_HOME` or `HOME`.
    NoDataDir,
    /// A file, or a line of `messages.jsonl`, is not well-formed JSON; `path` is `meta`,
    /// `state`, or `messages[N]`.
    Parse {
        path: String,
        source: serde_json::Error,
    },
    /// A present value has the wrong type or is out of range.
    InvalidValue { path: String },
    /// A settings change gave a field a value it refuses, `message` saying why in the field's
    /// label's terms.
    InvalidSetting { path: String, message: String },
    /// A required key is absent.
    MissingKey { path: String },
    /// A key the file's shape does not have at that position.
    UnknownKey { path: String },
    /// No turn of the chat has the id.
    TurnNotFound,
    /// No message of the chat has the id.
    MessageNotFound,
    /// A turn was moved to an index outside the chat's turns.
    InvalidTurnIndex,
    /// A chat was renamed to a name that is blank once its whitespace is collapsed.
    NameRequired,
    /// A turn was labeled with a label that is empty once trimmed.
    LabelRequired,
    /// A turn was labeled with a label of `length` characters, past the 80 a label holds.
    LabelTooLong { length: usize },
    /// A turn was labeled with a label holding a control character.
    LabelNotOneLine { label: String },
    /// A settings change failed against the config.
    Config(config::Error),
    /// The operation needs the chat's connection to have a provider.
    NoProvider,
    /// The kind's selection keeps no overrides.
    NoOverrides { kind: Kind },
    /// The operation needs an item of the kind to be selected.
    NoSelection { kind: Kind },
    /// The connection has no context size and the provider could not report one.
    UnknownContextSize,
    /// The prompt's count, `used`, exceeds the `limit` of the context budget even with every
    /// droppable item evicted.
    PromptOverBudget { used: i64, limit: i64 },
    /// A context record was written with no data.
    EmptyContextRecord { message_id: String },
    /// Context item log lines were appended with an empty one among them.
    EmptyContextItemLogLine { lines: Vec<String> },
    /// A generation is streaming into the chat.
    StreamingInProgress,
    /// Continuing a message needs a connection speaking text completions.
    ContinueNeedsTextCompletions,
    /// Only the tail turn's message can be continued.
    ContinueNotNewest,
    /// Only a model message can be continued.
    ContinueNotModel,
    /// The message to continue holds only whitespace.
    NothingToContinue,
    /// Only a model message has reasoning to edit.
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

/// The chat result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
