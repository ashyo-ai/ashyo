use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::{Event, Result, decode};
use crate::config::Backend;

pub(crate) type ParseError = Box<dyn Fn(&Value) -> String + Send + Sync>;

pub(crate) type Decode = Box<dyn Fn(Option<&str>) -> Result<Event> + Send + Sync>;

pub struct Request {
    pub(crate) label: &'static str,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) connect_timeout: Duration,
    pub(crate) read_timeout: Duration,
    pub(crate) prompt: String,
    pub(crate) parse_error: ParseError,
    pub(crate) decode: Decode,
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

impl PartialEq for Request {
    fn eq(&self, other: &Request) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Request {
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

    pub fn decoding(self, decode: impl Fn(Option<&str>) -> Result<Event> + Send + Sync + 'static) -> Request {
        Request { decode: Box::new(decode), ..self }
    }

    pub fn with_read_timeout(self, read_timeout: Duration) -> Request {
        Request { read_timeout, ..self }
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}
