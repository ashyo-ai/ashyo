#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::transport::{self, Arrival, Error, Listener, Response, Stop};

const SLICE: Duration = Duration::from_millis(10);

pub struct Request {
    pub head: String,
    pub path: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    fn of(request: &transport::Request, path: &str) -> Request {
        let lines: Vec<String> = (request.headers.iter()).map(|(name, value)| format!("{name}: {value}\r\n")).collect();
        let head = format!("{} {path} HTTP/1.1\r\n{}\r\n", request.method, lines.concat());
        Request { head, path: path.to_owned(), body: request.prompt.clone(), headers: request.headers.clone() }
    }

    pub fn bearer(&self) -> Option<String> {
        self.headers.iter().find_map(|(name, value)| {
            name.eq_ignore_ascii_case("authorization").then(|| value.strip_prefix("Bearer ").map(str::to_owned))?
        })
    }
}

pub enum Answer {
    Body(u16, String),
    Events(Vec<String>),
    Held(Vec<String>, Gate),
    Paused(Vec<String>, Gate, Vec<String>),
    Raw(Box<dyn FnOnce(&mut Wire) + Send>),
}

impl From<(u16, String)> for Answer {
    fn from((status, body): (u16, String)) -> Self {
        Answer::Body(status, body)
    }
}

pub fn events(chunks: Vec<String>) -> Answer {
    Answer::Events(chunks)
}

pub const EVENTS_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

#[derive(Default)]
struct Flow {
    answer: VecDeque<u8>,
    answered: bool,
    hung_up: bool,
}

#[derive(Default)]
struct Pipe {
    flow: Mutex<Flow>,
    changed: Condvar,
}

impl Pipe {
    fn flow(&self) -> MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut Flow)) {
        change(&mut self.flow());
        self.changed.notify_all();
    }

    fn wait<T>(
        &self,
        stop: &Stop,
        timeout: Option<Duration>,
        mut ready: impl FnMut(&mut Flow) -> Option<T>,
    ) -> io::Result<T> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut flow = self.flow();
        loop {
            if let Some(ready) = ready(&mut flow) {
                return Ok(ready);
            }
            if stop.stopped() {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "the request was cancelled"));
            }
            let left = deadline.map_or(SLICE, |deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            flow = self.changed.wait_timeout(flow, left.min(SLICE)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

pub struct Wire {
    pipe: Arc<Pipe>,
    read_timeout: Option<Duration>,
}

impl Wire {
    #[expect(clippy::unnecessary_wraps)]
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.read_timeout = timeout;
        Ok(())
    }
}

impl Write for Wire {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pipe.change(|flow| flow.answer.extend(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Wire {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        let hung_up = self.pipe.wait(&Stop::never(), self.read_timeout, |flow| flow.hung_up.then_some(0));
        hung_up.map_err(|_| io::ErrorKind::WouldBlock.into())
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.pipe.change(|flow| flow.answered = true);
    }
}

struct Tap {
    pipe: Arc<Pipe>,
    stop: Stop,
    timeout: Duration,
    left: Option<usize>,
}

type Head = (u16, Vec<(String, String)>);

impl Tap {
    fn head(&mut self) -> io::Result<Option<Head>> {
        let head = self.pipe.wait(&self.stop, Some(self.timeout), |flow| {
            match flow.answer.make_contiguous().windows(4).position(|window| window == b"\r\n\r\n") {
                Some(end) => Some(Some(flow.answer.drain(..end + 4).collect::<Vec<u8>>())),
                None => flow.answered.then_some(None),
            }
        })?;
        let Some(head) = head else {
            return Ok(None);
        };
        let head = String::from_utf8_lossy(&head);
        let mut lines = head.lines();
        let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|status| status.parse().ok());
        let headers: Vec<(String, String)> = (lines.filter_map(|line| line.split_once(':')))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        self.left = (headers.iter())
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, length)| length.parse().ok());
        Ok(status.map(|status| (status, headers)))
    }
}

