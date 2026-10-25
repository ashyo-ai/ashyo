use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use ashyo::transport::{self, Arrival, Error, Listener, Network, Request, Response, Stop};
use log::warn;
use ureq::config::Config;
use ureq::http::{self, Uri};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, RustlsConnector, TcpConnector, Transport,
};
use ureq::{Agent, Body, BodyReader, RequestBuilder, Timeout};

const WAIT_INTERVAL: Duration = Duration::from_millis(100);

const HEAD_LIMIT: usize = 8 * 1024;

const HEAD_TIMEOUT: Duration = Duration::from_secs(5);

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

#[derive(Debug, Default)]
struct Resolving(DefaultResolver);

impl Resolver for Resolving {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.0.resolve(uri, config, timeout).map_err(|error| unresolved(error, uri.host().unwrap_or_default()))
    }
}

fn unresolved(error: ureq::Error, host: &str) -> ureq::Error {
    match error {
        ureq::Error::Io(_) | ureq::Error::HostNotFound => {
            ureq::Error::Io(io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve host {host}")))
        }
        error => error,
    }
}

fn agent() -> Agent {
    let config = Agent::config_builder().http_status_as_error(false).proxy(None).build();
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(ReadBound)
            .chain(RustlsConnector::default());
    Agent::with_parts(config, connector, Resolving::default())
}

fn configure<B>(builder: RequestBuilder<B>, request: &Request, body_timeout: Option<Duration>) -> RequestBuilder<B> {
    let builder = (request.headers.iter()).fold(builder, |builder, (name, value)| builder.header(name, value));
    let config = (builder.config().timeout_connect(Some(request.connect_timeout)))
        .timeout_recv_response(Some(request.read_timeout));
    match body_timeout {
        Some(timeout) => config.timeout_recv_body(Some(timeout)).build(),
        None => config.build(),
    }
}

fn classify(error: ureq::Error, request: &Request) -> Error {
    let refused = |message: &str| Error::EndpointRefused { message: Some(message.to_owned()) };
    match error {
        ureq::Error::Timeout(Timeout::Connect) => Error::EndpointUnavailable {
            label: transport::endpoint(&request.url).unwrap_or_else(|_| request.url.clone()),
            seconds: request.connect_timeout.as_secs(),
        },
        ureq::Error::Timeout(_) => Error::Stalled,
        ureq::Error::Io(ref inner) => match inner.kind() {
            io::ErrorKind::TimedOut => Error::Stalled,
            io::ErrorKind::ConnectionRefused => Error::EndpointRefused { message: None },
            io::ErrorKind::NotFound => refused(&inner.to_string()),
            io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => refused("host unreachable"),
            _ => Error::Transport(error.to_string()),
        },
        ureq::Error::ConnectionFailed => Error::Transport(error.to_string()),
        error => Error::Http(Box::new(error)),
    }
}

struct StreamBody {
    reader: BodyReader<'static>,
    stop: Stop,
}

impl Read for StreamBody {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let _cancelling = Cancelling::by(&self.stop);
        self.reader.read(buffer).map_err(|error| {
            let inner = error.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>());
            if inner.is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_))) {
                io::Error::new(io::ErrorKind::TimedOut, error)
            } else {
                error
            }
        })
    }
}

struct Callback {
    families: Vec<TcpListener>,
    port: u16,
}

impl Listener for Callback {
    fn port(&self) -> u16 {
        self.port
    }

    fn accept(&self) -> Option<Box<dyn Arrival>> {
        (self.families.iter()).find_map(|family| match family.accept() {
            Ok((stream, _)) => Some(Box::new(Caller(stream)) as Box<dyn Arrival>),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
            Err(error) => {
                warn!("Accepting the login's callback failed: {error}");
                None
            }
        })
    }
}

struct Caller(TcpStream);

