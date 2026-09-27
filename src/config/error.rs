//! Config load and save errors.

use std::fmt;
use std::io;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    /// The config file could not be read, written, or renamed into place.
    Io { path: PathBuf, source: io::Error },
    /// The file is not well-formed JSON.
    Parse(serde_json::Error),
    /// No config directory could be derived from `XDG_CONFIG_HOME` or `HOME`.
    NoConfigDir,
    /// A present value has the wrong type or fails its field's validator.
    InvalidValue { path: String },
    /// A key without a default is absent.
    MissingKey { path: String },
    /// An `id` already used elsewhere in the config.
    DuplicateId { id: String, path: String },
    /// A `name` already used within the same vector.
    DuplicateName { name: String, path: String },
    /// A connection-preset key outside its provider's field set.
    UnknownKey { path: String },
    /// A connection preset names a provider id that is not shipped.
    UnknownProvider { id: String, path: String },
}

impl Error {
    /// The field path the error names, if it is a validation error.
    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path }
            | Error::MissingKey { path }
            | Error::DuplicateId { path, .. }
            | Error::DuplicateName { path, .. }
            | Error::UnknownKey { path }
            | Error::UnknownProvider { path, .. } => Some(path),
            Error::Io { .. } | Error::Parse(_) | Error::NoConfigDir => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "config file {}: {source}", path.display()),
            Error::Parse(source) => write!(f, "config file is not valid JSON: {source}"),
            Error::NoConfigDir => write!(f, "neither XDG_CONFIG_HOME nor HOME is set"),
            Error::InvalidValue { path } => write!(f, "invalid value for config field at {path}"),
            Error::MissingKey { path } => write!(f, "missing required config key at {path}"),
            Error::DuplicateId { id, path } => write!(f, "duplicate config id {id:?} at {path}"),
            Error::DuplicateName { name, path } => {
                write!(f, "duplicate config name {name:?} at {path}")
            }
            Error::UnknownKey { path } => write!(f, "unknown config key at {path}"),
            Error::UnknownProvider { id, path } => {
                write!(f, "unknown provider id {id:?} at {path}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Parse(source) => Some(source),
            _ => None,
        }
    }
}

/// The config result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
