#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ashyo::transport::{self, Error, Response, Stop};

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

enum Step {
    Chunk(String),
    Wait(Gate),
    Reset,
}

struct Playback {
    steps: VecDeque<Step>,
    chunk: VecDeque<u8>,
}

impl Answer {
    fn play(self) -> (u16, Playback) {
        let chunks = |chunks: Vec<String>| chunks.into_iter().map(Step::Chunk);
        let (status, steps): (u16, VecDeque<Step>) = match self {
            Answer::Body(status, body) => (status, VecDeque::from([Step::Chunk(body)])),
            Answer::Events(events) => (200, chunks(events).collect()),
            Answer::Held(events, gate) => (200, chunks(events).chain([Step::Wait(gate)]).collect()),
            Answer::Paused(events, gate, rest) => {
                (200, chunks(events).chain([Step::Wait(gate)]).chain(chunks(rest)).collect())
            }
            Answer::CutOff(events) => (200, chunks(events).chain([Step::Reset]).collect()),
        };
        (status, Playback { steps, chunk: VecDeque::new() })
    }
}

impl Read for Playback {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.chunk.is_empty() {
            match self.steps.pop_front() {
                Some(Step::Chunk(chunk)) => self.chunk.extend(chunk.into_bytes()),
                Some(Step::Wait(gate)) => gate.wait(),
                Some(Step::Reset) => return Err(io::ErrorKind::ConnectionReset.into()),
                None => return Ok(0),
            }
        }
        let taken = buffer.len().min(self.chunk.len());
        for (slot, byte) in buffer.iter_mut().zip(self.chunk.drain(..taken)) {
            *slot = byte;
        }
        Ok(taken)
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

    fn ask(&self, request: &transport::Request) -> transport::Result<(u16, Playback)> {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        let rest = request.url.split_once("://").map_or(request.url.as_str(), |(_, rest)| rest);
        let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let Some(route) = self.found(host) else {
            return Err(Error::EndpointRefused { message: None });
        };
        let answer = (route.handler)(&path, &request.prompt);
        let _ = route.log.send(Request { path, body: request.prompt.clone() });
        Ok(answer.play())
    }
}

impl transport::Network for Routes {
    fn call(&self, request: &transport::Request, _: &Stop) -> transport::Result<Response> {
        let (status, mut playback) = self.ask(request)?;
        let mut body = String::new();
        playback.read_to_string(&mut body).map_err(|error| Error::Transport(error.to_string()))?;
        Ok(Response { status, body })
    }

    fn stream(&self, request: &transport::Request, _: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        let (status, mut playback) = self.ask(request)?;
        if status >= 400 {
            let mut body = String::new();
            let _ = playback.read_to_string(&mut body);
            return Err(Error::RequestFailed { message: String::new(), status, body });
        }
        Ok(Box::new(playback))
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
