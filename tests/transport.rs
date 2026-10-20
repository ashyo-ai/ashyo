use std::io::{self, ErrorKind, Read};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use ashyo::chat::Timestamp;
use ashyo::config::Backend;
use ashyo::provider::bearer;
use ashyo::report::Chain;
use ashyo::runtime::{Paths, Runtime};
use ashyo::transport::{self, Delta, Error, Event, Listener, Network, Request, Response, Status, Stop};
use serde_json::{Value, json};

use crate::http;
use crate::logs;
use crate::scratch;
use crate::staging;

use http::{Answer, Gate, Routes};
use scratch::runtime;

const REJECTION: &str = r#"{"error":{"message":"rejected by the stub"}}"#;

fn url(host: &str) -> String {
    format!("http://{host}/x")
}

fn parse_error(json: &Value) -> String {
    json["error"]["message"].as_str().unwrap_or("no message").to_owned()
}

fn request(host: &str, read_timeout: i64) -> Request {
    let backend = Backend { read_timeout, ..Backend::default() };
    Request::new(&backend, "Stub", &url(host), bearer("key"), r#"{"prompt":"hi"}"#.to_owned(), parse_error)
}

fn on(name: &str, routes: &Routes) -> Runtime {
    scratch::prepare_on(scratch::paths(name), routes)
}

fn stepping(paths: Paths, routes: &Routes) -> Runtime {
    let start = Timestamp::from_microsecond(1_800_000_000_000_000).unwrap();
    scratch::prepare_on(paths, routes).stepping(start, Duration::from_secs(1))
}

fn status_of(runtime: &Runtime, host: &str) -> ashyo::transport::EndpointReport {
    let label = format!("{host}:80");
    runtime.transport_status().endpoints.into_iter().find(|report| report.label == label).unwrap()
}

fn probed(runtime: &Runtime, host: &str) -> (Status, u64) {
    let report = status_of(runtime, host);
    (report.status, report.probes)
}

#[test]
fn gates_say_why_they_fail_fast_on_refusal_stop_a_cancelled_send_and_pass_an_endpoint_a_rejection_keeps_connected() {
    let routes = Routes::default();
    let _requests = routes.route("accepting.test", |_, _| (400, REJECTION.to_owned()));
    let runtime = stepping(scratch::paths("gates"), &routes);
    let error = runtime.http_get(&url("refused.test"), &[], "Failed.", &Stop::never()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "refused.test:80 is not accepting connections (connection refused). Is the server running?"
    );
    assert_eq!(probed(&runtime, "refused.test"), (Status::Refused, 1));
    let result = runtime.http_get(&url("refused.test"), &[], "Failed.", &Stop::never());
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert_eq!(probed(&runtime, "refused.test"), (Status::Refused, 1), "known refused, no probe");
    let cancelled = request("refused.test", 300);
    cancelled.cancel();
    assert!(runtime.send_request(&cancelled).unwrap().is_none(), "a cancelled send stops before its gate");
    let stop = Stop::cancellable();
    let wait = Duration::from_secs(30);
    let result = runtime.claim_endpoint(&url("waited.test"), wait, &stop);
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert_eq!(probed(&runtime, "waited.test"), (Status::Refused, 1), "a waiting gate does not wait on a refusal");

    assert!(runtime.claim_endpoint(&url("accepting.test"), wait, &stop).unwrap().is_some());
    assert_eq!(probed(&runtime, "accepting.test"), (Status::Connected, 1));
    assert!(runtime.claim_endpoint(&url("accepting.test"), wait, &stop).unwrap().is_some());
    assert_eq!(probed(&runtime, "accepting.test"), (Status::Connected, 1), "fresh, not probed again");
    let error = runtime.http_get(&url("accepting.test"), &[], "Failed.", &Stop::never()).unwrap_err();
    assert!(matches!(error, Error::RequestFailed { status: 400, .. }));
    assert_eq!(status_of(&runtime, "accepting.test").status, Status::Connected);
    let mark = logs::mark();
    let error = runtime.run_request_stream(&request("accepting.test", 300), |_| {}).unwrap_err();
    assert_eq!(error.to_string(), "rejected by the stub");
    assert_eq!(logs::reports_since(mark, "accepting.test"), Vec::<String>::new(), "not logged where it is raised");

    let labels: Vec<String> = runtime.transport_status().endpoints.into_iter().map(|report| report.label).collect();
    assert_eq!(labels, ["accepting.test:80", "refused.test:80", "waited.test:80"]);
    assert_eq!(status_of(&runtime, "refused.test").cause_message.as_deref(), Some("connection refused"));
}

#[test]
fn a_call_rejects_an_invalid_url() {
    let runtime = runtime("gate-refusals");
    let result = runtime.http_get("not a url", &[], "Failed.", &Stop::never());
    assert!(matches!(result, Err(Error::InvalidUrl(_))));
}

fn assert_one_stall(runtime: &Runtime, mark: u64, host: &str) {
    let reports = logs::reports_since(mark, &format!("{host}:80 "));
    assert_eq!(
        reports,
        [format!(
            "WARN ashyo::runtime::transport {host}:80 stalled: nothing came back within 1 s, so the request was abandoned"
        )]
    );
    assert_eq!(
        status_of(runtime, host).cause_message.as_deref(),
        Some("no data for 1 second; the request was aborted")
    );
}

#[test]
fn a_stalled_stream_or_a_silent_call_is_abandoned_at_the_read_timeout_marking_the_endpoint_and_logging_once() {
    let routes = Routes::default();
    let gate = Gate::default();
    let held = gate.clone();
    let token = "data: {\"token\":\"a\"}\n\n";
    let _streamed = routes.route("stalled.test", move |_, _| Answer::Held(vec![token.to_owned()], held.clone()));
    let held = gate.clone();
    let _called = routes.route("silent.test", move |_, _| {
        held.wait();
        (200, String::new())
    });
    let paths = scratch::paths("stalled");
    scratch::write_json(&paths.config_file, &json!({"backend": {"read_timeout": 1}}));
    let runtime = stepping(paths, &routes);
    let mut contents = Vec::new();
    let mark = logs::mark();
    let result = runtime.run_request_stream(&request("stalled.test", 1), |delta| contents.push(delta.content.clone()));
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    assert_eq!(result.unwrap_err().to_string(), "HTTP request timed out.");
    assert_eq!(contents, ["a"]);
    assert_one_stall(&runtime, mark, "stalled.test");
    let mark = logs::mark();
    let error = runtime.http_get(&url("silent.test"), &[], "Failed.", &Stop::cancellable()).unwrap_err();
    assert!(matches!(error, Error::Stalled), "{error:?}");
    assert_one_stall(&runtime, mark, "silent.test");
    gate.open();
}

#[test]
fn a_last_event_ends_the_read_with_the_connection_held_open() {
    let routes = Routes::default();
    let gate = Gate::default();
    let held = gate.clone();
    let events = "data: a\n\ndata: b\n\n";
    let _requests = routes.route("stub.test", move |_, _| Answer::Held(vec![events.to_owned()], held.clone()));
    let runtime = on("last-event", &routes);
    let last = |event: Option<&str>| {
        Ok(Event::Last(Delta { content: event.unwrap_or_default().to_owned(), ..Delta::default() }))
    };
    let mut contents = Vec::new();
    let request = request("stub.test", 300).decoding(last);
    runtime.run_request_stream(&request, |delta| contents.push(delta.content.clone())).unwrap();
    assert_eq!(contents, ["a"]);
    gate.open();
}

#[test]
fn an_error_that_names_its_cause_chains_it_once() {
    let denied = || std::io::Error::from(ErrorKind::PermissionDenied);
    let invalid = || serde_json::from_str::<Value>("{oops").unwrap_err();
    let path = || "/path".into();
    let errors: [(&(dyn std::error::Error + 'static), &str); 5] = [
        (&ashyo::runtime::Error::Io { path: path(), error: denied() }, "/path: permission denied"),
        (&ashyo::auth::Error::Io { path: path(), error: denied() }, "/path: permission denied"),
        (
            &ashyo::auth::Error::Parse { path: path(), error: invalid() },
            "/path: key must be a string at line 1 column 2",
        ),
        (&ashyo::config::Error::Io { path: path(), error: denied() }, "config file /path: permission denied"),
        (
            &ashyo::config::Error::Parse(invalid()),
            "config file is not valid JSON: key must be a string at line 1 column 2",
        ),
    ];
    for (error, text) in errors {
        assert_eq!(Chain(error).to_string(), text);
    }
}

struct Reset;

impl Read for Reset {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(ErrorKind::ConnectionReset.into())
    }
}

struct CutOff(Routes);

impl Network for CutOff {
    fn call(&self, request: &Request, stop: &Stop) -> transport::Result<Response> {
        self.0.call(request, stop)
    }

    fn stream(&self, request: &Request, stop: &Stop) -> transport::Result<Box<dyn Read + Send>> {
        Ok(Box::new(self.0.stream(request, stop)?.chain(Reset)))
    }

    fn probe(&self, address: &str, timeout: Duration) -> io::Result<()> {
        self.0.probe(address, timeout)
    }

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>> {
        self.0.listen(ports)
    }
}

#[test]
fn a_stream_cut_off_mid_body_says_so_and_keeps_its_cause() {
    let routes = Routes::default();
    let _requests = routes.route("stub.test", |_, _| http::events(vec!["data: {\"token\":\"a\"}\n\n".to_owned()]));
    let network = Arc::new(CutOff(routes));
    let paths = scratch::paths("stream-cut-off");
    let runtime = Runtime::prepare_sharing(paths, Arc::clone(scratch::vocabularies()), network).unwrap();
    let mut contents = Vec::new();
    let error = runtime
        .run_request_stream(&request("stub.test", 300), |delta| contents.push(delta.content.clone()))
        .unwrap_err();
    assert!(matches!(error, Error::Read(_)), "{error:?}");
    assert_eq!(Chain(&error).to_string(), "The response was cut off.; caused by: connection reset");
    assert_eq!(contents, ["a"]);
}

#[test]
fn a_requests_debug_form_leaves_out_its_api_key() {
    let backend = Backend::default();
    let headers = bearer("sk-secret");
    let request = Request::new(&backend, "Stub", &url("stub.test"), headers, String::new(), parse_error);
    assert!(!format!("{request:?}").contains("sk-secret"));
}

#[test]
fn a_cancelled_send_or_call_returns_without_waiting_for_its_answer() {
    let routes = Routes::default();
    let gate = Gate::default();
    let held = gate.clone();
    let (arrive, arrivals) = mpsc::channel();
    let _requests = routes.route("held.test", move |_, _| {
        let _ = arrive.send(());
        held.wait();
        (200, String::new())
    });
    let arrived = || arrivals.recv_timeout(Duration::from_secs(10)).unwrap();
    let runtime = on("cancel-releases", &routes);
    let request = request("held.test", 300);
    let mut deltas = 0;
    let result = thread::scope(|scope| {
        let stream = scope.spawn(|| runtime.run_request_stream(&request, |_| deltas += 1));
        arrived();
        request.cancel();
        stream.join().unwrap()
    });
    result.unwrap();
    assert_eq!(deltas, 0);
    let stop = Stop::cancellable();
    let result = thread::scope(|scope| {
        let call = scope.spawn(|| runtime.http_get(&url("held.test"), &[], "Failed.", &stop));
        arrived();
        stop.cancel();
        call.join().unwrap()
    });
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    gate.open();
}

#[test]
fn stop_ends_every_gate_without_re_creating_the_endpoint() {
    let routes = Routes::default();
    let gate = Gate::default();
    routes.hold_probes("held.test", &gate);
    let runtime = on("stop-waiting-gate", &routes);
    let url = url("held.test");
    let stop = Stop::cancellable();
    let forever = Duration::from_secs(u64::from(u32::MAX));
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            staging::wait_for(|| !runtime.transport_status().endpoints.is_empty(), "the gate waits on its probe");
            runtime.stop();
        });
        runtime.claim_endpoint(&url, forever, &stop)
    });
    assert!(matches!(result, Err(Error::EndpointUnavailable { .. })));
    assert!(runtime.transport_status().endpoints.is_empty());
    let result = runtime.http_get(&url, &[], "Failed.", &Stop::never());
    assert!(matches!(result, Err(Error::EndpointUnavailable { .. })), "a call after the stop");
    assert!(runtime.transport_status().endpoints.is_empty());
    gate.open();
}
