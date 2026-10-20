use std::cell::RefCell;
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use log::{debug, trace};
use strum::IntoStaticStr;

use ureq::http::Response;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector, TcpConnector, Transport,
};
use ureq::{Agent, Body, BodyReader, RequestBuilder, Timeout};

use super::Stop;
use super::endpoint::{GATED_CONNECT_TIMEOUT, WAIT_INTERVAL};

pub(crate) enum Reply<T> {
    Ok(T),
    Rejected { status: u16, body: String },
    TimedOut,
    Failed(String),
    Broken(ureq::Error),
}

thread_local! {
    static CANCEL: RefCell<Option<Stop>> = const { RefCell::new(None) };
}

struct Cancelling(Option<Stop>);

impl Cancelling {
    fn by(stop: &Stop) -> Cancelling {
        Cancelling(CANCEL.replace(stop.can_stop().then(|| stop.clone())))
    }
}

impl Drop for Cancelling {
    fn drop(&mut self) {
        CANCEL.set(self.0.take());
    }
}

fn cancellation() -> Option<Stop> {
    CANCEL.with_borrow(Clone::clone)
}

fn cancelled_error() -> ureq::Error {
    ureq::Error::Io(io::Error::new(io::ErrorKind::ConnectionAborted, "the request was cancelled"))
}

#[derive(Debug)]
struct Connecting(Arc<AtomicU64>);

impl<In: Transport> Connector<In> for Connecting {
    type Out = In;

    fn connect(&self, _: &ConnectionDetails, chained: Option<In>) -> Result<Option<In>, ureq::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(chained)
    }
}

#[derive(Debug)]
struct ReadBound;

impl<In: Transport> Connector<In> for ReadBound {
    type Out = BoundedReads<In>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, ureq::Error> {
        let bound = details.config.timeouts().recv_response;
        Ok(chained.map(|inner| BoundedReads { inner, bound }))
    }
}

#[derive(Debug)]
struct BoundedReads<T> {
    inner: T,
    bound: Option<Duration>,
}

