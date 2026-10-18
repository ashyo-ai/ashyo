use std::io;
use std::path::PathBuf;

use super::Kind;
use super::refusal::Refusal;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Item(Kind, String),
    Ui(String),
    Lore(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config file {}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
    #[error("config file is not valid JSON: {0}")]
    Parse(serde_json::Error),
    #[error("neither XDG_CONFIG_HOME nor HOME is set")]
    NoConfigDir,
    #[error("invalid value for config field at {path}")]
    InvalidValue { path: String, reason: Refusal, field: Option<Field> },
    #[error("missing required config key at {path}")]
    MissingKey { path: String },
    #[error("duplicate config name {name:?} at {path}")]
    DuplicateName { name: String, path: String },
    #[error("duplicate lore entry uid {uid} at {path}")]
    DuplicateUid { uid: i64, path: String },
    #[error("unknown config key at {path}")]
    UnknownKey { path: String },
    #[error("No {kind} is named {name:?}.")]
    UnknownItem { kind: Kind, name: String },
    #[error("Name is required.")]
    NameRequired,
    #[error("Name already exists.")]
    NameTaken { name: String },
    #[error("Cannot override config key {key:?}.")]
    NotOverridable { key: String },
    #[error("Cannot delete the default {kind}.")]
    DeleteDefault { kind: Kind },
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
    #[error("Not a valid item file.")]
    NotItemFile,
    #[error("Unknown item kind \"{kind}\".")]
    UnknownItemKind { kind: String },
    #[error("Unsupported item file version {version}.")]
    UnsupportedVersion { version: String },
    #[error("Unknown key \"{key}\" in this {kind}.")]
    UnknownItemKey { kind: Kind, key: String },
    #[error("Missing key \"{key}\" in this {kind}.")]
    MissingItemKey { kind: Kind, key: String },
    #[error("This lore book has no entry {}.", .index + 1)]
    UnknownLoreEntry { index: usize },
    #[error("Not a valid pattern: {reason}.")]
    InvalidPattern { path: String, reason: String },
    #[error("SillyTavern context templates can't be imported: Ashyo's context template is a list of rows.")]
    SillyTavernContextTemplate,
    #[error(
        "A SillyTavern reasoning template has no Ashyo kind; its prefix and suffix import with an instruct template in a master file."
    )]
    SillyTavernReasoningTemplate,
    #[error("SillyTavern Chat Completion presets can't be imported.")]
    SillyTavernChatCompletionPreset,
    #[error("This SillyTavern file holds nothing Ashyo imports.")]
    SillyTavernNothingImportable,
}

impl Error {
    pub(crate) fn unknown_item(kind: Kind, name: &str) -> Error {
        Error::UnknownItem { kind, name: name.to_owned() }
    }

    pub(crate) fn at_field(self, field: Field) -> Error {
        match self {
            Error::InvalidValue { path, reason, field: None } => {
                Error::InvalidValue { path, reason, field: Some(field) }
            }
            other => other,
        }
    }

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
            | Error::CardWithoutName
            | Error::NotItemFile
            | Error::UnknownItemKind { .. }
            | Error::UnsupportedVersion { .. }
            | Error::UnknownItemKey { .. }
            | Error::MissingItemKey { .. }
            | Error::UnknownLoreEntry { .. }
            | Error::InvalidPattern { .. }
            | Error::SillyTavernContextTemplate
            | Error::SillyTavernReasoningTemplate
            | Error::SillyTavernChatCompletionPreset
            | Error::SillyTavernNothingImportable => true,
            Error::Io { .. }
            | Error::Parse(_)
            | Error::NoConfigDir
            | Error::MissingKey { .. }
            | Error::DuplicateName { .. }
            | Error::DuplicateUid { .. }
            | Error::UnknownKey { .. } => false,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Error::InvalidValue { path, .. }
            | Error::MissingKey { path }
            | Error::DuplicateName { path, .. }
            | Error::DuplicateUid { path, .. }
            | Error::UnknownKey { path }
            | Error::InvalidPattern { path, .. } => Some(path),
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
            | Error::CardWithoutName
            | Error::NotItemFile
            | Error::UnknownItemKind { .. }
            | Error::UnsupportedVersion { .. }
            | Error::UnknownItemKey { .. }
            | Error::MissingItemKey { .. }
            | Error::UnknownLoreEntry { .. }
            | Error::SillyTavernContextTemplate
            | Error::SillyTavernReasoningTemplate
            | Error::SillyTavernChatCompletionPreset
            | Error::SillyTavernNothingImportable => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
