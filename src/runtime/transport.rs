//! The transport's calls: the endpoint table behind the runtime's lock, each endpoint's
//! supervisor, the gate every call claims its endpoint through, and the calls themselves.
//!
//! A stall is logged at `warn`, with the read error behind it and its sources when there is one;
//! each stream event and delta at `trace`. An error a call returns is its caller's to report.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{trace, warn};
use serde_json::Value;
use ureq::BodyReader;

use crate::transport::{
    self, Delta, Endpoint, Error, Event, GateStep, IMMEDIATE_GATE, Reply, Request, Result,
    TransportStatus, WAIT_INTERVAL, now_ms,
};

use crate::report::Chain;

use super::{Runtime, State};

/// An endpoint and the channel ordering its supervisor to run a probe.
struct Entry {
    id: u64,
    endpoint: Endpoint,
    orders: Sender<u64>,
}

impl Entry {
    fn order(&self, token: Option<u64>) {
        if let Some(token) = token {
            let _ = self.orders.send(token);
        }
    }
}

/// Every endpoint, keyed by host and port.
#[derive(Default)]
pub(super) struct Endpoints {
    entries: HashMap<(String, u16), Entry>,
    /// The id the next endpoint gets; never reused, so a call or probe outliving a teardown
    /// never touches the endpoint that replaced its own.
    next_id: u64,
}

impl Endpoints {
    /// The endpoint for `host` and `port`, created with its supervisor if there is none.
    fn ensure(&mut self, state: Weak<State>, host: &str, port: u16) -> &mut Entry {
        let id = &mut self.next_id;
        self.entries
            .entry((host.to_owned(), port))
            .or_insert_with(|| {
                *id += 1;
                let (orders, received) = mpsc::channel();
                let endpoint = Endpoint::new(host, port);
                let key = (host.to_owned(), port, *id);
                thread::Builder::new()
                    .name(format!("ashyo-endpoint {}", endpoint.label()))
                    .spawn(move || supervise(state, key, received))
                    .expect("the OS starts a thread");
                Entry {
                    id: *id,
                    endpoint,
                    orders,
                }
            })
    }

    /// The claimed endpoint, unless it was retired.
    fn claimed(&mut self, claim: &Claim) -> Option<&mut Entry> {
        self.entries
            .get_mut(&(claim.host.clone(), claim.port))
            .filter(|entry| entry.id == claim.id)
    }

    /// Retire every endpoint: dropping each order channel ends its supervisor after any probe
    /// it is running.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// An endpoint's supervisor: run each ordered probe off the lock, then apply its verdict to the
/// endpoint if it still exists, until the endpoint is retired or the runtime is gone.
fn supervise(state: Weak<State>, (host, port, id): (String, u16, u64), orders: Receiver<u64>) {
    while let Ok(token) = orders.recv() {
        let verdict = transport::run_probe(&host, port);
        let Some(state) = state.upgrade() else {
            return;
        };
        let mut shared = state.lock();
        let entry = shared
            .endpoints
            .entries
            .get_mut(&(host.clone(), port))
            .filter(|entry| entry.id == id);
        if let Some(entry) = entry {
            entry.endpoint.report_probe_result(token, verdict, now_ms());
        }
        drop(shared);
        state.endpoint_changed.notify_all();
    }
}

/// An endpoint a call claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    host: String,
    port: u16,
    id: u64,
    label: String,
}

impl Claim {
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// How long a gate waits for its endpoint.
#[derive(Debug, Clone, Copy)]
pub enum Gate<'a> {
    /// A metadata call's gate: up to 3 s, failing as refused if the endpoint is refused then.
    Immediate,
    /// A send's gate: up to the duration, stopping early once the flag is set.
    Wait(Duration, &'a AtomicBool),
}

/// A sent request's response, its body unread; dropping it closes the connection.
pub struct Response {
    body: BodyReader<'static>,
    claim: Claim,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("claim", &self.claim)
            .finish_non_exhaustive()
    }
}

/// A request's call running on its own thread, handing its results back over a channel.
/// Dropping it abandons the thread, which ends once its pending I/O returns and it finds no one
/// listening: within the wait interval once the request is cancelled, since the thread's calls
/// watch the request's cancellation.
struct Worker<T> {
    results: Receiver<T>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Worker<T> {
    fn start(
        name: &str,
        request: &Request,
        work: impl FnOnce(Sender<T>) + Send + 'static,
    ) -> Worker<T> {
        let (sender, results) = mpsc::channel();
        let cancel = Arc::clone(&request.stop);
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                transport::cancel_calls_on_this_thread(cancel);
                work(sender);
            })
            .expect("the OS starts a thread");
        Worker {
            results,
            thread: Some(thread),
        }
    }
}

