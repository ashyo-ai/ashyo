use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::{Event, Result, decode};
use crate::config::Backend;

/// Reads the provider's message from a JSON error body.
pub(crate) type ParseError = Box<dyn Fn(&Value) -> String + Send + Sync>;

/// Reads one server-sent event's data, none once the stream ended, as the provider streams.
pub(crate) type Decode = Box<dyn Fn(Option<&str>) -> Result<Event> + Send + Sync>;

/// Its debug form leaves out the headers, so no log entry can show a credential.
pub struct Request {
    /// The provider's name, as a rejection without a readable error names it.
    pub(crate) label: &'static str,
    pub(crate) url: String,
    /// Each as its name and value, the credential among them; the content type is the body's.
    pub(crate) headers: Vec<(String, String)>,
    /// How long the send's gate waits for the endpoint.
    pub(crate) connect_timeout: Duration,
    /// Also bounds a stream's wait for each event.
    pub(crate) read_timeout: Duration,
    pub(crate) prompt: String,
    /// The provider's message for a JSON error body.
    pub(crate) parse_error: ParseError,
    /// The provider's reading of each streamed event.
    pub(crate) decode: Decode,
    /// Shared with the call's worker threads, whose transport reads it.
    pub(crate) stop: Arc<AtomicBool>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("label", &self.label)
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
    /// Bounded by `backend`'s timeouts, sending `headers` beside a JSON body; a JSON error body
    /// reads as the message `parse_error` finds, any other as `label` answering its status; the
    /// stream decodes as chat and text completions.
    pub fn new(
        backend: &Backend,
        label: &'static str,
        url: &str,
        headers: Vec<(String, String)>,
        prompt: String,
        parse_error: impl Fn(&Value) -> String + Send + Sync + 'static,
    ) -> Request {
        Request {
            label,
            url: url.to_owned(),
            headers,
            connect_timeout: Duration::from_secs(backend.connect_timeout.unsigned_abs()),
            read_timeout: Duration::from_secs(backend.read_timeout.unsigned_abs()),
            prompt,
            parse_error: Box::new(parse_error),
            decode: Box::new(decode),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The stream decodes as `decode` reads each event.
    pub fn decoding(self, decode: impl Fn(Option<&str>) -> Result<Event> + Send + Sync + 'static) -> Request {
        Request { decode: Box::new(decode), ..self }
    }

    /// The body it sends.
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    /// Gates, waits, and socket reads give up within 100 ms; a call still connecting sends nothing.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}
