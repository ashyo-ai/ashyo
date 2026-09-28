//! A completion request: what a send posts, and whether it was asked to stop.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::config::Backend;

/// A completion request, shared with whoever may cancel it. Its debug form leaves out the API
/// key, so no log entry can show it.
pub struct Request {
    pub(crate) url: String,
    pub(crate) api_key: String,
    /// How long the send's gate waits for the endpoint.
    pub(crate) connect_timeout: Duration,
    /// How long the send waits for the response, and a stream for each event.
    pub(crate) read_timeout: Duration,
    /// The encoded body.
    pub(crate) prompt: String,
    /// The provider's message for a JSON error body.
    pub(crate) parse_error: fn(&Value) -> String,
    /// Set by a cancel; shared with the call's worker threads, whose transport reads it.
    pub(crate) stop: Arc<AtomicBool>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("url", &self.url)
            .field("connect_timeout", &self.connect_timeout)
            .field("read_timeout", &self.read_timeout)
            .field("prompt", &self.prompt)
            .field("stop", &self.stop)
            .finish_non_exhaustive()
    }
}

/// A request is equal only to itself: each is one send, shared with whoever may cancel it.
impl PartialEq for Request {
    fn eq(&self, other: &Request) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Request {
    /// A request posting `prompt` to `url` with `api_key`, bounded by `backend`'s connect and read
    /// timeouts. A JSON error body reads as the message `parse_error` finds in it.
    pub fn new(
        backend: &Backend,
        url: &str,
        api_key: &str,
        prompt: String,
        parse_error: fn(&Value) -> String,
    ) -> Request {
        Request {
            url: url.to_owned(),
            api_key: api_key.to_owned(),
            connect_timeout: Duration::from_secs(backend.connect_timeout.unsigned_abs()),
            read_timeout: Duration::from_secs(backend.read_timeout.unsigned_abs()),
            prompt,
            parse_error,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Ask the request to stop: a gate or wait it is in returns within 100 ms, abandoning the
    /// call, and the call's pending socket read gives up within 100 ms too, closing its
    /// connection; a call still connecting sends nothing once connected.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}
