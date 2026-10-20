use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use log::warn;
use percent_encoding::percent_decode_str;

use super::oauth::{CALLBACK_PATH, WAIT_INTERVAL};
use super::{Error, Http, Result};
use crate::transport::{Arrival, Listener, Stop};

const LINGER: Duration = Duration::from_secs(1);

const COMPLETE: &str = "Ashyo authentication complete. You may close this tab.";

const FAILED: &str = "Ashyo authentication failed. Return to Ashyo for details.";

const ALREADY_CLAIMED: &str = "Ashyo already received this login's authorization callback; it is completing. You may close \
     this tab.";

const LOGIN_OVER: &str = "Ashyo's login ended before this callback arrived. Start it again from Ashyo's connection \
     settings.";

const LOGIN_FAILED: &str = "Ashyo's login failed before it finished. Return to Ashyo for the reason.";

const STATE_MISMATCH: &str = "OAuth state mismatch";

struct Target {
    path: String,
    query: Vec<(String, String)>,
}

impl Target {
    fn get(&self, key: &str) -> Option<&str> {
        (self.query.iter()).find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }
}

fn decode(text: &str) -> String {
    let text = text.replace('+', " ");
    percent_decode_str(&text).decode_utf8_lossy().into_owned()
}

fn read_target(arrival: &mut dyn Arrival) -> Option<Target> {
    let target = arrival.target()?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query = (query.split('&'))
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect();
    Some(Target { path: path.to_owned(), query })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = (a.iter().zip(b)).fold(0u8, |folded, (x, y)| folded | (x ^ y));
    difference == 0
}

fn same_state(got: Option<&str>, want: &str) -> bool {
    got.is_some_and(|got| constant_time_eq(got.as_bytes(), want.as_bytes()))
}

const UNCLAIMED: u8 = 0;
const BY_CALLBACK: u8 = 1;
const BY_CANCEL: u8 = 2;
const BY_END: u8 = 3;

enum Claimed {
    Code(String, Sender<bool>),
    Failed(Error),
    Cancelled,
}

struct Shared {
    state: String,
    claim: AtomicU8,
    refusal: Mutex<Option<&'static str>>,
    ended: Mutex<Option<Instant>>,
}

impl Shared {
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
        (self.claim).compare_exchange(UNCLAIMED, by, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }
}

fn answer(mut arrival: Box<dyn Arrival>, shared: &Shared, claimed: &Sender<Claimed>) {
    let Some(target) = read_target(&mut *arrival) else {
        return;
    };
    let known = target.path == CALLBACK_PATH || target.path == "/cancel";
    if !known {
        return arrival.reply(404, "Not found");
    }
    if !same_state(target.get("state"), &shared.state) {
        return arrival.reply(400, STATE_MISMATCH);
    }
    let by = if target.path == "/cancel" { BY_CANCEL } else { BY_CALLBACK };
    if !shared.take(by) {
        return arrival.reply(409, shared.refused());
    }
    if by == BY_CANCEL {
        let _ = claimed.send(Claimed::Cancelled);
        return arrival.reply(200, "Login cancelled");
    }
    if let Some(error) = target.get("error").filter(|error| !error.is_empty()) {
        let reason = format!("The authorization failed: {error}.");
        let _ = claimed.send(Claimed::Failed(Error::Oauth(reason)));
        return arrival.reply(400, "Authorization failed");
    }
    let Some(code) = target.get("code").filter(|code| !code.is_empty()) else {
        let reason = "The authorization callback carried no code.".to_owned();
        let _ = claimed.send(Claimed::Failed(Error::Oauth(reason)));
        return arrival.reply(400, "Missing authorization code");
    };
    let (rendered, outcome) = mpsc::channel();
    let _ = claimed.send(Claimed::Code(code.to_owned(), rendered));
    match outcome.recv() {
        Ok(true) => arrival.reply(200, COMPLETE),
        _ => arrival.reply(502, FAILED),
    }
}