impl Read for Tap {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let wanted = self.left.map_or(buffer.len(), |left| left.min(buffer.len()));
        if wanted == 0 {
            return Ok(0);
        }
        let read = self.pipe.wait(&self.stop, Some(self.timeout), |flow| {
            if flow.answer.is_empty() {
                return flow.answered.then_some(0);
            }
            let taken = wanted.min(flow.answer.len());
            for (slot, byte) in buffer.iter_mut().zip(flow.answer.drain(..taken)) {
                *slot = byte;
            }
            Some(taken)
        })?;
        if read == 0 && self.left.is_some() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the answer ended short of its length"));
        }
        if let Some(left) = &mut self.left {
            *left -= read;
        }
        Ok(read)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.pipe.change(|flow| flow.hung_up = true);
    }
}

fn write_chunks(wire: &mut Wire, chunks: Vec<String>) {
    for chunk in chunks {
        let _ = wire.write_all(chunk.as_bytes());
    }
}

fn answer(wire: &mut Wire, answer: Answer) {
    match answer {
        Answer::Body(status, body) => {
            let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = wire.write_all(head.as_bytes());
            let _ = wire.write_all(body.as_bytes());
        }
        Answer::Events(chunks) => {
            let _ = wire.write_all(EVENTS_HEAD.as_bytes());
            write_chunks(wire, chunks);
        }
        Answer::Held(chunks, gate) => {
            let _ = wire.write_all(EVENTS_HEAD.as_bytes());
            write_chunks(wire, chunks);
            gate.wait();
        }
        Answer::Paused(chunks, gate, rest) => {
            let _ = wire.write_all(EVENTS_HEAD.as_bytes());
            write_chunks(wire, chunks);
            gate.wait();
            write_chunks(wire, rest);
        }
        Answer::Raw(write) => write(wire),
    }
}

fn failure(error: &io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut => Error::Stalled,
        _ => Error::Transport(error.to_string()),
    }
}

type Handler = dyn Fn(&str, &str) -> Answer + Send + Sync;

#[derive(Clone)]
struct Route {
    handler: Arc<Handler>,
    log: Arc<dyn Fn(Request) + Send + Sync>,
}

#[derive(Default)]
struct Queue(Mutex<Option<VecDeque<Box<dyn Arrival>>>>);

impl Queue {
    fn arrivals(&self) -> MutexGuard<'_, Option<VecDeque<Box<dyn Arrival>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Listening {
    port: u16,
    queue: Arc<Queue>,
}

impl Listener for Listening {
    fn port(&self) -> u16 {
        self.port
    }

    fn accept(&self) -> Option<Box<dyn Arrival>> {
        self.queue.arrivals().as_mut()?.pop_front()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        let refused = self.queue.arrivals().take();
        drop(refused);
    }
}

struct Visit {
    target: Option<String>,
    hold: Option<Gate>,
    replies: Sender<(u16, String)>,
}

impl Arrival for Visit {
    fn target(&mut self) -> Option<String> {
        if let Some(gate) = &self.hold {
            gate.wait();
        }
        self.target.take()
    }

    fn reply(self: Box<Self>, status: u16, text: &str) {
        let _ = self.replies.send((status, text.to_owned()));
    }
}

#[derive(Clone)]
pub struct Callback(Arc<Queue>);

impl Callback {
    fn arrive(&self, target: Option<&str>, hold: Option<&Gate>) -> Option<Receiver<(u16, String)>> {
        let (replies, reply) = mpsc::channel();
        let visit = Visit { target: target.map(str::to_owned), hold: hold.cloned(), replies };
        self.0.arrivals().as_mut()?.push_back(Box::new(visit));
        Some(reply)
    }

    pub fn get(&self, target: &str) -> Option<(u16, String)> {
        self.arrive(Some(target), None)?.recv().ok()
    }

    pub fn silent(&self) -> Option<Silent> {
        let gate = Gate::default();
        let reply = self.arrive(None, Some(&gate))?;
        Some(Silent { reply, _release: Release(gate) })
    }
}

