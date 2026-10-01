use std::io;
use std::path::PathBuf;

use crate::provider::ProviderKey;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: the credentials file must be a regular file, not a symlink", .path.display())]
    NotRegular { path: PathBuf },
    #[error("{}: permissions {mode:04o} expose credentials; require 0600", .path.display())]
    Permissions { path: PathBuf, mode: u32 },
    #[error("{}: {source}", .path.display())]
    Parse { path: PathBuf, source: serde_json::Error },
    #[error("{}: unsupported credentials file version; require {}", .path.display(), super::VERSION)]
    Version { path: PathBuf },
    #[error("{}: invalid credentials at {at}", .path.display())]
    Envelope { path: PathBuf, at: String },
    #[error("A credential must be an object with a string type.")]
    InvalidCredential,
    #[error("Name is required.")]
    NameRequired,
    #[error("Name already exists.")]
    NameTaken { name: String },
    #[error("{} has no account named {account:?}.", .provider.label())]
    UnknownAccount { provider: ProviderKey, account: String },
    #[error("The credential changed while it was being replaced.")]
    Superseded,
    #[error("{0}")]
    Oauth(String),
    #[error("Login cancelled.")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
