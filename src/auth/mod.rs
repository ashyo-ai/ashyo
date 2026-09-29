//! Every credential Ashyo holds, in `auth.json` beside the chats, keyed by provider and account name.

mod callback;
mod error;
mod oauth;
mod store;

pub use error::{Error, Result};
pub use oauth::{Http, Issuer, Method, Oauth, OauthClient, Tokens, open_browser};
pub use store::{Sidecar, Store};

/// The file the store keeps: the data directory's `auth.json`.
pub const FILE: &str = "auth.json";

/// The envelope version this store reads and writes.
pub const VERSION: u64 = 1;

/// An account's entry before a key or a login fills it.
pub const NO_CREDENTIAL: &str = "none";

/// An entry holding an API key under `api_key`.
pub const API_KEY: &str = "api_key";

/// An entry holding an OAuth login's tokens.
pub const OAUTH: &str = "oauth";
