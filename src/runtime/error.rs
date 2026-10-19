use std::io;
use std::path::PathBuf;

use crate::config::{ProviderKey, Refusal};
use crate::{auth, chat, config, transport};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
    #[error("{0}")]
    Config(config::Error),
    #[error("{0}")]
    Chat(chat::Error),
    #[error("{message}")]
    InvalidValue { message: String, source: config::Error },
    #[error("Another copy of Ashyo is already running.")]
    AlreadyRunning,
    #[error("Chat not found.")]
    ChatNotFound,
    #[error("Chat not loaded.")]
    ChatNotLoaded,
    #[error("{0}")]
    Transport(#[from] transport::Error),
    #[error("{0}")]
    Auth(#[source] auth::Error),
    #[error("API key is required.")]
    ApiKeyRequired,
    #[error("{} is not logged in; log in from the connection settings' Login row.", .0.label())]
    NotLoggedIn(ProviderKey),
    #[error("{} has no login.", .0.label())]
    NoLogin(ProviderKey),
    #[error("{} has no account named {account:?}.", .provider.label())]
    UnknownAccount { provider: ProviderKey, account: String },
    #[error("The credential changed while it was being replaced.")]
    CredentialSuperseded,
    #[error("Model picker is not available for provider {:?}.", .0.label())]
    ModelPickerUnavailable(ProviderKey),
    #[error("Model providers are not available for provider {:?}.", .0.label())]
    ModelProvidersUnavailable(ProviderKey),
    #[error("Chat is not streaming.")]
    NotStreaming,
    #[error("Cannot close chat while streaming is in progress.")]
    ClosingWhileStreaming,
    #[error("Chat is still saving.")]
    ChatSaving,
    #[error("Chat is still opening.")]
    ChatOpening,
    #[error("Not a transcript Ashyo can read.")]
    NotATranscript,
    #[error("No file at {}.", .0.display())]
    NoFile(PathBuf),
    #[error("The {0} panicked.")]
    Panicked(&'static str),
    #[error("Could not save {chat}: {source}")]
    NotSaved { chat: String, source: Box<Error> },
    #[error("Could not load {chat}: {source}")]
    NotLoaded { chat: String, source: Box<Error> },
    #[error("Could not load the other branches of {chat}: {reason}")]
    BranchesNotLoaded { chat: String, reason: String },
    #[error("{chat} still names the old {noun} {name:?}: {source}")]
    StillNamed { chat: String, noun: String, name: String, source: Box<Error> },
}

impl From<auth::Error> for Error {
    fn from(error: auth::Error) -> Self {
        match error {
            auth::Error::UnknownAccount { provider, account } => Error::UnknownAccount { provider, account },
            auth::Error::Superseded => Error::CredentialSuperseded,
            error => Error::Auth(error),
        }
    }
}

fn worded(error: &config::Error) -> Option<String> {
    let config::Error::InvalidValue { reason, field: Some(field), .. } = error else {
        return None;
    };
    let label = config::field_label(field)?;
    Some(match reason {
        Refusal::Required => format!("{label} is required."),
        Refusal::NotOneOf(options) => format!("{label} must be one of: {}.", options.join(", ")),
        Refusal::NotBoolean => format!("{label} must be true or false."),
        Refusal::NotInteger => format!("{label} must be an integer."),
        Refusal::NotNumber => format!("{label} must be a number."),
        Refusal::OutOfRange { min: Some(min), max: Some(max) } => format!("{label} must be between {min} and {max}."),
        Refusal::OutOfRange { min: Some(min), max: None } => format!("{label} must be {min} or higher."),
        Refusal::OutOfRange { min: None, max: Some(max) } => format!("{label} must be {max} or lower."),
        Refusal::TooMany { max } => format!("{label} can hold at most {max} entries."),
        Refusal::NotUrl => "Not a valid URL.".to_owned(),
        Refusal::NotObject => format!("{label} must be a JSON object."),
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
    pub fn is_refusal(&self) -> bool {
        match self {
            Error::Config(error) => error.is_refusal(),
            Error::Chat(error) => error.is_refusal(),
            Error::InvalidValue { .. }
            | Error::AlreadyRunning
            | Error::ApiKeyRequired
            | Error::NotLoggedIn(_)
            | Error::NoLogin(_)
            | Error::UnknownAccount { .. }
            | Error::CredentialSuperseded
            | Error::ModelPickerUnavailable(_)
            | Error::ModelProvidersUnavailable(_)
            | Error::NotStreaming
            | Error::ClosingWhileStreaming
            | Error::ChatSaving
            | Error::ChatOpening
            | Error::NotATranscript
            | Error::NoFile(_) => true,
            Error::Io { .. }
            | Error::ChatNotFound
            | Error::ChatNotLoaded
            | Error::Transport(_)
            | Error::Auth(_)
            | Error::Panicked(_)
            | Error::NotSaved { .. }
            | Error::NotLoaded { .. }
            | Error::BranchesNotLoaded { .. }
            | Error::StillNamed { .. } => false,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
