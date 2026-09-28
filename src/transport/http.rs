//! HTTP calls over `ureq`: the request each call sends, and how its outcome reads. What an
//! outcome does to the endpoint is the caller's to apply. Each call logs its method, URL,
//! status, and duration at `debug`, and its request and response bodies at `trace`; never its
//! headers, which carry the API key.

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

thread_local! {
    /// The cancellation of the request whose calls this thread makes, if it makes a request's.
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Make `cancel` the cancellation of every call this thread makes from now on: once it is set,
/// the call's pending socket read gives up within the wait interval and its next socket write
/// fails, both with a connection-aborted I/O error. ureq performs a call's I/O on the thread
/// that makes it, so a request's worker sets this before it calls ureq, and the shared agent
/// reads it at each read and write, never at connect, since a pooled connection outlives the
/// call that opened it.
pub(crate) fn cancel_calls_on_this_thread(cancel: Arc<AtomicBool>) {
    CANCEL.set(Some(cancel));
}

/// This thread's call cancellation, if it has one.
fn cancellation() -> Option<Arc<AtomicBool>> {
    CANCEL.with_borrow(Clone::clone)
}

fn cancelled_error() -> ureq::Error {
    ureq::Error::Io(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "the request was cancelled",
    ))
}

/// Bounds every socket read of a connection by the receive-response timeout of the request that
/// opened it: ureq bounds only whole phases, and a streamed body has no phase bound, so without
/// this a silent server would hold a read, its thread, and its socket for good. On a thread whose
/// calls are cancellable it also ends a cancelled call's I/O: see
/// [`cancel_calls_on_this_thread`].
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

/// A transport whose every read waits at most `bound`, or less if its phase ends sooner. On a
/// thread whose calls are cancellable, a read waits in slices of at most the wait interval,
/// giving up between them once the call is cancelled, and a cancelled call's write sends
/// nothing.
#[derive(Debug)]
struct BoundedReads<T> {
    inner: T,
    bound: Option<Duration>,
}

impl<T: Transport> BoundedReads<T> {
    /// Wait for input as `timeout` bounds it, in slices of at most the wait interval, failing
    /// between slices once `cancel` is set. A slice timing out is no failure until `timeout`
    /// passes, when it fails as a single wait of `timeout` would.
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

/// A call as its log entries name it: its method and URL, and when it started.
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

/// Read the whole body, logging it.
fn read_logged(call: &Call, body: Body) -> Result<String, ureq::Error> {
    let body = read_all(body)?;
    trace!("{} {} answered with body: {body}", call.method, call.url);
    Ok(body)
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
    let call = Call::start("GET", url);
    let request = headers(agent.get(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(&call, request.call(), |body| read_logged(&call, body))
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
    let call = Call::start("POST", url);
    trace!("POST {url} sends body: {content}");
    let request = headers(agent.post(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout))
        .build();
    finish(&call, request.send(content), |body| {
        read_logged(&call, body)
    })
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
    let call = Call::start("POST", url);
    trace!("POST {url} sends body: {content}");
    let request = headers(agent.post(url), api_key)
        .config()
        .timeout_recv_response(Some(read_timeout))
        .build();
    finish(&call, request.send(content), |body| Ok(body.into_reader()))
}
