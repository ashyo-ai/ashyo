use std::io;
use std::path::PathBuf;

use crate::provider::ProviderKey;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    /// A symlink, or anything else but a regular file, where the file should be.
    #[error("{}: the credentials file must be a regular file, not a symlink", .path.display())]
    NotRegular { path: PathBuf },
    /// Readable or writable by anyone but its owner.
    #[error("{}: permissions {mode:04o} expose credentials; require 0600", .path.display())]
    Permissions { path: PathBuf, mode: u32 },
    #[error("{}: {source}", .path.display())]
    Parse { path: PathBuf, source: serde_json::Error },
    #[error("{}: unsupported credentials file version; require {}", .path.display(), super::VERSION)]
    Version { path: PathBuf },
    /// Not the envelope; `at` is the offending part's path, e.g. `accounts.<provider>`.
    #[error("{}: invalid credentials at {at}", .path.display())]
    Envelope { path: PathBuf, at: String },
    /// A credential that is not an object with a string `type`.
    #[error("A credential must be an object with a string type.")]
    InvalidCredential,
    #[error("Name is required.")]
    NameRequired,
    #[error("Name already exists.")]
    NameTaken { name: String },
    #[error("{} has no account named {account:?}.", .provider.label())]
    UnknownAccount { provider: ProviderKey, account: String },
    /// A conditional write refused: the entry changed after the caller read it.
    #[error("The credential changed while it was being replaced.")]
    Superseded,
    /// An OAuth call or its answer failed, as the message says.
    #[error("{0}")]
    Oauth(String),
    /// The login was cancelled before it finished.
    #[error("Login cancelled.")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
