#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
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

fn answer(stream: &mut TcpStream, answer: Answer) {
    match answer {
        Answer::Body(status, body) => {
            let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
        Answer::Events(chunks, hold) => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            for (delay, chunk) in chunks {
                thread::sleep(delay);
                let _ = stream.write_all(chunk.as_bytes());
                let _ = stream.flush();
            }
            thread::sleep(hold);
        }
        Answer::Raw(write) => write(stream),
    }
}

type Handler = dyn Fn(&str, &str) -> Answer + Send + Sync;

pub fn serve<R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>) {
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
                if let Some(Request { path, body, .. }) = read_request(&stream) {
                    let reply = handler(&path, &body);
                    let _ = sender.send((path, body));
                    answer(&mut stream, reply);
                }
            });
        }
    });
    (port, requests)
}

pub fn serve_whole<R: Into<Answer>>(
    handler: impl Fn(&str, &str) -> R + Send + Sync + 'static,
) -> (u16, Receiver<Request>) {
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
                    let _ = sender.send(request);
                    answer(&mut stream, reply);
                }
            });
        }
    });
    (port, requests)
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
