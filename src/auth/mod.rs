mod callback;
mod error;
mod oauth;
mod store;

pub use error::{Error, Result};
pub use oauth::{Http, Issuer, Method, Oauth, OauthClient, Tokens, open_browser};
pub use store::{Sidecar, Store};

pub(crate) use oauth::form;

pub const FILE: &str = "auth.json";

pub const VERSION: u64 = 1;

pub const NO_CREDENTIAL: &str = "none";

pub const API_KEY: &str = "api_key";

pub const OAUTH: &str = "oauth";
