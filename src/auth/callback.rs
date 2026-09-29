//! The browser login's loopback callback, a server on std's `TcpListener`: each connection hand-parsed
//! on its own thread, the first arrival bearing the login's state claiming it, the rest refused.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use log::warn;
use percent_encoding::percent_decode_str;

use super::oauth::{CALLBACK_PATH, WAIT_INTERVAL};
use super::{Error, Result};

/// How long the listener stays up after the login ends, to refuse a late arrival rather than
/// drop it; short, since it also holds the port a retried login rebinds.
const LINGER: Duration = Duration::from_secs(1);

/// The longest request head read.
const HEAD_LIMIT: usize = 8 * 1024;

/// How long a connection may take to send its request.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);

const COMPLETE: &str = "Ashyo authentication complete. You may close this tab.";

const FAILED: &str = "Ashyo authentication failed. Return to Ashyo for details.";

const ALREADY_CLAIMED: &str = "Ashyo already received this login's authorization callback; it is completing. You may close \
     this tab.";

const LOGIN_OVER: &str = "Ashyo's login ended before this callback arrived. Start it again from Ashyo's connection \
     settings.";

const LOGIN_FAILED: &str =
    "Ashyo's login failed before it finished. Return to Ashyo for the reason.";

const STATE_MISMATCH: &str = "OAuth state mismatch";

/// One request's path and query.
struct Arrival {
    path: String,
    query: Vec<(String, String)>,
}

impl Arrival {
    fn get(&self, key: &str) -> Option<&str> {
        (self.query.iter())
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

fn decode(text: &str) -> String {
    let text = text.replace('+', " ");
    percent_decode_str(&text).decode_utf8_lossy().into_owned()
}

/// The request line's target, from a head read whole; none for anything else.
fn read_arrival(stream: &mut TcpStream) -> Option<Arrival> {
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
    let target = head.lines().next()?.split(' ').nth(1)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = (query.split('&'))
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect();
    Some(Arrival {
        path: path.to_owned(),
        query,
    })
}

/// Plain text, the connection closed after it.
fn respond(stream: &mut TcpStream, status: u16, text: &str) {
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
    if let Err(error) = stream.write_all(answer.as_bytes()) {
        warn!("Answering the login's callback failed: {error}");
    }
}

/// Whether `a` and `b` are equal, in time independent of where they differ: unequal lengths are
/// refused first, then the XOR of every byte pair is folded into one accumulator before deciding.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = (a.iter().zip(b)).fold(0u8, |folded, (x, y)| folded | (x ^ y));
    difference == 0
}

/// Constant time, as both endpoints are URLs any page loaded meanwhile can fetch and time.
fn same_state(got: Option<&str>, want: &str) -> bool {
    got.is_some_and(|got| constant_time_eq(got.as_bytes(), want.as_bytes()))
}

/// Who took the login: nobody yet, a callback (a login completing or failed), a `/cancel`, or the
/// login's own end (stopped) before either.
const UNCLAIMED: u8 = 0;
const BY_CALLBACK: u8 = 1;
const BY_CANCEL: u8 = 2;
const BY_END: u8 = 3;

/// What the claiming arrival hands the login.
enum Claimed {
    /// The code to exchange, and where to say whether the exchange succeeded, for the page.
    Code(String, Sender<bool>),
    Failed(Error),
    Cancelled,
}

/// What every connection's thread reads and the login decides.
struct Shared {
    state: String,
    claim: AtomicU8,
    /// The late arrivals' answer, set once the login has an outcome.
    refusal: Mutex<Option<&'static str>>,
    /// When the login ended, a second before the listener closes.
    ended: Mutex<Option<Instant>>,
}

impl Shared {
    /// The claim's, or its absence's, answer to an arrival that lost the login.
    fn refused(&self) -> &'static str {
        if let Some(refusal) = *self.refusal.lock().unwrap_or_else(PoisonError::into_inner) {
            return refusal;
        }
        match self.claim.load(Ordering::SeqCst) {
            BY_CALLBACK => ALREADY_CLAIMED,
            _ => LOGIN_OVER,
        }
    }

