use std::io::ErrorKind;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use ashyo::chat::Timestamp;
use ashyo::config::Backend;
use ashyo::provider::bearer;
use ashyo::report::Chain;
use ashyo::runtime::{Paths, Runtime};
use ashyo::transport::{Delta, Error, Event, Request, Stop};
use serde_json::{Value, json};

use crate::http;
use crate::logs;
use crate::scratch;

use http::{Answer, Gate, Routes};
use scratch::runtime;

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

#[test]
fn a_call_rejects_an_invalid_url() {
    let runtime = runtime("gate-refusals");
    let result = runtime.http_get("not a url", &[], "Failed.", &Stop::never());
    assert!(matches!(result, Err(Error::InvalidUrl(_))));
}

fn assert_one_stall(mark: u64, host: &str) {
    let reports = logs::reports_since(mark, &format!("{host}:80 "));
    assert_eq!(
        reports,
        [format!(
            "WARN ashyo::runtime::transport {host}:80 stalled: nothing came back within 1 s, so the request was abandoned"
        )]
    );
}

#[test]
fn a_stalled_stream_or_a_silent_call_is_abandoned_at_the_read_timeout_and_logged_once() {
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
    assert_one_stall(mark, "stalled.test");
    let mark = logs::mark();
    let error = runtime.http_get(&url("silent.test"), &[], "Failed.", &Stop::cancellable()).unwrap_err();
    assert!(matches!(error, Error::Stalled), "{error:?}");
    assert_one_stall(mark, "silent.test");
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

#[test]
fn a_stream_cut_off_mid_body_says_so_and_keeps_its_cause() {
    let routes = Routes::default();
    let _requests = routes.route("stub.test", |_, _| Answer::CutOff(vec!["data: {\"token\":\"a\"}\n\n".to_owned()]));
    let runtime = on("stream-cut-off", &routes);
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
fn a_send_or_call_cancelled_before_it_starts_sends_nothing() {
    let routes = Routes::default();
    let _requests = routes.route("stub.test", |_, _| (200, String::new()));
    let runtime = on("cancelled-before", &routes);
    let request = request("stub.test", 300);
    request.cancel();
    assert!(runtime.send_request(&request).unwrap().is_none());
    let stop = Stop::cancellable();
    stop.cancel();
    let result = runtime.http_get(&url("stub.test"), &[], "Failed.", &stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(routes.requests(), 0);
}
