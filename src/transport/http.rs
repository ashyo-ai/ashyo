//! HTTP calls over `ureq`: the request each call sends, and how its outcome reads. What an
//! outcome does to the endpoint is the caller's to apply.

use std::io;
use std::time::Duration;

use ureq::http::Response;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector,
    TcpConnector, Transport,
};
use ureq::{Agent, Body, BodyReader, RequestBuilder};

use super::endpoint::GATED_CONNECT_TIMEOUT;

/// The outcome of a call.
pub(crate) enum Reply<T> {
    /// The server answered with a success.
    Ok(T),
    /// The server answered with a 4xx or 5xx status and this body.
    Rejected { status: u16, body: String },
    /// Connecting or receiving hit a timeout.
    TimedOut,
    /// The connection failed.
    Failed(String),
    /// The client failed otherwise.
    Broken(ureq::Error),
}

/// Bounds every socket read of a connection by the receive-response timeout of the request that
/// opened it: ureq bounds only whole phases, and a streamed body has no phase bound, so without
/// this a silent server would hold a read, its thread, and its socket for good.
#[derive(Debug)]
struct ReadBound;

impl<In: Transport> Connector<In> for ReadBound {
    type Out = BoundedReads<In>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let bound = details.config.timeouts().recv_response;
        Ok(chained.map(|inner| BoundedReads { inner, bound }))
    }
}

/// A transport whose every read waits at most `bound`, or less if its phase ends sooner.
#[derive(Debug)]
struct BoundedReads<T> {
    inner: T,
    bound: Option<Duration>,
}

impl<T: Transport> Transport for BoundedReads<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = match self.bound.map(Into::into) {
            Some(bound) if timeout.after > bound => NextTimeout {
                after: bound,
                reason: timeout.reason,
            },
            _ => timeout,
        };
        self.inner.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// The agent every call goes through: a status is an answer rather than an error, a connect
/// times out after 10 s, and each read after the request's read timeout. Its connectors are
/// ureq's default chain for a CONNECT proxy, TCP, and rustls, with the read bound between TCP and
/// TLS.
pub(crate) fn agent() -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(GATED_CONNECT_TIMEOUT))
        .build();
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(ReadBound)
            .chain(RustlsConnector::default());
    Agent::with_parts(config, connector, DefaultResolver::default())
}

/// A JSON content type, and a bearer authorization unless `api_key` is blank.
fn headers<B>(builder: RequestBuilder<B>, api_key: &str) -> RequestBuilder<B> {
    let builder = builder.header("Content-Type", "application/json");
    if api_key.trim().is_empty() {
        builder
    } else {
        builder.header("Authorization", format!("Bearer {api_key}"))
    }
}

fn classify<T>(error: ureq::Error) -> Reply<T> {
    match error {
        ureq::Error::Timeout(_) => Reply::TimedOut,
        ureq::Error::Io(error) if error.kind() == io::ErrorKind::TimedOut => Reply::TimedOut,
        ureq::Error::Io(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            Reply::Failed(error.to_string())
        }
        error => Reply::Broken(error),
    }
}

fn finish<T>(
    result: Result<Response<Body>, ureq::Error>,
    read: impl FnOnce(Body) -> Result<T, ureq::Error>,
) -> Reply<T> {
    let response = match result {
        Ok(response) => response,
        Err(error) => return classify(error),
    };
    let status = response.status().as_u16();
    let mut body = response.into_body();
    if status >= 400 {
        let body = body.read_to_string().unwrap_or_default();
        return Reply::Rejected { status, body };
    }
    match read(body) {
        Ok(value) => Reply::Ok(value),
        Err(error) => classify(error),
    }
}

fn read_all(body: Body) -> Result<String, ureq::Error> {
    body.into_with_config().limit(u64::MAX).read_to_string()
}

/// GET `url`, reading the whole body; receiving the response and its body each time out after
/// `read_timeout`.
pub(crate) fn get(
    agent: &Agent,
    url: &str,
    api_key: &str,
    read_timeout: Duration,
) -> Reply<String> {
    let request = headers(agent.get(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(request.call(), read_all)
}

/// POST `content` to `url`, reading the whole body; receiving the response and its body each
/// time out after `read_timeout`.
pub(crate) fn post(
    agent: &Agent,
    url: &str,
    api_key: &str,
    content: &str,
    read_timeout: Duration,
) -> Reply<String> {
    let request = headers(agent.post(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(request.send(content), read_all)
}

/// POST `content` to `url`, returning the body unread; receiving the response times out after
/// `read_timeout`, and the body, which streams for as long as the server generates, only per
/// read, after `read_timeout` without data.
pub(crate) fn post_stream(
    agent: &Agent,
    url: &str,
    api_key: &str,
    content: &str,
    read_timeout: Duration,
) -> Reply<BodyReader<'static>> {
    let request = headers(agent.post(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .build();
    finish(request.send(content), |body| Ok(body.into_reader()))
}
