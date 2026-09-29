use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::config::Backend;

/// Reads the provider's message from a JSON error body.
pub(crate) type ParseError = Box<dyn Fn(&Value) -> String + Send + Sync>;

/// Its debug form leaves out the API key, so no log entry can show it.
pub struct Request {
    pub(crate) url: String,
    pub(crate) api_key: String,
    /// How long the send's gate waits for the endpoint.
    pub(crate) connect_timeout: Duration,
    /// Also bounds a stream's wait for each event.
    pub(crate) read_timeout: Duration,
    pub(crate) prompt: String,
    /// The provider's message for a JSON error body.
    pub(crate) parse_error: ParseError,
    /// Shared with the call's worker threads, whose transport reads it.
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

/// Each request is one send, shared with whoever may cancel it.
impl PartialEq for Request {
    fn eq(&self, other: &Request) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Request {
    /// Bounded by `backend`'s timeouts; a JSON error body reads as the message `parse_error` finds.
    pub fn new(
        backend: &Backend,
        url: &str,
        api_key: &str,
        prompt: String,
        parse_error: impl Fn(&Value) -> String + Send + Sync + 'static,
    ) -> Request {
        Request {
            url: url.to_owned(),
            api_key: api_key.to_owned(),
            connect_timeout: Duration::from_secs(backend.connect_timeout.unsigned_abs()),
            read_timeout: Duration::from_secs(backend.read_timeout.unsigned_abs()),
            prompt,
            parse_error: Box::new(parse_error),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Gates, waits, and socket reads give up within 100 ms; a call still connecting sends nothing.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}