impl<T: Transport> BoundedReads<T> {
    fn await_input_sliced(&mut self, timeout: NextTimeout, cancel: &Stop) -> Result<bool, ureq::Error> {
        let deadline = timeout.not_zero().and_then(|limit| Instant::now().checked_add(*limit));
        loop {
            if cancel.stopped() {
                return Err(cancelled_error());
            }
            let slice = deadline.map_or(WAIT_INTERVAL, |deadline| {
                deadline.saturating_duration_since(Instant::now()).min(WAIT_INTERVAL)
            });
            if slice.is_zero() {
                return Err(ureq::Error::Timeout(timeout.reason));
            }
            let slice = NextTimeout { after: slice.into(), reason: timeout.reason };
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
        if cancellation().is_some_and(|cancel| cancel.stopped()) {
            return Err(cancelled_error());
        }
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = match self.bound.map(Into::into) {
            Some(bound) if timeout.after > bound => NextTimeout { after: bound, reason: timeout.reason },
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

pub(crate) fn agent(connects: &Arc<AtomicU64>) -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(GATED_CONNECT_TIMEOUT))
        .proxy(None)
        .build();
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(Connecting(Arc::clone(connects)))
            .chain(TcpConnector::default())
            .chain(ReadBound)
            .chain(RustlsConnector::default());
    Agent::with_parts(config, connector, DefaultResolver::default())
}

const SECRET_BODY_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum ContentType {
    #[strum(serialize = "application/json")]
    Json,
    #[strum(serialize = "application/x-www-form-urlencoded")]
    Form,
}

impl ContentType {
    fn mime(self) -> &'static str {
        self.into()
    }
}

fn configure<B>(
    builder: RequestBuilder<B>,
    sent: &[(String, String)],
    content_type: ContentType,
    response_timeout: Duration,
    body_timeout: Option<Duration>,
) -> RequestBuilder<B> {
    let builder = (sent.iter()).fold(builder, |builder, (name, value)| builder.header(name, value));
    let config =
        builder.header("Content-Type", content_type.mime()).config().timeout_recv_response(Some(response_timeout));
    match body_timeout {
        Some(timeout) => config.timeout_recv_body(Some(timeout)).build(),
        None => config.build(),
    }
}

fn classify<T>(error: ureq::Error) -> Reply<T> {
    match error {
        ureq::Error::Timeout(Timeout::Connect) => Reply::Failed(error.to_string()),
        ureq::Error::Timeout(_) => Reply::TimedOut,
        ureq::Error::Io(ref inner) if inner.kind() == io::ErrorKind::TimedOut => Reply::TimedOut,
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
        Call { method, url, start: Instant::now() }
    }

    fn log(&self, status: Option<u16>) {
        let (method, url) = (self.method, self.url);
        let elapsed = self.start.elapsed().as_secs_f64();
        match status {
            Some(status) => debug!("{method} {url} answered {status} in {elapsed:.3} s"),
            None => debug!("{method} {url} got no answer after {elapsed:.3} s"),
        }
    }
}

fn send<T>(
    method: &'static str,
    url: &str,
    stop: &Stop,
    rejecting: bool,
    request: impl FnOnce() -> Result<Response<Body>, ureq::Error>,
    read: impl FnOnce(&Call, u16, Body) -> Result<T, ureq::Error>,
) -> Reply<T> {
    let _cancelling = Cancelling::by(stop);
    let call = Call::start(method, url);
    let response = match request() {
        Ok(response) => response,
        Err(error) => {
            call.log(None);
            return classify(error);
        }
    };
    let status = response.status().as_u16();
    call.log(Some(status));
    let mut body = response.into_body();
    if rejecting && status >= 400 {
        let body = body.read_to_string().unwrap_or_default();
        trace!("{method} {url} rejected with body: {body}");
        return Reply::Rejected { status, body };
    }
    match read(&call, status, body) {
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

pub(crate) struct StreamBody {
    reader: BodyReader<'static>,
    stop: Stop,
}

impl Read for StreamBody {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let _cancelling = Cancelling::by(&self.stop);
        self.reader.read(buffer)
    }
}

pub(crate) fn get(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = configure(agent.get(url), sent, ContentType::Json, read_timeout, Some(read_timeout));
    send("GET", url, stop, true, || request.call(), |call, _, body| read_logged(call, body))
}

pub(crate) fn post(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    (content_type, content): (ContentType, &str),
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    trace!("POST {url} sends body: {content}");
    let request = configure(agent.post(url), sent, content_type, read_timeout, Some(read_timeout));
    send("POST", url, stop, true, || request.send(content), |call, _, body| read_logged(call, body))
}

pub(crate) fn post_stream(
    agent: &Agent,
    url: &str,
    sent: &[(String, String)],
    content: &str,
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<StreamBody> {
    trace!("POST {url} sends body: {content}");
    let request = configure(agent.post(url), sent, ContentType::Json, read_timeout, None);
    let stream = |_: &Call, _, body: Body| Ok(StreamBody { reader: body.into_reader(), stop: stop.clone() });
    send("POST", url, stop, true, || request.send(content), stream)
}

pub(crate) fn post_secret(
    agent: &Agent,
    url: &str,
    (content_type, content): (ContentType, &str),
    timeout: Duration,
    stop: &Stop,
) -> Reply<(u16, String)> {
    let request = configure(agent.post(url), &[], content_type, timeout, Some(timeout));
    let limited =
        |_: &Call, status, body: Body| Ok((status, body.into_with_config().limit(SECRET_BODY_LIMIT).read_to_string()?));
    send("POST", url, stop, false, || request.send(content), limited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_timeout_is_a_failure_and_a_receive_timeout_a_stall() {
        let connect = classify::<()>(ureq::Error::Timeout(Timeout::Connect));
        assert!(matches!(connect, Reply::Failed(ref message) if message == "timeout: connect"));
        assert!(matches!(classify::<()>(ureq::Error::Timeout(Timeout::RecvResponse)), Reply::TimedOut));
    }
}
