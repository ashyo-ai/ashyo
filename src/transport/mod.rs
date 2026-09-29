//! Endpoints are refused until a connect is observed; no call holds the runtime lock across I/O.

mod endpoint;
mod error;
mod http;
mod request;
mod stream;

pub use endpoint::{
    Cause, Endpoint, EndpointReport, Status, TransportStatus, Verdict, probe_backoff,
};
pub use error::{Error, Result};
pub use http::ContentType;
pub use request::Request;
pub use stream::{Delta, Event};

pub(crate) use endpoint::{GateStep, IMMEDIATE_GATE, WAIT_INTERVAL, address, now_ms, run_probe};
pub(crate) use http::{
    Reply, agent, cancel_calls_on_this_thread, get, post, post_secret, post_stream,
};
pub(crate) use stream::{decode, read_event};