impl Arrival for Caller {
    fn target(&mut self) -> Option<String> {
        let stream = &mut self.0;
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(HEAD_TIMEOUT)).ok()?;
        let mut head = Vec::new();
        let mut buffer = [0; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).ok()?;
            if read == 0 || head.len() + read > HEAD_LIMIT {
                return None;
            }
            head.extend_from_slice(&buffer[..read]);
        }
        let head = String::from_utf8_lossy(&head);
        Some(head.lines().next()?.split(' ').nth(1)?.to_owned())
    }

    fn reply(mut self: Box<Self>, status: u16, text: &str) {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            409 => "Conflict",
            _ => "Bad Gateway",
        };
        let body = format!("{text}\n");
        let answer = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        if let Err(error) = self.0.write_all(answer.as_bytes()) {
            warn!("Answering the login's callback failed: {error}");
        }
    }
}

pub struct Sockets(Agent);

impl Sockets {
    pub fn new() -> Sockets {
        Sockets(agent())
    }

    fn send(&self, request: &Request, body_timeout: Option<Duration>) -> transport::Result<http::Response<Body>> {
        let sent = match request.method {
            "GET" => configure(self.0.get(&request.url), request, body_timeout).call(),
            _ => configure(self.0.post(&request.url), request, body_timeout).send(request.prompt.as_str()),
        };
        sent.map_err(|error| classify(error, request))
    }
}

impl Network for Sockets {
    fn call(&self, request: &Request, stop: &Stop) -> transport::Result<Response> {
        let _cancelling = Cancelling::by(stop);
        let response = self.send(request, Some(request.read_timeout))?;
        let status = response.status().as_u16();
        let headers = (response.headers().iter())
            .map(|(name, value)| (name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let body = response.into_body().into_with_config().limit(request.limit).read_to_string();
        let body =
            if status >= 400 { body.unwrap_or_default() } else { body.map_err(|error| classify(error, request))? };
        Ok(Response { status, headers, body })
    }

    fn stream(&self, request: &Request, stop: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        let _cancelling = Cancelling::by(stop);
        let response = self.send(request, None)?;
        let status = response.status().as_u16();
        let mut body = response.into_body();
        if status >= 400 {
            let body = body.read_to_string().unwrap_or_default();
            return Err(Error::RequestFailed { message: String::new(), status, body });
        }
        Ok(Box::new(StreamBody { reader: body.into_reader(), stop: stop.clone() }))
    }

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>> {
        let mut failures = Vec::new();
        for &port in ports {
            let primary = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(listener) => listener,
                Err(error) => {
                    failures.push(format!("{port}: {error}"));
                    continue;
                }
            };
            let port = primary.local_addr()?.port();
            let mut families = vec![primary];
            families.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok());
            for family in &families {
                family.set_nonblocking(true)?;
            }
            return Ok(Box::new(Callback { families, port }));
        }
        Err(io::Error::other(format!("every port failed: {}", failures.join("; "))))
    }
}

#[cfg(test)]
mod tests {
    use ashyo::config::Backend;

    use super::*;

    fn request() -> Request {
        Request::new(&Backend::default(), "Stub", "http://127.0.0.1:5001/x", Vec::new(), String::new(), |_| {
            String::new()
        })
    }

    fn classified(error: ureq::Error) -> String {
        classify(error, &request()).to_string()
    }

    #[test]
    fn a_connect_timeout_names_the_endpoint_and_its_limit_and_a_receive_timeout_is_a_stall() {
        let connect = classified(ureq::Error::Timeout(Timeout::Connect));
        assert_eq!(connect, "127.0.0.1:5001 did not accept a connection within 30 seconds.");
        assert!(matches!(classify(ureq::Error::Timeout(Timeout::RecvResponse), &request()), Error::Stalled));
    }

    #[test]
    fn a_connect_that_fails_at_once_reads_as_its_cause() {
        let io = |kind: io::ErrorKind| ureq::Error::Io(kind.into());
        let refused = classify(io(io::ErrorKind::ConnectionRefused), &request());
        assert!(matches!(refused, Error::EndpointRefused { message: None }), "{refused:?}");
        for kind in [io::ErrorKind::HostUnreachable, io::ErrorKind::NetworkUnreachable] {
            assert_eq!(classified(io(kind)), "Host unreachable.");
        }
        for failure in [io(io::ErrorKind::Other), ureq::Error::HostNotFound] {
            assert_eq!(classified(unresolved(failure, "example.test")), "Cannot resolve host example.test.");
        }
        assert!(matches!(unresolved(ureq::Error::Timeout(Timeout::Resolve), "example.test"), ureq::Error::Timeout(_)));
    }
}
