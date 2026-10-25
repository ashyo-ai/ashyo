use std::io::{self, BufReader, Read};
use std::panic;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use log::warn;
use serde_json::Value;

use crate::auth;
use crate::transport::{
    self, CALL_CONNECT_TIMEOUT, ContentType, Delta, Error, Event, Listener, Network, Reply, Request, Result, Stop,
};

use super::Runtime;

const WAIT_INTERVAL: Duration = Duration::from_millis(100);

pub struct Response {
    body: Box<dyn Read + Send>,
    label: String,
}

struct Worker<T> {
    results: Receiver<T>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Worker<T> {
    fn start(name: &str, work: impl FnOnce(Sender<T>) + Send + 'static) -> Worker<T> {
        let (sender, results) = mpsc::channel();
        let thread =
            thread::Builder::new().name(name.to_owned()).spawn(move || work(sender)).expect("the OS starts a thread");
        Worker { results, thread: Some(thread) }
    }
}

fn timed_out(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
}

fn error_message(request: &Request, status: u16, body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(json) => (request.parse_error)(&json),
        Err(_) => format!("{} answered {status} with no readable error.", request.label),
    }
}

impl Runtime {
    pub fn http_get(
        &self,
        url: &str,
        headers: &[(String, String)],
        error_message: &str,
        stop: &Stop,
    ) -> Result<String> {
        let read_timeout = self.read_timeout();
        let (called, headers) = (url.to_owned(), headers.to_vec());
        self.call(url, error_message, stop, move |network, stop| {
            transport::get(network, &called, &headers, read_timeout, stop)
        })
    }

    pub fn http_post(
        &self,
        url: &str,
        headers: &[(String, String)],
        (content_type, content): (ContentType, &str),
        error_message: &str,
        stop: &Stop,
    ) -> Result<String> {
        let read_timeout = self.read_timeout();
        let (called, headers, content) = (url.to_owned(), headers.to_vec(), content.to_owned());
        self.call(url, error_message, stop, move |network, stop| {
            transport::post(network, &called, &headers, (content_type, &content), read_timeout, stop)
        })
    }

    fn call(
        &self,
        url: &str,
        error_message: &str,
        stop: &Stop,
        work: impl FnOnce(&dyn Network, &Stop) -> Reply<String> + Send + 'static,
    ) -> Result<String> {
        let label = transport::endpoint(url)?;
        if stop.stopped() {
            return Err(Error::Cancelled);
        }
        let read_timeout = self.read_timeout();
        let reply = if stop.can_stop() {
            let (network, stopping) = (Arc::clone(&self.network), stop.clone());
            let mut worker = Worker::start("ashyo-call", move |results| {
                let _ = results.send(work(&*network, &stopping));
            });
            let waited = self.wait_for_worker(&mut worker, stop, CALL_CONNECT_TIMEOUT, read_timeout, &label)?;
            waited.ok_or(Error::Cancelled)?
        } else {
            work(&*self.network, stop)
        };
        settle(&label, reply, read_timeout, |_, _| error_message.to_owned())
    }

    pub fn send_request(&self, request: &Request) -> Result<Option<Response>> {
        let label = transport::endpoint(&request.url)?;
        if request.stop_requested() {
            return Ok(None);
        }
        let (network, sent) = (Arc::clone(&self.network), request.clone());
        let mut worker = Worker::start("ashyo-request", move |results| {
            let _ = results.send(transport::post_stream(&*network, &sent));
        });
        let (connect_timeout, read_timeout) = (request.connect_timeout, request.read_timeout);
        let Some(reply) = self.wait_for_worker(&mut worker, &request.stop, connect_timeout, read_timeout, &label)?
        else {
            return Ok(None);
        };
        let body = settle(&label, reply, read_timeout, |status, body| error_message(request, status, body))?;
        Ok(Some(Response { body, label }))
    }

