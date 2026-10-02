use std::cell::RefCell;
use std::collections::HashMap;
use std::error;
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
use ureq::{Agent, BodyReader};

use crate::auth;
use crate::transport::{
    self, ContentType, Delta, Endpoint, Error, Event, GateStep, IMMEDIATE_GATE, Reply, Request, Result,
    TransportStatus, WAIT_INTERVAL, now_ms,
};

use crate::report::Chain;

use super::{Runtime, State};

thread_local! {
    static CALL_STOP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub(super) fn stop_calls_on_this_thread(stop: Option<Arc<AtomicBool>>) {
    CALL_STOP.set(stop);
}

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

#[derive(Default)]
pub(super) struct Endpoints {
    entries: HashMap<(String, u16), Entry>,
    next_id: u64,
    closed: bool,
}

impl Endpoints {
    fn ensure(&mut self, state: Weak<State>, host: &str, port: u16) -> &mut Entry {
        let id = &mut self.next_id;
        self.entries.entry((host.to_owned(), port)).or_insert_with(|| {
            *id += 1;
            let (orders, received) = mpsc::channel();
            let endpoint = Endpoint::new(host, port);
            let key = (host.to_owned(), port, *id);
            thread::Builder::new()
                .name(format!("ashyo-endpoint {}", endpoint.label()))
                .spawn(move || supervise(state, key, received))
                .expect("the OS starts a thread");
            Entry { id: *id, endpoint, orders }
        })
    }

    fn claimed(&mut self, claim: &Claim) -> Option<&mut Entry> {
        self.entries.get_mut(&(claim.host.clone(), claim.port)).filter(|entry| entry.id == claim.id)
    }

    pub(super) fn close(&mut self) {
        self.closed = true;
        self.entries.clear();
    }
}

fn supervise(state: Weak<State>, (host, port, id): (String, u16, u64), orders: Receiver<u64>) {
    while let Ok(token) = orders.recv() {
        let verdict = transport::run_probe(&host, port);
        let Some(state) = state.upgrade() else {
            return;
        };
        let mut shared = state.lock();
        let entry = shared.endpoints.entries.get_mut(&(host.clone(), port)).filter(|entry| entry.id == id);
        if let Some(entry) = entry {
            entry.endpoint.report_probe_result(token, verdict, now_ms());
        }
        drop(shared);
        state.endpoint_changed.notify_all();
    }
}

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

#[derive(Debug, Clone, Copy)]
pub enum Gate<'a> {
    Immediate,
    Wait(Duration, &'a AtomicBool),
}

pub struct Response {
    body: BodyReader<'static>,
    claim: Claim,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response").field("claim", &self.claim).finish_non_exhaustive()
    }
}

struct Worker<T> {
    results: Receiver<T>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Worker<T> {
    fn start(name: &str, cancel: &Arc<AtomicBool>, work: impl FnOnce(Sender<T>) + Send + 'static) -> Worker<T> {
        let (sender, results) = mpsc::channel();
        let cancel = Arc::clone(cancel);
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                transport::cancel_calls_on_this_thread(cancel);
                work(sender);
            })
            .expect("the OS starts a thread");
        Worker { results, thread: Some(thread) }
    }
}

fn timed_out(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
        || error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>())
            .is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)))
}

fn error_message(request: &Request, status: u16, body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(json) => (request.parse_error)(&json),
        Err(_) => format!("{} answered {status} with no readable error.", request.label),
    }
}

impl Runtime {
    pub fn claim_endpoint(&self, url: &str, gate: Gate) -> Result<Option<Claim>> {
        match gate {
            Gate::Immediate => self.claim(url, IMMEDIATE_GATE, None, true),
            Gate::Wait(wait, cancel) => self.claim(url, wait, Some(cancel), false),
        }
    }