pub(super) struct Callback(Box<dyn Listener>);

impl Callback {
    pub(super) fn bind(http: &dyn Http, ports: &[u16]) -> Result<Callback> {
        let listener = (http.listen(ports))
            .map_err(|error| Error::Oauth(format!("Listening for the login's callback failed: {error}")))?;
        Ok(Callback(listener))
    }

    pub(super) fn port(&self) -> u16 {
        self.0.port()
    }

    fn listen(self, shared: &Arc<Shared>, claimed: &Sender<Claimed>) {
        loop {
            let ended = *shared.ended.lock().unwrap_or_else(PoisonError::into_inner);
            if ended.is_some_and(|ended| ended.elapsed() >= LINGER) {
                return;
            }
            let Some(arrival) = self.0.accept() else {
                thread::sleep(WAIT_INTERVAL);
                continue;
            };
            let (shared, claimed) = (Arc::clone(shared), claimed.clone());
            let answering = thread::Builder::new()
                .name("ashyo-login-arrival".to_owned())
                .spawn(move || answer(arrival, &shared, &claimed));
            if let Err(error) = answering {
                warn!("Answering the login's callback failed: {error}");
            }
        }
    }

    pub(super) fn serve(self, stop: &Stop, state: &str, complete: impl FnOnce(&str) -> Result<()>) -> Result<()> {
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
            .spawn(move || self.listen(&listening, &claims))
            .map_err(|error| Error::Oauth(format!("Listening for the login's callback failed: {error}")))?;
        let outcome = loop {
            if stop.stopped() && shared.take(BY_END) {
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
                    break Err(Error::Oauth("The login's callback stopped listening.".to_owned()));
                }
            }
        };
        let refusal = match (&outcome, shared.claim.load(Ordering::SeqCst)) {
            (Ok(()), _) => ALREADY_CLAIMED,
            (Err(_), BY_CALLBACK) => LOGIN_FAILED,
            (Err(_), _) => LOGIN_OVER,
        };
        *shared.refusal.lock().unwrap_or_else(PoisonError::into_inner) = Some(refusal);
        *shared.ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Visit {
        target: Option<String>,
        replies: Sender<(u16, String)>,
    }

    impl Arrival for Visit {
        fn target(&mut self) -> Option<String> {
            self.target.take()
        }

        fn reply(self: Box<Self>, status: u16, text: &str) {
            let _ = self.replies.send((status, text.to_owned()));
        }
    }

    fn login() -> Shared {
        Shared {
            state: "state-1".to_owned(),
            claim: AtomicU8::new(UNCLAIMED),
            refusal: Mutex::new(None),
            ended: Mutex::new(None),
        }
    }

    fn visit(shared: &Shared, claims: &Sender<Claimed>, target: &str) -> (u16, String) {
        let (replies, reply) = mpsc::channel();
        answer(Box::new(Visit { target: Some(target.to_owned()), replies }), shared, claims);
        reply.try_recv().unwrap()
    }

    #[test]
    fn forged_callbacks_are_refused_and_a_cancel_ends_the_login() {
        let (claims, claimed) = mpsc::channel();
        let shared = login();
        let forged = visit(&shared, &claims, "/auth/callback?code=code-1&state=forged");
        assert_eq!(forged, (400, STATE_MISMATCH.to_owned()));
        assert_eq!(visit(&shared, &claims, "/cancel?state=forged").0, 400);
        assert_eq!(visit(&shared, &claims, "/cancel?state=state-1"), (200, "Login cancelled".to_owned()));
        assert!(matches!(claimed.try_recv(), Ok(Claimed::Cancelled)));
        assert!(claimed.try_recv().is_err(), "no code was claimed");
        let declined = visit(&login(), &claims, "/auth/callback?error=access_denied&state=state-1");
        assert_eq!(declined, (400, "Authorization failed".to_owned()));
    }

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
