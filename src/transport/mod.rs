//! The supervised transport: every remote address the backend dials is an [`Endpoint`], refused
//! until a connect is observed, and every call claims its endpoint through a gate first.
//!
//! The endpoints live in the runtime, behind its lock, which no call holds across I/O: each
//! endpoint's supervisor thread runs its probes, each call runs on its own thread, and results
//! and stream events come back over channels. The runtime's transport methods are the calls.

mod endpoint;
mod error;
mod http;
mod request;
mod stream;

pub use endpoint::{
    Cause, Endpoint, EndpointReport, Status, TransportStatus, Verdict, probe_backoff,
};
pub use error::{Error, Result};
pub use request::Request;
pub use stream::Delta;

pub(crate) use endpoint::{GateStep, IMMEDIATE_GATE, WAIT_INTERVAL, address, now_ms, run_probe};
pub(crate) use http::{Reply, agent, cancel_calls_on_this_thread, get, post, post_stream};
pub(crate) use stream::{Event, decode, read_event};
