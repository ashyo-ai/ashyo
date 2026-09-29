#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::mem;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

/// Bound but never listening and held for the run, so no parallel test takes it; it refuses.
pub fn closed_port() -> u16 {
    let mut address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be(),
        },
        sin_zero: [0; 8],
    };
    let mut length = mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `address` is a valid sockaddr_in of `length` bytes; the socket is never closed.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(socket >= 0);
        assert_eq!(libc::bind(socket, (&raw const address).cast(), length), 0);
        assert_eq!(
            libc::getsockname(socket, (&raw mut address).cast(), &mut length),
            0
        );
    }
    u16::from_be(address.sin_port)
}

pub struct Request {
    /// The request line and headers, through the blank line ending them.
    pub head: String,
    pub path: String,
    pub body: String,
}

/// None if the connection closed first, as a probe's does.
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
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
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
    /// Each chunk written after its delay, then the connection held open for the hold.
    Events(Vec<(Duration, String)>, Duration),
}

impl From<(u16, String)> for Answer {
    fn from((status, body): (u16, String)) -> Self {
        Answer::Body(status, body)
    }
}

/// Written at once, closed after them.
pub fn events(chunks: Vec<String>) -> Answer {
    let chunks = chunks.into_iter().map(|chunk| (Duration::ZERO, chunk));
    Answer::Events(chunks.collect(), Duration::ZERO)
}

fn answer(stream: &mut TcpStream, answer: Answer) {
    match answer {
        Answer::Body(status, body) => {
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
        Answer::Events(chunks, hold) => {
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            for (delay, chunk) in chunks {
                thread::sleep(delay);
                let _ = stream.write_all(chunk.as_bytes());
                let _ = stream.flush();
            }
            thread::sleep(hold);
        }
    }
}

type Handler = dyn Fn(&str, &str) -> Answer + Send + Sync;

/// Answers each request as `handler` does for its path and body, handing each to the test.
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

/// As [`serve`], handing the test each request whole, its head included.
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

impl Request {
    /// The bearer token its `Authorization` header sends, if any.
    pub fn bearer(&self) -> Option<String> {
        self.head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let value = value.trim();
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.strip_prefix("Bearer ").map(str::to_owned))?
        })
    }
}
