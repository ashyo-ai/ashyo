use std::io;
use std::path::PathBuf;

use super::Kind;
use super::refusal::Refusal;

/// The field a write named: a key of an item of a kind, or an appearance preference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Item(Kind, String),
    Ui(String),
}

/// Validation variants carry dotted field paths, e.g. `config.connection_presets[0].port`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config file {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("config file is not valid JSON: {0}")]
    Parse(#[source] serde_json::Error),
    #[error("neither XDG_CONFIG_HOME nor HOME is set")]
    NoConfigDir,
    /// A present value has the wrong type or fails its field's validator; `field` is the field a
    /// write named, which a load leaves out.
    #[error("invalid value for config field at {path}")]
    InvalidValue { path: String, reason: Refusal, field: Option<Field> },
    #[error("missing required config key at {path}")]
    MissingKey { path: String },
    #[error("duplicate config name {name:?} at {path}")]
    DuplicateName { name: String, path: String },
    /// Also a connection-preset key outside its provider's field set.
    #[error("unknown config key at {path}")]
    UnknownKey { path: String },
    #[error("No {kind} is named {name:?}.")]
    UnknownItem { kind: Kind, name: String },
    #[error("Name is required.")]
    NameRequired,
    #[error("Name already exists.")]
    NameTaken { name: String },
    /// A field that is set only by naming an item, never as a value.
    #[error("Cannot override config key {key:?}.")]
    NotOverridable { key: String },
    #[error("Cannot delete the default {kind}.")]
    DeleteDefault { kind: Kind },
    /// Every load seeds a built-in missing by name, so renaming one would resurrect it.
    #[error("Cannot rename the built-in {kind} {name:?}.")]
    RenameBuiltin { kind: Kind, name: String },
    #[error("The PNG has no embedded character card.")]
    PngWithoutCard,
    #[error("The PNG character card data could not be decoded.")]
    PngCardUndecodable,
    #[error("Not a character card: expected JSON or a PNG card.")]
    NotCardData,
    #[error("Not a character card: expected a JSON object.")]
    CardNotObject,
    #[error("The character card has no name.")]
    CardWithoutName,
}

impl Error {
    pub(crate) fn unknown_item(kind: Kind, name: &str) -> Error {
        Error::UnknownItem { kind, name: name.to_owned() }
    }

    /// A refused value names the field it was written to.
    pub(crate) fn at_field(self, field: Field) -> Error {
        match self {
            Error::InvalidValue { path, reason, field: None } => {
                Error::InvalidValue { path, reason, field: Some(field) }
            }
            other => other,
        }
    }

    /// Whether the request itself made it impossible rather than something going wrong doing it;
    /// shown, not logged. A value is refused when a write names its field, as every write does, and
    /// fails a file's load.
    pub fn is_refusal(&self) -> bool {
        match self {
            Error::InvalidValue { field, .. } => field.is_some(),
            Error::UnknownItem { .. }
            | Error::NameRequired
            | Error::NameTaken { .. }
            | Error::NotOverridable { .. }
            | Error::DeleteDefault { .. }
            | Error::RenameBuiltin { .. }
            | Error::PngWithoutCard
            | Error::PngCardUndecodable
            | Error::NotCardData
            | Error::CardNotObject
            | Error::CardWithoutName => true,
            Error::Io { .. }
            | Error::Parse(_)
            | Error::NoConfigDir
            | Error::MissingKey { .. }
            | Error::DuplicateName { .. }
            | Error::UnknownKey { .. } => false,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path, .. }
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

pub type Result<T, E = Error> = std::result::Result<T, E>;
