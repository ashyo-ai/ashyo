#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

pub fn unanswering_listener() -> (TcpListener, Vec<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let filling = fill_accept_queue(&listener);
    (listener, filling)
}

pub fn fill_accept_queue(listener: &TcpListener) -> Vec<TcpStream> {
    let address = listener.local_addr().unwrap();
    let mut filling = Vec::new();
    while let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) {
        filling.push(stream);
        assert!(filling.len() < 10_000, "the accept queue never filled");
    }
    filling
}

pub struct Request {
    pub head: String,
    pub path: String,
    pub body: String,
}

pub fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let path = head.split(' ').nth(1)?.to_owned();
    let body = String::from_utf8(body).unwrap();
    Some(Request { head, path, body })
}

pub enum Answer {
    Body(u16, String),
    Events(Vec<(Duration, String)>, Duration),
    Held(Vec<String>, Gate),
    Raw(Box<dyn FnOnce(&mut TcpStream) + Send>),
}

impl From<(u16, String)> for Answer {
    fn from((status, body): (u16, String)) -> Self {
        Answer::Body(status, body)
    }
}

pub fn events(chunks: Vec<String>) -> Answer {
    let chunks = chunks.into_iter().map(|chunk| (Duration::ZERO, chunk));
    Answer::Events(chunks.collect(), Duration::ZERO)
}

pub const EVENTS_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

fn answer(stream: &mut TcpStream, answer: Answer) {
    match answer {
        Answer::Body(status, body) => {
            let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
        Answer::Events(chunks, hold) => {
            let _ = stream.write_all(EVENTS_HEAD.as_bytes());
            for (delay, chunk) in chunks {
                thread::sleep(delay);
                let _ = stream.write_all(chunk.as_bytes());
                let _ = stream.flush();
            }
            thread::sleep(hold);
        }
        Answer::Held(chunks, gate) => {
            let _ = stream.write_all(EVENTS_HEAD.as_bytes());
            for chunk in chunks {
                let _ = stream.write_all(chunk.as_bytes());
                let _ = stream.flush();
            }
            gate.wait();
        }
        Answer::Raw(write) => write(stream),
    }
}

type Handler = dyn Fn(&str, &str) -> Answer + Send + Sync;

fn serve_as<T: Send + 'static, R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
    keep: fn(Request) -> T,
) -> (u16, Receiver<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, requests) = mpsc::channel();
    let handler: Arc<Handler> = Arc::new(move |path, body| handler(path, body).into());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let sender = sender.clone();
            let handler = Arc::clone(&handler);
            thread::spawn(move || {
                if let Some(request) = read_request(&stream) {
                    let reply = handler(&request.path, &request.body);
                    let _ = sender.send(keep(request));
                    answer(&mut stream, reply);
                }
            });
        }
    });
    (port, requests)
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

#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    pub fn pass(&self) -> bool {
        let (open, opened) = &*self.0;
        let open = open.lock().unwrap();
        let (open, _) = opened.wait_timeout_while(open, Duration::from_secs(5), |open| !*open).unwrap();
        *open
    }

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
    waited_out: Arc<AtomicBool>,
}

impl Held {
    pub fn arrived(&self) -> String {
        self.arrivals.recv_timeout(Duration::from_secs(10)).expect("a request arrives")
    }

    pub fn holding(&self) -> bool {
        !self.waited_out.load(Ordering::SeqCst)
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

fn hold(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static, pass: fn(&Gate) -> bool) -> Held {
    let gate = Gate::default();
    let (arrive, arrivals) = mpsc::channel();
    let arrive = Mutex::new(arrive);
    let waited_out = Arc::new(AtomicBool::new(false));
    let (held, flag) = (gate.clone(), Arc::clone(&waited_out));
    let (port, _) = serve(move |path, _| {
        let reply = answer(path);
        let _ = arrive.lock().unwrap().send(path.to_owned());
        if !pass(&held) {
            flag.store(true, Ordering::SeqCst);
        }
        reply
    });
    Held { port, gate, arrivals, waited_out }
}

pub fn serve_held(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Held {
    hold(answer, Gate::pass)
}

pub fn serve_gated(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Held {
    hold(answer, |gate| {
        gate.wait();
        true
    })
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

impl Request {
    pub fn bearer(&self) -> Option<String> {
        self.head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let value = value.trim();
            name.eq_ignore_ascii_case("authorization").then(|| value.strip_prefix("Bearer ").map(str::to_owned))?
        })
    }
}
