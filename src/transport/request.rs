use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{ContentType, Event, IMMEDIATE_GATE, Result, Stop, decode};
use crate::config::Backend;

pub(crate) type ParseError = Arc<dyn Fn(&Value) -> String + Send + Sync>;

pub(crate) type Decode = Arc<dyn Fn(Option<&str>) -> Result<Event> + Send + Sync>;

#[derive(Clone)]
pub struct Request {
    pub(crate) label: &'static str,
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub(crate) connect_timeout: Duration,
    pub read_timeout: Duration,
    pub prompt: String,
    pub limit: u64,
    pub(crate) parse_error: ParseError,
    pub(crate) decode: Decode,
    pub(crate) stop: Stop,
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
        let read_timeout = Duration::from_secs(backend.read_timeout.unsigned_abs());
        Request {
            label,
            connect_timeout: Duration::from_secs(backend.connect_timeout.unsigned_abs()),
            parse_error: Arc::new(parse_error),
            stop: Stop::cancellable(),
            ..Request::call("POST", url, headers, (ContentType::Json, prompt), read_timeout)
        }
    }

    pub(crate) fn call(
        method: &'static str,
        url: &str,
        mut headers: Vec<(String, String)>,
        (content_type, content): (ContentType, String),
        read_timeout: Duration,
    ) -> Request {
        headers.push(("Content-Type".to_owned(), content_type.mime().to_owned()));
        Request {
            label: "",
            method,
            url: url.to_owned(),
            headers,
            connect_timeout: IMMEDIATE_GATE,
            read_timeout,
            prompt: content,
            limit: u64::MAX,
            parse_error: Arc::new(|_| String::new()),
            decode: Arc::new(decode),
            stop: Stop::never(),
        }
    }

    #[must_use]
    pub fn decoding(self, decode: impl Fn(Option<&str>) -> Result<Event> + Send + Sync + 'static) -> Request {
        Request { decode: Arc::new(decode), ..self }
    }

    pub fn cancel(&self) {
        self.stop.cancel();
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.stopped()
    }
}