    fn take(&self, by: u8) -> bool {
        (self.claim)
            .compare_exchange(UNCLAIMED, by, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// One connection, on its own thread: a silent one holds up nothing else.
fn answer(mut stream: TcpStream, shared: &Shared, claimed: &Sender<Claimed>) {
    let Some(arrival) = read_arrival(&mut stream) else {
        return;
    };
    let known = arrival.path == CALLBACK_PATH || arrival.path == "/cancel";
    if !known {
        return respond(&mut stream, 404, "Not found");
    }
    if !same_state(arrival.get("state"), &shared.state) {
        return respond(&mut stream, 400, STATE_MISMATCH);
    }
    let by = if arrival.path == "/cancel" {
        BY_CANCEL
    } else {
        BY_CALLBACK
    };
    if !shared.take(by) {
        return respond(&mut stream, 409, shared.refused());
    }
    if by == BY_CANCEL {
        let _ = claimed.send(Claimed::Cancelled);
        return respond(&mut stream, 200, "Login cancelled");
    }
    if let Some(error) = arrival.get("error").filter(|error| !error.is_empty()) {
        let reason = format!("The authorization failed: {error}.");
        let _ = claimed.send(Claimed::Failed(Error::Oauth(reason)));
        return respond(&mut stream, 400, "Authorization failed");
    }
    let Some(code) = arrival.get("code").filter(|code| !code.is_empty()) else {
        let reason = "The authorization callback carried no code.".to_owned();
        let _ = claimed.send(Claimed::Failed(Error::Oauth(reason)));
        return respond(&mut stream, 400, "Missing authorization code");
    };
    let (rendered, outcome) = mpsc::channel();
    let _ = claimed.send(Claimed::Code(code.to_owned(), rendered));
    match outcome.recv() {
        Ok(true) => respond(&mut stream, 200, COMPLETE),
        _ => respond(&mut stream, 502, FAILED),
    }
}

/// The listeners of one port, IPv4's and, when it binds, IPv6's: the redirect names
/// `localhost`, which a dual-stack machine resolves to `::1` first.
pub(super) struct Callback {
    families: Vec<TcpListener>,
    port: u16,
}

impl Callback {
    /// On the first of `ports` that binds on `127.0.0.1`, `::1` added on it when it binds.
    pub(super) fn bind(ports: &[u16]) -> Result<Callback> {
        let mut failures = Vec::new();
        for &port in ports {
            let primary = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(listener) => listener,
                Err(error) => {
                    failures.push(format!("{port}: {error}"));
                    continue;
                }
            };
            let bound = |error: io::Error| {
                Error::Oauth(format!(
                    "Listening for the login's callback failed: {error}"
                ))
            };
            let port = primary.local_addr().map_err(bound)?.port();
            let mut families = vec![primary];
            families.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok());
            for family in &families {
                family.set_nonblocking(true).map_err(bound)?;
            }
            return Ok(Callback { families, port });
        }
        Err(Error::Oauth(format!(
            "Listening for the login's callback failed on every port: {}.",
            failures.join("; ")
        )))
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    /// A connection waiting on any family, without waiting.
    fn accept(&self) -> Option<TcpStream> {
        (self.families.iter()).find_map(|family| match family.accept() {
            Ok((stream, _)) => Some(stream),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
            Err(error) => {
                warn!("Accepting the login's callback failed: {error}");
                None
            }
        })
    }

    /// Accepts every 100 ms until a second after the login ended, each connection answered on
    /// its own thread.
    fn listen(self, shared: Arc<Shared>, claimed: Sender<Claimed>) {
        loop {
            let ended = *shared.ended.lock().unwrap_or_else(PoisonError::into_inner);
            if ended.is_some_and(|ended| ended.elapsed() >= LINGER) {
                return;
            }
            let Some(stream) = self.accept() else {
                thread::sleep(WAIT_INTERVAL);
                continue;
            };
            let (shared, claimed) = (Arc::clone(&shared), claimed.clone());
            let answering = thread::Builder::new()
                .name("ashyo-login-arrival".to_owned())
                .spawn(move || answer(stream, &shared, &claimed));
            if let Err(error) = answering {
                warn!("Answering the login's callback failed: {error}");
            }
        }
    }

    /// Listens on its own thread until an arrival bearing `state` claims the login:
    /// `/auth/callback` with its code, which `complete` exchanges here, or its error; `/cancel`.
    /// Waits looking at `stop` every 100 ms. The claiming page is told the outcome; later
    /// arrivals are refused 409 at once, the exchange running or not, and the listener closes a
    /// second after the outcome.
    pub(super) fn serve(
        self,
        stop: &AtomicBool,
        state: &str,
        complete: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        let shared = Arc::new(Shared {
            state: state.to_owned(),
            claim: AtomicU8::new(UNCLAIMED),
            refusal: Mutex::new(None),
            ended: Mutex::new(None),
        });
        let (claims, claimed) = mpsc::channel();
        let listening = Arc::clone(&shared);
        thread::Builder::new()
            .name("ashyo-login-callback".to_owned())
            .spawn(move || self.listen(listening, claims))
            .map_err(|error| {
                Error::Oauth(format!(
                    "Listening for the login's callback failed: {error}"
                ))
            })?;
        let outcome = loop {
            if stop.load(Ordering::SeqCst) && shared.take(BY_END) {
                break Err(Error::Cancelled);
            }
            match claimed.recv_timeout(WAIT_INTERVAL) {
                Ok(Claimed::Cancelled) => break Err(Error::Cancelled),
                Ok(Claimed::Failed(error)) => break Err(error),
                Ok(Claimed::Code(code, rendered)) => {
                    let outcome = complete(&code);
                    let _ = rendered.send(outcome.is_ok());
                    break outcome;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(Error::Oauth(
                        "The login's callback stopped listening.".to_owned(),
                    ));
                }
            }
        };
        let refusal = match (&outcome, shared.claim.load(Ordering::SeqCst)) {
            (Ok(()), _) => ALREADY_CLAIMED,
            (Err(_), BY_CALLBACK) => LOGIN_FAILED,
            (Err(_), _) => LOGIN_OVER,
        };
        *shared
            .refusal
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(refusal);
        *shared.ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_equal_bytes_compare_equal() {
        assert!(constant_time_eq(b"state-1", b"state-1"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"state-1", b"state-2"));
        assert!(!constant_time_eq(b"xtate-1", b"state-1"));
        assert!(!constant_time_eq(b"state", b"state-1"));
        assert!(!constant_time_eq(b"state-1", b"state"));
        assert!(same_state(Some("abc"), "abc"));
        assert!(!same_state(None, "abc"));
        assert!(!same_state(Some(""), "abc"));
    }
}
