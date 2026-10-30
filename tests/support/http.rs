#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::transport::{self, Error, Response, Stop};

const SLICE: Duration = Duration::from_millis(10);

const PATIENCE: Duration = Duration::from_secs(10);

pub struct Request {
    pub path: String,
    pub body: String,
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
struct Table {
    routes: Mutex<HashMap<String, Route>>,
    requests: AtomicU64,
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

    pub fn requests(&self) -> u64 {
        self.0.requests.load(Ordering::SeqCst)
    }

    fn ask(&self, request: &transport::Request, stop: &Stop) -> transport::Result<(u16, Tap)> {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        let rest = request.url.split_once("://").map_or(request.url.as_str(), |(_, rest)| rest);
        let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let Some(route) = self.found(host) else {
            return Err(Error::EndpointRefused { message: None });
        };
        let (pieces, answer) = mpsc::channel();
        let asked = Request { path, body: request.prompt.clone() };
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
        Ok(Response { status, body })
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
}

pub struct Offline;

impl transport::Network for Offline {
    fn call(&self, _: &transport::Request, _: &Stop) -> transport::Result<Response> {
        Err(Error::EndpointRefused { message: None })
    }

    fn stream(&self, _: &transport::Request, _: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        Err(Error::EndpointRefused { message: None })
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