    fn claim(
        &self,
        url: &str,
        wait: Duration,
        cancel: Option<&AtomicBool>,
        hard_fail_only: bool,
    ) -> Result<Option<Claim>> {
        let (host, port) = transport::address(url)?;
        let seconds = wait.as_secs();
        let mut shared = self.lock();
        if shared.endpoints.closed {
            return Err(Endpoint::new(&host, port).deadline_error(seconds, hard_fail_only));
        }
        let start = now_ms();
        let entry = shared.endpoints.ensure(self.weak_state(), &host, port);
        entry.endpoint.touch(start);
        let claim = Claim { host, port, id: entry.id, label: entry.endpoint.label().to_owned() };
        let mut last = entry.endpoint.clone();
        loop {
            let now = now_ms();
            let cancelled = cancel.is_some_and(|stop| stop.load(Ordering::SeqCst));
            let Some(entry) = shared.endpoints.claimed(&claim) else {
                return Err(last.deadline_error(seconds, hard_fail_only));
            };
            match entry.endpoint.gate_step(now, start, seconds, hard_fail_only, cancelled) {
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

    pub fn http_get(&self, url: &str, headers: &[(String, String)], error_message: &str) -> Result<String> {
        let read_timeout = self.read_timeout();
        let (called, headers) = (url.to_owned(), headers.to_vec());
        self.call(url, error_message, move |agent| transport::get(agent, &called, &headers, read_timeout))
    }

    pub fn http_post(
        &self,
        url: &str,
        headers: &[(String, String)],
        (content_type, content): (ContentType, &str),
        error_message: &str,
    ) -> Result<String> {
        let read_timeout = self.read_timeout();
        let (called, headers, content) = (url.to_owned(), headers.to_vec(), content.to_owned());
        self.call(url, error_message, move |agent| {
            transport::post(agent, &called, &headers, (content_type, &content), read_timeout)
        })
    }

    fn call(
        &self,
        url: &str,
        error_message: &str,
        work: impl FnOnce(&Agent) -> Reply<String> + Send + 'static,
    ) -> Result<String> {
        let stop = CALL_STOP.with_borrow(Clone::clone);
        let Some(claim) = self.claim(url, IMMEDIATE_GATE, stop.as_deref(), true)? else {
            return Err(Error::Cancelled);
        };
        let reply = match stop {
            None => work(&self.agent),
            Some(stop) => {
                let agent = self.agent.clone();
                let mut worker = Worker::start("ashyo-call", &stop, move |results| {
                    let _ = results.send(work(&agent));
                });
                let waited = self.wait_for_worker(&mut worker, &stop, self.read_timeout(), &claim)?;
                waited.ok_or(Error::Cancelled)?
            }
        };
        self.settle(&claim, reply, |_, _| error_message.to_owned())
    }

    pub fn send_request(&self, request: &Request) -> Result<Option<Response>> {
        let gate = Gate::Wait(request.connect_timeout, &request.stop);
        let Some(claim) = self.claim_endpoint(&request.url, gate)? else {
            return Ok(None);
        };
        let agent = self.agent.clone();
        let url = request.url.clone();
        let headers = request.headers.clone();
        let prompt = request.prompt.clone();
        let read_timeout = request.read_timeout;
        let mut worker = Worker::start("ashyo-request", &request.stop, move |results| {
            let reply = transport::post_stream(&agent, &url, &headers, &prompt, read_timeout);
            let _ = results.send(reply);
        });
        let Some(reply) = self.wait_for_worker(&mut worker, &request.stop, request.read_timeout, &claim)? else {
            return Ok(None);
        };
        if let Reply::TimedOut(source) = &reply {
            return Err(self.stalled(&claim, request.read_timeout, source));
        }
        let body = self.settle(&claim, reply, |status, body| error_message(request, status, body))?;
        Ok(Some(Response { body, claim }))
    }

    pub fn run_request_stream(&self, request: &Request, mut on_delta: impl FnMut(&Delta)) -> Result<()> {
        let Some(response) = self.send_request(request)? else {
            return Ok(());
        };
        if request.stop_requested() {
            return Ok(());
        }
        let Response { body, claim } = response;
        let mut worker = Worker::start("ashyo-request-read", &request.stop, move |events| {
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
            let event = self.wait_for_worker(&mut worker, &request.stop, request.read_timeout, &claim)?;
            self.with_endpoint(&claim, |endpoint| endpoint.record_activity(now_ms()));
            let event = match event {
                None => return Ok(()),
                Some(Ok(event)) => event,
                Some(Err(source)) if timed_out(&source) => {
                    return Err(self.stalled(&claim, request.read_timeout, &source));
                }
                Some(Err(source)) => {
                    self.note_failure(&claim);
                    return Err(Error::Read(source));
                }
            };
            trace!("{} sent event {event:?}", claim.label);
            match (request.decode)(event.as_deref())? {
                Event::Done => return Ok(()),
                Event::Failed(message) => return Err(Error::Stream(message)),
                Event::Delta(delta) => {
                    trace!("{} sent delta {delta:?}", claim.label);
                    on_delta(&delta);
                }
                Event::Last(delta) => {
                    trace!("{} sent its last delta {delta:?}", claim.label);
                    on_delta(&delta);
                    return Ok(());
                }
            }
        }
    }

    fn wait_for_worker<T: Send + 'static>(
        &self,
        worker: &mut Worker<T>,
        stop: &AtomicBool,
        read_timeout: Duration,
        claim: &Claim,
    ) -> Result<Option<T>> {
        let deadline = Instant::now() + read_timeout;
        loop {
            if stop.load(Ordering::SeqCst) {
                return Ok(None);
            }
            match worker.results.recv_timeout(WAIT_INTERVAL) {
                Ok(_) if stop.load(Ordering::SeqCst) => return Ok(None),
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
                let seconds = read_timeout.as_secs();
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

    fn stalled(&self, claim: &Claim, read_timeout: Duration, source: &(dyn error::Error + 'static)) -> Error {
        let seconds = read_timeout.as_secs();
        warn!(
            "{} stalled: a read got nothing for {seconds} s, so the request was abandoned: {}",
            claim.label,
            Chain(source)
        );
        self.with_endpoint(claim, |endpoint| endpoint.note_stalled(seconds, now_ms()));
        Error::Stalled
    }

    fn settle<T>(&self, claim: &Claim, reply: Reply<T>, error_message: impl FnOnce(u16, &str) -> String) -> Result<T> {
        let record_success = |endpoint: &mut Endpoint| endpoint.record_success(now_ms());
        match reply {
            Reply::Ok(value) => {
                self.with_endpoint(claim, record_success);
                Ok(value)
            }
            Reply::Rejected { status, body } => {
                self.with_endpoint(claim, record_success);
                Err(Error::RequestFailed { message: error_message(status, &body), status, body })
            }
            Reply::TimedOut(_) => {
                self.note_failure(claim);
                Err(Error::Timeout { label: claim.label.clone() })
            }
            Reply::Failed(message) => {
                self.note_failure(claim);
                Err(Error::Transport(message))
            }
            Reply::Broken(error) => Err(Error::Http(error)),
        }
    }

    fn claim_immediate(&self, url: &str) -> Result<Claim> {
        let claim = self.claim(url, IMMEDIATE_GATE, None, true)?;
        Ok(claim.expect("an immediate gate is never cancelled"))
    }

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

impl auth::Http for Runtime {
    fn post(&self, url: &str, body: (ContentType, &str), timeout: Duration) -> Result<(u16, String)> {
        let claim = self.claim_immediate(url)?;
        let reply = transport::post_secret(&self.agent, url, body, timeout);
        self.settle(&claim, reply, |_, _| String::new())
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;

    use super::*;
    use crate::config::Backend;
    use crate::runtime::test_runtime;

    fn runtime(name: &str) -> Runtime {
        test_runtime("transport", name)
    }

    fn request() -> Request {
        let url = "http://127.0.0.1:9/x";
        Request::new(&Backend::default(), "Stub", url, Vec::new(), String::new(), |_| String::new())
    }

    fn claim() -> Claim {
        Claim { host: "127.0.0.1".to_owned(), port: 9, id: 0, label: "127.0.0.1:9".to_owned() }
    }

    #[test]
    fn a_failing_worker_hands_back_its_failure_and_exits() {
        let runtime = runtime("worker-fails");
        let request = request();
        let mut worker = Worker::start("ashyo-test-worker", &request.stop, |results| {
            let _ = results.send(Err::<(), _>("worker exploded".to_owned()));
        });
        let result = runtime.wait_for_worker(&mut worker, &request.stop, request.read_timeout, &claim());
        assert_eq!(result.unwrap(), Some(Err("worker exploded".to_owned())));
        let thread = worker.thread.take().unwrap();
        assert!(thread.join().is_ok());
    }

    #[test]
    fn a_panicking_worker_resumes_its_panic_in_the_waiter() {
        let runtime = runtime("worker-panics");
        let request = request();
        let mut worker = Worker::start("ashyo-test-worker", &request.stop, |_: Sender<()>| {
            panic!("worker exploded");
        });
        let waited = panic::catch_unwind(AssertUnwindSafe(|| {
            runtime.wait_for_worker(&mut worker, &request.stop, request.read_timeout, &claim())
        }));
        let payload = waited.unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"worker exploded"));
        assert!(worker.thread.is_none());
    }
}
