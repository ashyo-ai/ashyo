use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use http::Uri;
use serde_json::Value;

use super::{ContentType, Error, Event, Result, Stop, decode};
use crate::config::Backend;

pub(crate) const CALL_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) type ParseError = Arc<dyn Fn(&Value) -> String + Send + Sync>;

pub(crate) type Decode = Arc<dyn Fn(Option<&str>) -> Result<Event> + Send + Sync>;

#[derive(Clone)]
pub struct Request {
    pub(crate) label: &'static str,
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub connect_timeout: Duration,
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
            connect_timeout: CALL_CONNECT_TIMEOUT,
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

pub fn endpoint(url: &str) -> Result<String> {
    let invalid = || Error::InvalidUrl(url.to_owned());
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let host = uri.host().filter(|host| !host.is_empty()).ok_or_else(invalid)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = match (uri.port_u16(), uri.scheme_str()) {
        (Some(port), _) => port,
        (None, Some("http")) => 80,
        (None, Some("https")) => 443,
        _ => return Err(invalid()),
    };
    Ok(format!("{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generation_connects_within_the_configured_timeout_and_a_call_within_three_seconds() {
        let backend = Backend { connect_timeout: 12, ..Backend::default() };
        let generation =
            Request::new(&backend, "Stub", "http://stub.test/x", Vec::new(), String::new(), |_| String::new());
        assert_eq!(generation.connect_timeout, Duration::from_secs(12));
        let call =
            Request::call("GET", "http://stub.test/x", Vec::new(), (ContentType::Json, String::new()), Duration::MAX);
        assert_eq!(call.connect_timeout, Duration::from_secs(3));
    }

    #[test]
    fn an_endpoint_is_its_host_and_port_with_the_scheme_s_default() {
        assert_eq!(endpoint("http://127.0.0.1:5001/api").unwrap(), "127.0.0.1:5001");
        assert_eq!(endpoint("https://stub.test/v1").unwrap(), "stub.test:443");
        assert_eq!(endpoint("http://[::1]/x").unwrap(), "::1:80");
    }
}
