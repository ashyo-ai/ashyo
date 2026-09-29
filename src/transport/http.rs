//! Logs method, URL, status, duration at `debug`, bodies at `trace`; never headers (credentials),
//! and never a secret call's bodies.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use log::{debug, trace};

use ureq::http::Response;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector,
    TcpConnector, Transport,
};
use ureq::{Agent, Body, BodyReader, RequestBuilder};

use super::endpoint::{GATED_CONNECT_TIMEOUT, WAIT_INTERVAL};

pub(crate) enum Reply<T> {
    Ok(T),
    /// The server answered with a 4xx or 5xx status and this body.
    Rejected {
        status: u16,
        body: String,
    },
    TimedOut,
    Failed(String),
    Broken(ureq::Error),
}

thread_local! {
    /// The cancellation of the request whose calls this thread makes, if it makes a request's.
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// A cancelled call's pending read gives up within the wait interval and its next write fails.
pub(crate) fn cancel_calls_on_this_thread(cancel: Arc<AtomicBool>) {
    CANCEL.set(Some(cancel));
}

fn cancellation() -> Option<Arc<AtomicBool>> {
    CANCEL.with_borrow(Clone::clone)
}

fn cancelled_error() -> ureq::Error {
    ureq::Error::Io(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "the request was cancelled",
    ))
}

/// Bounds each socket read: ureq bounds only phases, so a silent stream would hold a read forever.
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

/// A read waits in wait-interval slices on a cancellable thread; a cancelled call writes nothing.
#[derive(Debug)]
struct BoundedReads<T> {
    inner: T,
    bound: Option<Duration>,
}

impl<T: Transport> BoundedReads<T> {
    /// A timed-out slice is no failure until `timeout` passes, then fails as one wait of it would.
    fn await_input_sliced(
        &mut self,
        timeout: NextTimeout,
        cancel: &AtomicBool,
    ) -> Result<bool, ureq::Error> {
        let deadline = timeout
            .not_zero()
            .and_then(|limit| Instant::now().checked_add(*limit));
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_error());
            }
            let slice = deadline.map_or(WAIT_INTERVAL, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(WAIT_INTERVAL)
            });
            if slice.is_zero() {
                return Err(ureq::Error::Timeout(timeout.reason));
            }
            let slice = NextTimeout {
                after: slice.into(),
                reason: timeout.reason,
            };
            match self.inner.await_input(slice) {
                Err(ureq::Error::Timeout(_)) => {}
                result => return result,
            }
        }
    }
}

impl<T: Transport> Transport for BoundedReads<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        if cancellation().is_some_and(|cancel| cancel.load(Ordering::SeqCst)) {
            return Err(cancelled_error());
        }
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
        match cancellation() {
            Some(cancel) => self.await_input_sliced(timeout, &cancel),
            None => self.inner.await_input(timeout),
        }
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// Statuses are answers, not errors; connects time out after 10 s; the read bound sits under TLS.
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

/// The largest body a secret call reads, an OAuth answer among them.
const SECRET_BODY_LIMIT: u64 = 1 << 20;

/// What a request's body is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Json,
    /// `application/x-www-form-urlencoded`, as an OAuth token call posts.
    Form,
}

impl ContentType {
    fn mime(self) -> &'static str {
        match self {
            ContentType::Json => "application/json",
            ContentType::Form => "application/x-www-form-urlencoded",
        }
    }
}

/// Each of `headers`, in order.
fn headers<B>(builder: RequestBuilder<B>, headers: &[(String, String)]) -> RequestBuilder<B> {
    (headers.iter()).fold(builder, |builder, (name, value)| {
        builder.header(name, value)
    })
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

struct Call<'a> {
    method: &'static str,
    url: &'a str,
    start: Instant,
}