pub struct Silent {
    reply: Receiver<(u16, String)>,
    _release: Release,
}

impl Silent {
    pub fn unanswered(&self) -> bool {
        matches!(self.reply.try_recv(), Err(TryRecvError::Empty))
    }
}

#[derive(Default)]
struct Table {
    routes: Mutex<HashMap<String, Route>>,
    holds: Mutex<HashMap<String, Gate>>,
    listeners: Mutex<HashMap<u16, Callback>>,
    requests: AtomicU64,
    connects: AtomicU64,
}

#[derive(Clone, Default)]
pub struct Routes(Arc<Table>);

static SHIM: LazyLock<Routes> = LazyLock::new(Routes::default);

static PORTS: AtomicU16 = AtomicU16::new(30_000);

pub fn synthetic_port() -> u16 {
    PORTS.fetch_add(1, Ordering::SeqCst)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Routes {
    fn tables(&self) -> [&Table; 2] {
        [&self.0, &SHIM.0]
    }

    fn found(&self, host: &str) -> Option<Route> {
        self.tables().into_iter().find_map(|table| locked(&table.routes).get(host).cloned())
    }

    fn routed<T: Send + 'static, R: Into<Answer>>(
        &self,
        host: &str,
        handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
        keep: fn(Request) -> T,
    ) -> Receiver<T> {
        let (sender, requests) = mpsc::channel();
        let handler: Arc<Handler> = Arc::new(move |path, body| handler(path, body).into());
        let log = move |request| {
            let _ = sender.send(keep(request));
        };
        locked(&self.0.routes).insert(host.to_owned(), Route { handler, log: Arc::new(log) });
        requests
    }

    pub fn route<R: Into<Answer>>(
        &self,
        host: &str,
        handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
    ) -> Receiver<Request> {
        self.routed(host, handler, |request| request)
    }

    pub fn hold_probes(&self, host: &str, gate: &Gate) {
        locked(&self.0.holds).insert(host.to_owned(), gate.clone());
    }

    pub fn listening(&self, port: u16) -> Option<Callback> {
        self.tables().into_iter().find_map(|table| locked(&table.listeners).get(&port).cloned())
    }

    pub fn requests(&self) -> u64 {
        self.0.requests.load(Ordering::SeqCst)
    }

    pub fn connects(&self) -> u64 {
        self.0.connects.load(Ordering::SeqCst)
    }

    fn ask(&self, request: &transport::Request, stop: &Stop) -> transport::Result<(Head, Tap)> {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        self.0.connects.fetch_add(1, Ordering::SeqCst);
        let rest = request.url.split_once("://").map_or(request.url.as_str(), |(_, rest)| rest);
        let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let Some(route) = self.found(host) else {
            return Err(Error::Transport(io::Error::from(io::ErrorKind::ConnectionRefused).to_string()));
        };
        let pipe = Arc::new(Pipe::default());
        let mut wire = Wire { pipe: Arc::clone(&pipe), read_timeout: None };
        let asked = Request::of(request, &path);
        thread::spawn(move || {
            let reply = (route.handler)(&asked.path, &asked.body);
            (route.log)(asked);
            answer(&mut wire, reply);
        });
        let mut tap = Tap { pipe, stop: stop.clone(), timeout: request.read_timeout, left: None };
        match tap.head().map_err(|error| failure(&error))? {
            Some(head) => Ok((head, tap)),
            None => Err(Error::Transport("the connection closed before an answer".to_owned())),
        }
    }
}

impl transport::Network for Routes {
    fn call(&self, request: &transport::Request, stop: &Stop) -> transport::Result<Response> {
        let ((status, headers), mut tap) = self.ask(request, stop)?;
        let mut body = String::new();
        tap.read_to_string(&mut body).map_err(|error| failure(&error))?;
        Ok(Response { status, headers, body })
    }