    pub fn run_request_stream(&self, request: &Request, mut on_delta: impl FnMut(&Delta)) -> Result<()> {
        let Some(response) = self.send_request(request)? else {
            return Ok(());
        };
        if request.stop_requested() {
            return Ok(());
        }
        let Response { body, label } = response;
        let mut worker = Worker::start("ashyo-request-read", move |events| {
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
            let event =
                self.wait_for_worker(&mut worker, &request.stop, Duration::ZERO, request.read_timeout, &label)?;
            let event = match event {
                None => return Ok(()),
                Some(Ok(event)) => event,
                Some(Err(Error::Read(source))) if timed_out(&source) => {
                    return Err(stall(&label, request.read_timeout));
                }
                Some(Err(error)) => return Err(error),
            };
            match (request.decode)(event.as_deref())? {
                Event::Done => return Ok(()),
                Event::Failed(message) => return Err(Error::Stream(message)),
                Event::Delta(delta) => on_delta(&delta),
                Event::Last(delta) => {
                    on_delta(&delta);
                    return Ok(());
                }
            }
        }
    }

    fn wait_for_worker<T: Send + 'static>(
        &self,
        worker: &mut Worker<T>,
        stop: &Stop,
        connect_timeout: Duration,
        read_timeout: Duration,
        label: &str,
    ) -> Result<Option<T>> {
        let deadline = self.source.instant() + connect_timeout + read_timeout;
        loop {
            if stop.stopped() {
                return Ok(None);
            }
            match worker.results.recv_timeout(WAIT_INTERVAL) {
                Ok(_) if stop.stopped() => return Ok(None),
                Ok(result) => return Ok(Some(result)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(Err(payload)) = worker.thread.take().map(JoinHandle::join) {
                        panic::resume_unwind(payload);
                    }
                    unreachable!("a worker sends before it exits");
                }
            }
            if self.source.instant() >= deadline {
                return Err(stall(label, read_timeout));
            }
        }
    }

    fn read_timeout(&self) -> Duration {
        Duration::from_secs(self.lock().config.backend.read_timeout.unsigned_abs())
    }
}

fn stall(label: &str, read_timeout: Duration) -> Error {
    let seconds = read_timeout.as_secs();
    warn!("{label} stalled: nothing came back within {seconds} s, so the request was abandoned");
    Error::Stalled
}

fn settle<T>(
    label: &str,
    reply: Reply<T>,
    read_timeout: Duration,
    error_message: impl FnOnce(u16, &str) -> String,
) -> Result<T> {
    match reply {
        Reply::Ok(value) => Ok(value),
        Reply::Rejected { status, body } => {
            Err(Error::RequestFailed { message: error_message(status, &body), status, body })
        }
        Reply::Failed(Error::Stalled) => Err(stall(label, read_timeout)),
        Reply::Failed(error) => Err(error),
    }
}

impl auth::Http for Runtime {
    fn post(&self, url: &str, body: (ContentType, &str), timeout: Duration, stop: &Stop) -> Result<(u16, String)> {
        let label = transport::endpoint(url)?;
        let reply = transport::post_secret(&*self.network, url, body, timeout, stop);
        settle(&label, reply, timeout, |_, _| String::new())
    }

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>> {
        self.network.listen(ports)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;

    use super::*;
    use crate::config::Backend;
    use crate::support::scratch::runtime;

    #[test]
    fn a_panicking_worker_resumes_its_panic_in_the_waiter() {
        let runtime = runtime("worker-panics");
        let mut worker = Worker::start("ashyo-test-worker", |_: Sender<()>| {
            panic!("worker exploded");
        });
        let waited = panic::catch_unwind(AssertUnwindSafe(|| {
            runtime.wait_for_worker(
                &mut worker,
                &Stop::never(),
                Duration::ZERO,
                Duration::from_secs(300),
                "127.0.0.1:9",
            )
        }));
        let payload = waited.unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"worker exploded"));
        assert!(worker.thread.is_none());
    }

    #[test]
    fn a_rejected_send_without_json_names_the_provider_and_status() {
        let url = "http://stub.test/x";
        let request = Request::new(&Backend::default(), "Stub", url, Vec::new(), String::new(), |_| String::new());
        for body in ["<html>\n<body>busy</body>\n</html>", ""] {
            assert_eq!(error_message(&request, 503, body), "Stub answered 503 with no readable error.");
        }
    }
}