impl<'a> Call<'a> {
    fn start(method: &'static str, url: &'a str) -> Call<'a> {
        Call {
            method,
            url,
            start: Instant::now(),
        }
    }

    /// Log the call's answer, or that it got none.
    fn log(&self, status: Option<u16>) {
        let (method, url) = (self.method, self.url);
        let elapsed = self.start.elapsed().as_secs_f64();
        match status {
            Some(status) => debug!("{method} {url} answered {status} in {elapsed:.3} s"),
            None => debug!("{method} {url} got no answer after {elapsed:.3} s"),
        }
    }
}

fn finish<T>(
    call: &Call,
    result: Result<Response<Body>, ureq::Error>,
    read: impl FnOnce(Body) -> Result<T, ureq::Error>,
) -> Reply<T> {
    let response = match result {
        Ok(response) => response,
        Err(error) => {
            call.log(None);
            return classify(error);
        }
    };
    let status = response.status().as_u16();
    call.log(Some(status));
    let mut body = response.into_body();
    if status >= 400 {
        let body = body.read_to_string().unwrap_or_default();
        trace!("{} {} rejected with body: {body}", call.method, call.url);
        return Reply::Rejected { status, body };
    }
    match read(body) {
        Ok(value) => Reply::Ok(value),
        Err(error) => classify(error),
    }
}

fn read_logged(call: &Call, body: Body) -> Result<String, ureq::Error> {
    let body = read_all(body)?;
    trace!("{} {} answered with body: {body}", call.method, call.url);
    Ok(body)
}

fn read_all(body: Body) -> Result<String, ureq::Error> {
    body.into_with_config().limit(u64::MAX).read_to_string()
}

/// Receiving the response and its body each time out after `read_timeout`.
pub(crate) fn get(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
) -> Reply<String> {
    let call = Call::start("GET", url);
    let request = headers(agent.get(url), sent)
        .header("Content-Type", ContentType::Json.mime())
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(&call, request.call(), |body| read_logged(&call, body))
}

/// Receiving the response and its body each time out after `read_timeout`.
pub(crate) fn post(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    (content_type, content): (ContentType, &str),
    read_timeout: Duration,
) -> Reply<String> {
    let call = Call::start("POST", url);
    trace!("POST {url} sends body: {content}");
    let request = headers(agent.post(url), sent)
        .header("Content-Type", content_type.mime())
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(&call, request.send(content), |body| {
        read_logged(&call, body)
    })
}

/// A JSON body; the streamed body times out only per read, after `read_timeout` without data.
pub(crate) fn post_stream(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    content: &str,
    read_timeout: Duration,
) -> Reply<BodyReader<'static>> {
    let call = Call::start("POST", url);
    trace!("POST {url} sends body: {content}");
    let request = headers(agent.post(url), sent)
        .header("Content-Type", ContentType::Json.mime())
        .config()
        .timeout_recv_response(Some(read_timeout))
        .build();
    finish(&call, request.send(content), |body| Ok(body.into_reader()))
}

/// A post whose bodies both ways are secrets, never logged, the answer's bounded at 1 MiB; every
/// status is an answer, each with its body; receiving each times out after `timeout`.
pub(crate) fn post_secret(
    agent: &Agent,
    url: &str,
    (content_type, content): (ContentType, &str),
    timeout: Duration,
) -> Reply<(u16, String)> {
    let call = Call::start("POST", url);
    let request = agent
        .post(url)
        .header("Content-Type", content_type.mime())
        .config()
        .timeout_recv_response(Some(timeout))
        .timeout_recv_body(Some(timeout))
        .build();
    let response = match request.send(content) {
        Ok(response) => response,
        Err(error) => {
            call.log(None);
            return classify(error);
        }
    };
    let status = response.status().as_u16();
    call.log(Some(status));
    let body = response
        .into_body()
        .into_with_config()
        .limit(SECRET_BODY_LIMIT)
        .read_to_string();
    match body {
        Ok(body) => Reply::Ok((status, body)),
        Err(error) => classify(error),
    }
}
