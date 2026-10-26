mod error;
mod store;

pub use error::{Error, Result};
pub use store::{Sidecar, Store};

pub const FILE: &str = "auth.json";

pub const VERSION: u64 = 1;

pub const NO_CREDENTIAL: &str = "none";

pub const API_KEY: &str = "api_key";
