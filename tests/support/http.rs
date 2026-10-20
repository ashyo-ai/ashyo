#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::ops::Deref;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::transport::{self, Arrival, Error, Listener, Response, Stop};

const SLICE: Duration = Duration::from_millis(10);

const PATIENCE: Duration = Duration::from_secs(10);

const EPHEMERAL: u16 = 49_152;

pub struct Request {
    pub path: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn bearer(&self) -> Option<String> {
        self.headers.iter().find_map(|(name, value)| {
            name.eq_ignore_ascii_case("authorization").then(|| value.strip_prefix("Bearer ").map(str::to_owned))?
        })
    }
}

pub struct Requests {
    host: String,
    requests: Receiver<Request>,
}

impl Requests {
    pub fn arrived(&self) -> Request {
        let arrived = self.requests.recv_timeout(PATIENCE);
        arrived.unwrap_or_else(|_| panic!("no request reached {} within {} s", self.host, PATIENCE.as_secs()))
    }
}

impl Deref for Requests {
    type Target = Receiver<Request>;

    fn deref(&self) -> &Receiver<Request> {
        &self.requests
    }
}

pub enum Answer {
    Body(u16, String),
    Events(Vec<String>),
    Held(Vec<String>, Gate),
    Paused(Vec<String>, Gate, Vec<String>),
    CutOff(Vec<String>),
}

impl From<(u16, String)> for Answer {
    fn from((status, body): (u16, String)) -> Self {
        Answer::Body(status, body)
    }
}

pub fn events(chunks: Vec<String>) -> Answer {
    Answer::Events(chunks)
}

enum Piece {
    Head(u16),
    Chunk(String),
    Reset,
}

fn play(pieces: &Sender<Piece>, answer: Answer) {
    let send = |chunks: Vec<String>| {
        for chunk in chunks {
            let _ = pieces.send(Piece::Chunk(chunk));
        }
    };
    let status = if let Answer::Body(status, _) = answer { status } else { 200 };
    let _ = pieces.send(Piece::Head(status));
    match answer {
        Answer::Body(_, body) => send(vec![body]),
        Answer::Events(chunks) => send(chunks),
        Answer::Held(chunks, gate) => {
            send(chunks);
            gate.wait();
        }
        Answer::Paused(chunks, gate, rest) => {
            send(chunks);
            gate.wait();
            send(rest);
        }
        Answer::CutOff(chunks) => {
            send(chunks);
            let _ = pieces.send(Piece::Reset);
        }
    }
}

struct Tap {
    pieces: Receiver<Piece>,
    stop: Stop,
    timeout: Duration,
    chunk: VecDeque<u8>,
}

impl Tap {
    fn piece(&self) -> io::Result<Option<Piece>> {
        let deadline = Instant::now().checked_add(self.timeout);
        let mut wait = Duration::ZERO;
        loop {
            match self.pieces.recv_timeout(wait) {
                Ok(piece) => return Ok(Some(piece)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.stop.stopped() {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "the request was cancelled"));
            }
            let left = deadline.map_or(SLICE, |deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            wait = left.min(SLICE);
        }
    }
}

impl Read for Tap {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.chunk.is_empty() {
            match self.piece()? {
                Some(Piece::Chunk(chunk)) => self.chunk.extend(chunk.into_bytes()),
                Some(Piece::Reset) => return Err(io::ErrorKind::ConnectionReset.into()),
                Some(Piece::Head(_)) | None => return Ok(0),
            }
        }
        let taken = buffer.len().min(self.chunk.len());
        for (slot, byte) in buffer.iter_mut().zip(self.chunk.drain(..taken)) {
            *slot = byte;
        }
        Ok(taken)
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
    log: Sender<Request>,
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
        Some(Silent { reply, gate })
    }
}

pub struct Silent {
    reply: Receiver<(u16, String)>,
    gate: Gate,
}

impl Silent {
    pub fn unanswered(&self) -> bool {
        matches!(self.reply.try_recv(), Err(TryRecvError::Empty))
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        self.gate.open();
    }
}

#[derive(Default)]
struct Table {
    routes: Mutex<HashMap<String, Route>>,
    holds: Mutex<HashMap<String, Gate>>,
    listeners: Mutex<HashMap<u16, Callback>>,
    ephemeral: AtomicU16,
    requests: AtomicU64,
    connects: AtomicU64,
}

#[derive(Clone, Default)]
pub struct Routes(Arc<Table>);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Routes {
    fn found(&self, host: &str) -> Option<Route> {
        locked(&self.0.routes).get(host).cloned()
    }

    pub fn route<R: Into<Answer>>(
        &self,
        host: &str,
        handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
    ) -> Requests {
        let (log, requests) = mpsc::channel();
        let handler: Arc<Handler> = Arc::new(move |path, body| handler(path, body).into());
        locked(&self.0.routes).insert(host.to_owned(), Route { handler, log });
        Requests { host: host.to_owned(), requests }
    }

    pub fn hold_probes(&self, host: &str, gate: &Gate) {
        locked(&self.0.holds).insert(host.to_owned(), gate.clone());
    }

    pub fn listening(&self, port: u16) -> Option<Callback> {
        locked(&self.0.listeners).get(&port).cloned()
    }

    pub fn requests(&self) -> u64 {
        self.0.requests.load(Ordering::SeqCst)
    }

    pub fn connects(&self) -> u64 {
        self.0.connects.load(Ordering::SeqCst)
    }

    fn ask(&self, request: &transport::Request, stop: &Stop) -> transport::Result<(u16, Tap)> {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        self.0.connects.fetch_add(1, Ordering::SeqCst);
        let rest = request.url.split_once("://").map_or(request.url.as_str(), |(_, rest)| rest);
        let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let Some(route) = self.found(host) else {
            return Err(Error::Transport(io::Error::from(io::ErrorKind::ConnectionRefused).to_string()));
        };
        let (pieces, answer) = mpsc::channel();
        let asked = Request { path, body: request.prompt.clone(), headers: request.headers.clone() };
        thread::spawn(move || {
            let reply = (route.handler)(&asked.path, &asked.body);
            let _ = route.log.send(asked);
            play(&pieces, reply);
        });
        let tap = Tap { pieces: answer, stop: stop.clone(), timeout: request.read_timeout, chunk: VecDeque::new() };
        match tap.piece().map_err(|error| failure(&error))? {
            Some(Piece::Head(status)) => Ok((status, tap)),
            _ => Err(Error::Transport("the connection closed before an answer".to_owned())),
        }
    }
}

impl transport::Network for Routes {
    fn call(&self, request: &transport::Request, stop: &Stop) -> transport::Result<Response> {
        let (status, mut tap) = self.ask(request, stop)?;
        let mut body = String::new();
        tap.read_to_string(&mut body).map_err(|error| failure(&error))?;
        Ok(Response { status, headers: Vec::new(), body })
    }

    fn stream(&self, request: &transport::Request, stop: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        let (status, mut tap) = self.ask(request, stop)?;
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
        let held = [address, host].into_iter().find_map(|key| locked(&self.0.holds).get(key).cloned());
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
            Some(0) => EPHEMERAL + self.0.ephemeral.fetch_add(1, Ordering::SeqCst),
            Some(&port) => port,
            None => return Err(io::ErrorKind::AddrNotAvailable.into()),
        };
        let queue = Arc::new(Queue(Mutex::new(Some(VecDeque::new()))));
        locked(&self.0.listeners).insert(port, Callback(Arc::clone(&queue)));
        Ok(Box::new(Listening { port, queue }))
    }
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

pub fn received(requests: &Requests) -> Vec<Request> {
    requests.try_iter().collect()
}
