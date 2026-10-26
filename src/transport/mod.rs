mod error;
mod http;
mod network;
mod request;
mod stop;
mod stream;

pub use error::{Error, Result};
pub use network::{Network, Response};
pub use request::{Request, endpoint};
pub use stop::Stop;
pub use stream::Delta;

pub(crate) use http::{Reply, get, post, post_stream};
pub(crate) use request::CALL_CONNECT_TIMEOUT;
pub(crate) use stream::{Event, decode, read_event};
