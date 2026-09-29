use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::config::ProviderKey;
use crate::{auth, chat, config, transport};

#[derive(Debug)]
pub enum Error {
    /// A directory could not be created, read, or deleted, or a chat file's size could not be read.
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// The config file failed to load, or its path could not be derived.
    Config(config::Error),
    /// A bundle read or write, the chats directory's derivation, or a chat operation failed.
    Chat(chat::Error),
    /// No chat bundle has the id.
    ChatNotFound,
    /// No open chat has the id.
    ChatNotLoaded,
    Transport(transport::Error),
    /// The credentials file failed to load or save, or refused a change.
    Auth(auth::Error),
    ApiKeyRequired,
    /// The provider needs a login its connection's account does not hold.
    NotLoggedIn(ProviderKey),
    /// The provider authenticates with no login, so it has none to start or end.
    NoLogin(ProviderKey),
    /// The connection names an account its provider does not have.
    UnknownAccount {
        provider: ProviderKey,
        account: String,
    },
    /// A conditional credential write refused: the entry changed after the caller read it.
    CredentialSuperseded,
    /// The provider lists no models.
    ModelPickerUnavailable(ProviderKey),
    /// The provider lists no providers it routes to.
    ModelProvidersUnavailable(ProviderKey),
    NotStreaming,
    ClosingWhileStreaming,
    /// The worker running the provider request with this name panicked.
    Panicked(&'static str),
    /// A rename or delete landed, but these chats' bundles still name the old `noun`.
    PropagationIncomplete {
        noun: String,
        chats: Vec<String>,
    },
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

/// An unknown account and a superseded write are the runtime's own refusals.
impl From<auth::Error> for Error {
    fn from(error: auth::Error) -> Self {
        match error {
            auth::Error::UnknownAccount { provider, account } => {
                Error::UnknownAccount { provider, account }
            }
            auth::Error::Superseded => Error::CredentialSuperseded,
            error => Error::Auth(error),
        }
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
            Error::Auth(error) => error.fmt(f),
            Error::ApiKeyRequired => write!(f, "API key is required."),
            Error::NotLoggedIn(provider) => write!(
                f,
                "{} is not logged in; log in from the connection settings' Login row.",
                provider.label()
            ),
            Error::NoLogin(provider) => write!(f, "{} has no login.", provider.label()),
            Error::UnknownAccount { provider, account } => {
                write!(f, "{} has no account named {account:?}.", provider.label())
            }
            Error::CredentialSuperseded => {
                write!(f, "The credential changed while it was being replaced.")
            }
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
            Error::PropagationIncomplete { noun, chats } => write!(
                f,
                "Done, but {} chat(s) still name the old {noun}: {}.",
                chats.len(),
                chats.join(", ")
            ),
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
            Error::Auth(error) => Some(error),
            Error::ChatNotFound
            | Error::ChatNotLoaded
            | Error::ApiKeyRequired
            | Error::NotLoggedIn(_)
            | Error::NoLogin(_)
            | Error::UnknownAccount { .. }
            | Error::CredentialSuperseded
            | Error::ModelPickerUnavailable(_)
            | Error::ModelProvidersUnavailable(_)
            | Error::NotStreaming
            | Error::ClosingWhileStreaming
            | Error::Panicked(_)
            | Error::PropagationIncomplete { .. } => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
