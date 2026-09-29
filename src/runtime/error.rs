//! Runtime errors.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::config::ProviderKey;
use crate::{chat, config, transport};

/// An error raised while preparing the runtime or running one of its tasks.
#[derive(Debug)]
pub enum Error {
    /// A directory could not be created, read, or deleted, or a chat file's size could not be
    /// read.
    Io { path: PathBuf, source: io::Error },
    /// The config file failed to load, or its path could not be derived.
    Config(config::Error),
    /// A chat bundle failed to read or write, the chats directory could not be derived, or a
    /// chat operation failed.
    Chat(chat::Error),
    /// No chat bundle has the id.
    ChatNotFound,
    /// No open chat has the id.
    ChatNotLoaded,
    /// A call to the provider's backend failed.
    Transport(transport::Error),
    /// The connection's provider needs an API key and it has none.
    ApiKeyRequired,
    /// The provider lists no models.
    ModelPickerUnavailable(ProviderKey),
    /// The provider lists no providers it routes to.
    ModelProvidersUnavailable(ProviderKey),
    /// Stopping was asked of a chat no generation is streaming into.
    NotStreaming,
    /// Closing was asked of a chat a generation is streaming into.
    ClosingWhileStreaming,
    /// The worker running the provider request with this name panicked.
    Panicked(&'static str),
}

impl From<config::Error> for Error {
    fn from(error: config::Error) -> Self {
        Error::Config(error)
    }
}

impl From<chat::Error> for Error {
    fn from(error: chat::Error) -> Self {
        Error::Chat(error)
    }
}

impl From<transport::Error> for Error {
    fn from(error: transport::Error) -> Self {
        Error::Transport(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Config(error) => error.fmt(f),
            Error::Chat(error) => error.fmt(f),
            Error::ChatNotFound => write!(f, "Chat not found."),
            Error::ChatNotLoaded => write!(f, "Chat not loaded."),
            Error::Transport(error) => error.fmt(f),
            Error::ApiKeyRequired => write!(f, "API key is required."),
            Error::ModelPickerUnavailable(provider) => write!(
                f,
                "Model picker is not available for provider {:?}.",
                provider.label()
            ),
            Error::ModelProvidersUnavailable(provider) => write!(
                f,
                "Model providers are not available for provider {:?}.",
                provider.label()
            ),
            Error::NotStreaming => write!(f, "Chat is not streaming."),
            Error::ClosingWhileStreaming => {
                write!(f, "Cannot close chat while streaming is in progress.")
            }
            Error::Panicked(name) => write!(f, "The {name} panicked."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Config(error) => Some(error),
            Error::Chat(error) => Some(error),
            Error::Transport(error) => Some(error),
            Error::ChatNotFound
            | Error::ChatNotLoaded
            | Error::ApiKeyRequired
            | Error::ModelPickerUnavailable(_)
            | Error::ModelProvidersUnavailable(_)
            | Error::NotStreaming
            | Error::ClosingWhileStreaming
            | Error::Panicked(_) => None,
        }
    }
}

/// The runtime result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
