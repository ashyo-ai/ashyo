use std::fmt;
use std::io;
use std::path::PathBuf;

use super::Kind;

/// Validation variants carry dotted field paths, e.g. `config.connection_presets[0].port`.
#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Parse(serde_json::Error),
    NoConfigDir,
    /// A present value has the wrong type or fails its field's validator.
    InvalidValue {
        path: String,
    },
    MissingKey {
        path: String,
    },
    DuplicateName {
        name: String,
        path: String,
    },
    /// Also a connection-preset key outside its provider's field set.
    UnknownKey {
        path: String,
    },
    UnknownItem {
        kind: Kind,
        name: String,
    },
    NameRequired,
    NameTaken {
        name: String,
    },
    /// A field that is set only by naming an item, never as a value.
    NotOverridable {
        key: String,
    },
    DeleteDefault {
        kind: Kind,
    },
    /// Every load seeds a built-in missing by name, so renaming one would resurrect it.
    RenameBuiltin {
        kind: Kind,
        name: String,
    },
    PngWithoutCard,
    PngCardUndecodable,
    NotCardData,
    CardNotObject,
    CardWithoutName,
}

impl Error {
    pub(crate) fn unknown_item(kind: Kind, name: &str) -> Error {
        Error::UnknownItem {
            kind,
            name: name.to_owned(),
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path }
            | Error::MissingKey { path }
            | Error::DuplicateName { path, .. }
            | Error::UnknownKey { path } => Some(path),
            Error::Io { .. }
            | Error::Parse(_)
            | Error::NoConfigDir
            | Error::UnknownItem { .. }
            | Error::NameRequired
            | Error::NameTaken { .. }
            | Error::NotOverridable { .. }
            | Error::DeleteDefault { .. }
            | Error::RenameBuiltin { .. }
            | Error::PngWithoutCard
            | Error::PngCardUndecodable
            | Error::NotCardData
            | Error::CardNotObject
            | Error::CardWithoutName => None,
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
            Error::DuplicateName { name, path } => {
                write!(f, "duplicate config name {name:?} at {path}")
            }
            Error::UnknownKey { path } => write!(f, "unknown config key at {path}"),
            Error::UnknownItem { kind, name } => write!(f, "No {kind} is named {name:?}."),
            Error::NameRequired => write!(f, "Name is required."),
            Error::NameTaken { .. } => write!(f, "Name already exists."),
            Error::NotOverridable { key } => write!(f, "Cannot override config key {key:?}."),
            Error::DeleteDefault { kind } => write!(f, "Cannot delete the default {kind}."),
            Error::RenameBuiltin { kind, name } => {
                write!(f, "Cannot rename the built-in {kind} {name:?}.")
            }
            Error::PngWithoutCard => write!(f, "The PNG has no embedded character card."),
            Error::PngCardUndecodable => {
                write!(f, "The PNG character card data could not be decoded.")
            }
            Error::NotCardData => {
                write!(f, "Not a character card: expected JSON or a PNG card.")
            }
            Error::CardNotObject => write!(f, "Not a character card: expected a JSON object."),
            Error::CardWithoutName => write!(f, "The character card has no name."),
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

pub type Result<T, E = Error> = std::result::Result<T, E>;