    fn stream(&self, request: &transport::Request, stop: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        let ((status, _), mut tap) = self.ask(request, stop)?;
        if status >= 400 {
            let mut body = String::new();
            let _ = tap.read_to_string(&mut body);
            return Err(Error::RequestFailed { message: String::new(), status, body });
        }
        Ok(Box::new(tap))
    }

    fn probe(&self, address: &str, _: Duration) -> io::Result<()> {
        self.0.connects.fetch_add(1, Ordering::SeqCst);
        let host = address.rsplit_once(':').map_or(address, |(host, _)| host);
        let held = self.tables().into_iter().find_map(|table| {
            let holds = locked(&table.holds);
            holds.get(address).or_else(|| holds.get(host)).cloned()
        });
        if let Some(gate) = held {
            gate.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        if [address, host].into_iter().any(|key| self.found(key).is_some()) {
            Ok(())
        } else {
            Err(io::ErrorKind::ConnectionRefused.into())
        }
    }

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>> {
        let port = match ports.first() {
            Some(0) => synthetic_port(),
            Some(&port) => port,
            None => return Err(io::ErrorKind::AddrNotAvailable.into()),
        };
        let queue = Arc::new(Queue(Mutex::new(Some(VecDeque::new()))));
        for table in [&self.0, &SHIM.0] {
            locked(&table.listeners).insert(port, Callback(Arc::clone(&queue)));
        }
        Ok(Box::new(Listening { port, queue }))
    }
}

pub fn listening(port: u16) -> Option<Callback> {
    SHIM.listening(port)
}

fn serve_as<T: Send + 'static, R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
    keep: fn(Request) -> T,
) -> (u16, Receiver<T>) {
    let port = synthetic_port();
    (port, SHIM.routed(&format!("127.0.0.1:{port}"), handler, keep))
}

pub fn serve<R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>) {
    serve_as(handler, |request| (request.path, request.body))
}

pub fn serve_whole<R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
) -> (u16, Receiver<Request>) {
    serve_as(handler, |request| request)
}

pub struct Unanswering(u16);

impl Unanswering {
    #[expect(clippy::unnecessary_wraps)]
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, self.0)))
    }
}

pub fn unanswering_listener() -> (Unanswering, Release) {
    let (port, gate) = (synthetic_port(), Gate::default());
    SHIM.hold_probes(&format!("127.0.0.1:{port}"), &gate);
    (Unanswering(port), Release(gate))
}

#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    pub fn wait(&self) {
        let (open, opened) = &*self.0;
        drop(opened.wait_while(open.lock().unwrap(), |open| !*open).unwrap());
    }

    pub fn open(&self) {
        let (open, opened) = &*self.0;
        *open.lock().unwrap() = true;
        opened.notify_all();
    }
}

pub struct Held {
    pub port: u16,
    gate: Gate,
    arrivals: Receiver<String>,
}

impl Held {
    pub fn arrived(&self) -> String {
        self.arrivals.recv_timeout(Duration::from_secs(10)).expect("a request arrives")
    }

    pub fn release(&self) {
        self.gate.open();
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.gate.open();
    }
}

pub fn serve_gated(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Held {
    let gate = Gate::default();
    let (arrive, arrivals) = mpsc::channel();
    let arrive = Mutex::new(arrive);
    let held = gate.clone();
    let (port, _) = serve(move |path, _| {
        let reply = answer(path);
        let _ = arrive.lock().unwrap().send(path.to_owned());
        held.wait();
        reply
    });
    Held { port, gate, arrivals }
}

pub struct Release(Gate);

impl Release {
    pub fn release(&self) {
        self.0.open();
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        self.0.open();
    }
}

pub fn serve_released<R: Into<Answer>>(
    handler: impl Fn(&str, &str, &Gate) -> R + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>, Release) {
    let gate = Gate::default();
    let held = gate.clone();
    let (port, requests) = serve(move |path, body| {
        if path == "/api/extra/abort" {
            held.open();
        }
        handler(path, body, &held)
    });
    (port, requests, Release(gate))
}

pub fn received<T>(requests: &Receiver<T>) -> Vec<T> {
    requests.try_iter().collect()
}
