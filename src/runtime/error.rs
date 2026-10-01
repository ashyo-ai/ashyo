use std::io;
use std::path::PathBuf;

use crate::config::{ProviderKey, Refusal};
use crate::{auth, chat, config, transport, view};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A directory could not be created, read, or deleted, or a chat file's size could not be read.
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The config file failed to load, or its path could not be derived.
    #[error("{0}")]
    Config(config::Error),
    /// A bundle read or write, the chats directory's derivation, or a chat operation failed.
    #[error("{0}")]
    Chat(chat::Error),
    /// A value written to a field a view spec shows, refused in its label's terms.
    #[error("{message}")]
    InvalidValue { message: String, source: config::Error },
    /// No chat bundle has the id.
    #[error("Chat not found.")]
    ChatNotFound,
    /// No open chat has the id.
    #[error("Chat not loaded.")]
    ChatNotLoaded,
    #[error("{0}")]
    Transport(#[from] transport::Error),
    /// The credentials file failed to load or save, or refused a change.
    #[error("{0}")]
    Auth(#[source] auth::Error),
    #[error("API key is required.")]
    ApiKeyRequired,
    /// The provider needs a login its connection's account does not hold.
    #[error("{} is not logged in; log in from the connection settings' Login row.", .0.label())]
    NotLoggedIn(ProviderKey),
    /// The provider authenticates with no login, so it has none to start or end.
    #[error("{} has no login.", .0.label())]
    NoLogin(ProviderKey),
    /// The connection names an account its provider does not have.
    #[error("{} has no account named {account:?}.", .provider.label())]
    UnknownAccount { provider: ProviderKey, account: String },
    /// A conditional credential write refused: the entry changed after the caller read it.
    #[error("The credential changed while it was being replaced.")]
    CredentialSuperseded,
    /// The provider lists no models.
    #[error("Model picker is not available for provider {:?}.", .0.label())]
    ModelPickerUnavailable(ProviderKey),
    /// The provider lists no providers it routes to.
    #[error("Model providers are not available for provider {:?}.", .0.label())]
    ModelProvidersUnavailable(ProviderKey),
    #[error("Chat is not streaming.")]
    NotStreaming,
    #[error("Cannot close chat while streaming is in progress.")]
    ClosingWhileStreaming,
    /// The worker running the provider request with this name panicked.
    #[error("The {0} panicked.")]
    Panicked(&'static str),
    /// A rename or delete landed, but these chats' bundles still name the old `noun`.
    #[error("Done, but {} chat(s) still name the old {noun}: {}.", .chats.len(), .chats.join(", "))]
    PropagationIncomplete { noun: String, chats: Vec<String> },
}

/// An unknown account and a superseded write are the runtime's own refusals.
impl From<auth::Error> for Error {
    fn from(error: auth::Error) -> Self {
        match error {
            auth::Error::UnknownAccount { provider, account } => Error::UnknownAccount { provider, account },
            auth::Error::Superseded => Error::CredentialSuperseded,
            error => Error::Auth(error),
        }
    }
}

/// The settings' words for a refused value, for every field a write names that a view spec shows; any
/// other refusal keeps the config's text.
fn worded(error: &config::Error) -> Option<String> {
    let config::Error::InvalidValue { reason, field: Some((kind, key)), .. } = error else {
        return None;
    };
    let label = view::field_label(*kind, key)?;
    Some(match reason {
        Refusal::Required => format!("{label} is required."),
        Refusal::NotOneOf(options) => format!("{label} must be one of: {}.", options.join(", ")),
        Refusal::NotBoolean => format!("{label} must be true or false."),
        Refusal::NotInteger => format!("{label} must be an integer."),
        Refusal::NotNumber => format!("{label} must be a number."),
        Refusal::OutOfRange { min: Some(min), max: Some(max) } => format!("{label} must be between {min} and {max}."),
        Refusal::OutOfRange { min: Some(min), max: None } => format!("{label} must be {min} or higher."),
        Refusal::OutOfRange { min: None, max: Some(max) } => format!("{label} must be {max} or lower."),
        Refusal::OutOfRange { min: None, max: None } | Refusal::WrongType => format!("Invalid value for {label}."),
    })
}

impl From<config::Error> for Error {
    fn from(error: config::Error) -> Self {
        match worded(&error) {
            Some(message) => Error::InvalidValue { message, source: error },
            None => Error::Config(error),
        }
    }
}

impl From<chat::Error> for Error {
    fn from(error: chat::Error) -> Self {
        match error {
            chat::Error::Config(error) => match worded(&error) {
                Some(message) => Error::InvalidValue { message, source: error },
                None => Error::Chat(chat::Error::Config(error)),
            },
            error => Error::Chat(error),
        }
    }
}

impl Error {
    /// Whether the request itself made it impossible, worded so the user knows what to do instead,
    /// rather than something going wrong doing it; shown, not logged.
    pub fn is_refusal(&self) -> bool {
        match self {
            Error::Config(error) => error.is_refusal(),
            Error::Chat(error) => error.is_refusal(),
            Error::InvalidValue { .. }
            | Error::ApiKeyRequired
            | Error::NotLoggedIn(_)
            | Error::NoLogin(_)
            | Error::UnknownAccount { .. }
            | Error::CredentialSuperseded
            | Error::ModelPickerUnavailable(_)
            | Error::ModelProvidersUnavailable(_)
            | Error::NotStreaming
            | Error::ClosingWhileStreaming => true,
            Error::Io { .. }
            | Error::ChatNotFound
            | Error::ChatNotLoaded
            | Error::Transport(_)
            | Error::Auth(_)
            | Error::Panicked(_)
            | Error::PropagationIncomplete { .. } => false,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