/// Whether reading a body failed because a read waited out its bound: the server sent nothing
/// for the read timeout, as when the wait for the next event gives up.
fn timed_out(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
        || error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>())
            .is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)))
}

/// The error message of a rejected send: the provider's message from a JSON body, the body
/// itself if it is not JSON, or empty.
fn error_message(body: &str, parse_error: fn(&Value) -> String) -> String {
    if body.is_empty() {
        return String::new();
    }
    match serde_json::from_str(body) {
        Ok(json) => parse_error(&json),
        Err(_) => body.to_owned(),
    }
}

impl Runtime {
    /// Claim the endpoint of `url` through `gate`: pass once it connected within the last 10 s,
    /// probing it as needed; fail at once if a probe refused it within 10 s before the gate
    /// started, and at the deadline if it never connected, or as at the deadline once
    /// [`Runtime::stop`] retires it. None if the gate was cancelled.
    pub fn claim_endpoint(&self, url: &str, gate: Gate) -> Result<Option<Claim>> {
        let (host, port) = transport::address(url)?;
        let (wait, cancel, hard_fail_only) = match gate {
            Gate::Immediate => (IMMEDIATE_GATE, None, true),
            Gate::Wait(wait, cancel) => (wait, Some(cancel), false),
        };
        let seconds = wait.as_secs();
        let mut shared = self.lock();
        let start = now_ms();
        let entry = shared.endpoints.ensure(self.weak_state(), &host, port);
        entry.endpoint.touch(start);
        let claim = Claim {
            host,
            port,
            id: entry.id,
            label: entry.endpoint.label().to_owned(),
        };
        let mut last = entry.endpoint.clone();
        loop {
            let now = now_ms();
            let cancelled = cancel.is_some_and(|stop| stop.load(Ordering::SeqCst));
            let Some(entry) = shared.endpoints.claimed(&claim) else {
                return Err(last.deadline_error(seconds, hard_fail_only));
            };
            match entry
                .endpoint
                .gate_step(now, start, seconds, hard_fail_only, cancelled)
            {
                GateStep::Pass => return Ok(Some(claim)),
                GateStep::Stopped => return Ok(None),
                GateStep::Fail(error) => return Err(error),
                GateStep::Wait(token) => entry.order(token),
            }
            last = entry.endpoint.clone();
            shared = self
                .state
                .endpoint_changed
                .wait_timeout(shared, WAIT_INTERVAL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Every endpoint's report, sorted by label, and the time they were taken. An endpoint
    /// neither connected nor probing, and used within the last 10 minutes, is probed once its
    /// backoff has passed.
    pub fn transport_status(&self) -> TransportStatus {
        let now = now_ms();
        let mut shared = self.lock();
        let mut endpoints: Vec<_> = shared
            .endpoints
            .entries
            .values_mut()
            .map(|entry| {
                let token = entry.endpoint.poll(now);
                entry.order(token);
                entry.endpoint.report()
            })
            .collect();
        endpoints.sort_by(|a, b| a.label.cmp(&b.label));
        TransportStatus { now, endpoints }
    }

    /// GET `url` with `api_key` once its endpoint passes the immediate gate, returning the body.
    /// A rejection fails with `error_message` and the status.
    pub fn http_get(&self, url: &str, api_key: &str, error_message: &str) -> Result<String> {
        let read_timeout = self.read_timeout();
        let claim = self.claim_immediate(url)?;
        let reply = transport::get(&self.agent, url, api_key, read_timeout);
        self.settle(&claim, reply, |_| error_message.to_owned())
    }

    /// POST `content` to `url` with `api_key` once its endpoint passes the immediate gate,
    /// returning the body. A rejection fails with `error_message` and the status.
    pub fn http_post(
        &self,
        url: &str,
        api_key: &str,
        content: &str,
        error_message: &str,
    ) -> Result<String> {
        let read_timeout = self.read_timeout();
        let claim = self.claim_immediate(url)?;
        let reply = transport::post(&self.agent, url, api_key, content, read_timeout);
        self.settle(&claim, reply, |_| error_message.to_owned())
    }

    /// Send `request` once its endpoint passes a gate of the connect timeout, on a thread of its
    /// own, returning the response once it arrives. None if the request was cancelled first. A
    /// response that takes longer than the read timeout abandons the call and marks the endpoint
    /// stalled.
    pub fn send_request(&self, request: &Request) -> Result<Option<Response>> {
        let gate = Gate::Wait(request.connect_timeout, &request.stop);
        let Some(claim) = self.claim_endpoint(&request.url, gate)? else {
            return Ok(None);
        };
        let agent = self.agent.clone();
        let url = request.url.clone();
        let api_key = request.api_key.clone();
        let prompt = request.prompt.clone();
        let read_timeout = request.read_timeout;
        let mut worker = Worker::start("ashyo-request", request, move |results| {
            let reply = transport::post_stream(&agent, &url, &api_key, &prompt, read_timeout);
            let _ = results.send(reply);
        });
        let Some(reply) = self.wait_for_worker(&mut worker, request, &claim)? else {
            return Ok(None);
        };
        let parse_error = request.parse_error;
        let body = self.settle(&claim, reply, |body| error_message(&body, parse_error))?;
        Ok(Some(Response { body, claim }))
    }

    /// Send `request` and hand each delta of its streamed response to `on_delta` until the
    /// stream ends, fails, or the request is cancelled. The body is read on a thread of its own;
    /// an event that takes longer than the read timeout abandons it and marks the endpoint
    /// stalled.
    pub fn run_request_stream(
        &self,
        request: &Request,
        mut on_delta: impl FnMut(&Delta),
    ) -> Result<()> {
        let Some(response) = self.send_request(request)? else {
            return Ok(());
        };
        if request.stop_requested() {
            return Ok(());
        }
        let Response { body, claim } = response;
        let mut worker = Worker::start("ashyo-request-read", request, move |events| {
            let mut body = BufReader::new(body);
            loop {
                let event = transport::read_event(&mut body);
                let last = !matches!(event, Ok(Some(_)));
                if events.send(event).is_err() || last {
                    return;
                }
            }
        });
        loop {
            let event = self.wait_for_worker(&mut worker, request, &claim)?;
            self.with_endpoint(&claim, |endpoint| endpoint.record_activity(now_ms()));
            let event = match event {
                None => return Ok(()),
                Some(Ok(event)) => event,
                Some(Err(source)) if timed_out(&source) => {
                    let seconds = request.read_timeout.as_secs();
                    warn!(
                        "{} stalled: a read got nothing for {seconds} s, so the request was \
                         abandoned: {}",
                        claim.label,
                        Chain(&source)
                    );
                    self.with_endpoint(&claim, |endpoint| endpoint.note_stalled(seconds, now_ms()));
                    return Err(Error::Stalled);
                }
                Some(Err(source)) => {
                    self.note_failure(&claim);
                    return Err(Error::Read(source));
                }
            };
            trace!("{} sent event {event:?}", claim.label);
            match transport::decode(event.as_deref())? {
                Event::Done => return Ok(()),
                Event::Failed(message) => return Err(Error::Stream(message)),
                Event::Delta(delta) => {
                    trace!("{} sent delta {delta:?}", claim.label);
                    on_delta(&delta);
                }
            }
        }
    }

    /// Wait for `worker`'s next result, checking every 100 ms whether `request` was cancelled.
    /// None if it was, a result that arrives once it was included, since a cancel fails the
    /// worker's I/O and the failure is no one's to report; a stall if the read timeout passes
    /// first, which marks the endpoint.
    fn wait_for_worker<T: Send + 'static>(
        &self,
        worker: &mut Worker<T>,
        request: &Request,
        claim: &Claim,
    ) -> Result<Option<T>> {
        let deadline = Instant::now() + request.read_timeout;
        loop {
            if request.stop_requested() {
                return Ok(None);
            }
            match worker.results.recv_timeout(WAIT_INTERVAL) {
                Ok(_) if request.stop_requested() => return Ok(None),
                Ok(result) => return Ok(Some(result)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(Err(payload)) = worker.thread.take().map(JoinHandle::join) {
                        panic::resume_unwind(payload);
                    }
                    unreachable!("a worker sends before it exits");
                }
            }
            if Instant::now() >= deadline {
                let seconds = request.read_timeout.as_secs();
                warn!(
                    "{} stalled: nothing came back within {seconds} s, so the request was \
                     abandoned",
                    claim.label
                );
                self.with_endpoint(claim, |endpoint| endpoint.note_stalled(seconds, now_ms()));
                return Err(Error::Stalled);
            }
        }
    }

    /// Apply a call's reply to its endpoint: an answer, a rejection included, records a
    /// connect; a timeout or connection failure puts it in doubt and probes it.
    fn settle<T>(
        &self,
        claim: &Claim,
        reply: Reply<T>,
        error_message: impl FnOnce(String) -> String,
    ) -> Result<T> {
        let record_success = |endpoint: &mut Endpoint| endpoint.record_success(now_ms());
        match reply {
            Reply::Ok(value) => {
                self.with_endpoint(claim, record_success);
                Ok(value)
            }
            Reply::Rejected { status, body } => {
                self.with_endpoint(claim, record_success);
                Err(Error::RequestFailed {
                    message: error_message(body),
                    status,
                })
            }
            Reply::TimedOut => {
                self.note_failure(claim);
                Err(Error::Timeout {
                    label: claim.label.clone(),
                })
            }
            Reply::Failed(message) => {
                self.note_failure(claim);
                Err(Error::Transport(message))
            }
            Reply::Broken(error) => Err(Error::Http(error)),
        }
    }

    fn claim_immediate(&self, url: &str) -> Result<Claim> {
        let claim = self.claim_endpoint(url, Gate::Immediate)?;
        Ok(claim.expect("an immediate gate is never cancelled"))
    }

    /// Run `f` on the claimed endpoint, if it still exists, and wake every gate.
    fn with_endpoint(&self, claim: &Claim, f: impl FnOnce(&mut Endpoint)) {
        if let Some(entry) = self.lock().endpoints.claimed(claim) {
            f(&mut entry.endpoint);
        }
        self.state.endpoint_changed.notify_all();
    }

    fn note_failure(&self, claim: &Claim) {
        if let Some(entry) = self.lock().endpoints.claimed(claim) {
            let token = entry.endpoint.note_failure(now_ms());
            entry.order(token);
        }
    }

    fn read_timeout(&self) -> Duration {
        Duration::from_secs(self.lock().config.backend.read_timeout.unsigned_abs())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::panic::AssertUnwindSafe;
    use std::path::PathBuf;

    use super::*;
    use crate::config::Backend;
    use crate::runtime::Paths;

    /// A runtime on a fresh data directory named `name`.
    fn runtime(name: &str) -> Runtime {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/transport")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        Runtime::prepare(Paths {
            config_file: root.join("config").join("ashyo.json"),
            chats_dir: root.join("chats"),
            shipped_tokenizers_dir: crate::tokenizer::shipped_tokenizers_dir(),
        })
        .unwrap()
    }

    fn request() -> Request {
        let url = "http://127.0.0.1:9/x";
        Request::new(&Backend::default(), url, "", String::new(), |_| {
            String::new()
        })
    }

    fn claim() -> Claim {
        Claim {
            host: "127.0.0.1".to_owned(),
            port: 9,
            id: 0,
            label: "127.0.0.1:9".to_owned(),
        }
    }

    #[test]
    fn a_failing_worker_hands_back_its_failure_and_exits() {
        let runtime = runtime("worker-fails");
        let request = request();
        let mut worker = Worker::start("ashyo-test-worker", &request, |results| {
            let _ = results.send(Err::<(), _>("worker exploded".to_owned()));
        });
        let result = runtime.wait_for_worker(&mut worker, &request, &claim());
        assert_eq!(result.unwrap(), Some(Err("worker exploded".to_owned())));
        let thread = worker.thread.take().unwrap();
        assert!(thread.join().is_ok());
    }

    #[test]
    fn a_panicking_worker_resumes_its_panic_in_the_waiter() {
        let runtime = runtime("worker-panics");
        let request = request();
        let mut worker = Worker::start("ashyo-test-worker", &request, |_: Sender<()>| {
            panic!("worker exploded");
        });
        let waited = panic::catch_unwind(AssertUnwindSafe(|| {
            runtime.wait_for_worker(&mut worker, &request, &claim())
        }));
        let payload = waited.unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"worker exploded"));
        assert!(worker.thread.is_none());
    }
}
