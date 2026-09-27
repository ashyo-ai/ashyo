//! Runtime errors.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::{chat, config};

/// An error raised while preparing the runtime or running one of its tasks.
#[derive(Debug)]
pub enum Error {
    /// A directory could not be created or read, or a chat file's size could not be read.
    Io { path: PathBuf, source: io::Error },
    /// The config file failed to load, or its path could not be derived.
    Config(config::Error),
    /// A chat bundle failed to read or write, or the chats directory could not be derived.
    Chat(chat::Error),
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

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Config(error) => error.fmt(f),
            Error::Chat(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Config(error) => Some(error),
            Error::Chat(error) => Some(error),
        }
    }
}

/// The runtime result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
