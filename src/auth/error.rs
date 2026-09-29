use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::provider::ProviderKey;

#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// A symlink, or anything else but a regular file, where the file should be.
    NotRegular {
        path: PathBuf,
    },
    /// Readable or writable by anyone but its owner.
    Permissions {
        path: PathBuf,
        mode: u32,
    },
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    Version {
        path: PathBuf,
    },
    /// Not the envelope; `at` is the offending part's path, e.g. `accounts.<provider>`.
    Envelope {
        path: PathBuf,
        at: String,
    },
    /// A credential that is not an object with a string `type`.
    InvalidCredential,
    NameRequired,
    NameTaken {
        name: String,
    },
    UnknownAccount {
        provider: ProviderKey,
        account: String,
    },
    /// A conditional write refused: the entry changed after the caller read it.
    Superseded,
    /// An OAuth call or its answer failed, as the message says.
    Oauth(String),
    /// The login was cancelled before it finished.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::NotRegular { path } => write!(
                f,
                "{}: the credentials file must be a regular file, not a symlink",
                path.display()
            ),
            Error::Permissions { path, mode } => write!(
                f,
                "{}: permissions {mode:04o} expose credentials; require 0600",
                path.display()
            ),
            Error::Parse { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Version { path } => write!(
                f,
                "{}: unsupported credentials file version; require {}",
                path.display(),
                super::VERSION
            ),
            Error::Envelope { path, at } => {
                write!(f, "{}: invalid credentials at {at}", path.display())
            }
            Error::InvalidCredential => {
                write!(f, "A credential must be an object with a string type.")
            }
            Error::NameRequired => write!(f, "Name is required."),
            Error::NameTaken { .. } => write!(f, "Name already exists."),
            Error::UnknownAccount { provider, account } => {
                write!(f, "{} has no account named {account:?}.", provider.label())
            }
            Error::Superseded => write!(f, "The credential changed while it was being replaced."),
            Error::Oauth(message) => write!(f, "{message}"),
            Error::Cancelled => write!(f, "Login cancelled."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Parse { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
