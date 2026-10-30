use std::io::ErrorKind;

use ashyo::config::Backend;
use ashyo::provider::bearer;
use ashyo::report::Chain;
use ashyo::runtime::Runtime;
use ashyo::storage::Name;
use ashyo::transport::{Error, Request, Stop};
use serde_json::{Value, json};

use crate::http;
use crate::logs;
use crate::memory::Memory;
use crate::scratch;

use http::{Answer, Gate, Requests, Routes};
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

fn on(routes: &Routes) -> Runtime {
    scratch::prepare_on(&Memory::default(), routes)
}

#[test]
fn a_call_rejects_an_invalid_url() {
    let runtime = runtime();
    let result = runtime.http_get("not a url", &[], "Failed.", &Stop::never());
    assert!(matches!(result, Err(Error::InvalidUrl(_))));
}

fn assert_one_stall(mark: usize, host: &str) {
    let reports = logs::reports_since(mark, &format!("{host}:80 "));
    assert_eq!(
        reports,
        [format!(
            "WARN ashyo::runtime::transport {host}:80 stalled: nothing came back within 1 s, so the request was abandoned"
        )]
    );
}

fn stalling<R: Into<Answer>>(
    host: &str,
    answer: impl Fn(&Gate) -> R + Send + Sync + 'static,
) -> (Runtime, Gate, Requests) {
    let (routes, gate) = (Routes::default(), Gate::default());
    let held = gate.clone();
    let requests = routes.route(host, move |_, _| answer(&held));
    let memory = scratch::holding(Name::Config, &json!({"backend": {"read_timeout": 1}}));
    (scratch::prepare_on(&memory, &routes), gate, requests)
}

#[test]
fn a_stalled_stream_is_abandoned_at_the_read_timeout_and_logged_once() {
    let (runtime, gate, requests) = stalling("stalled.test", |held| Answer::Held(Vec::new(), held.clone()));
    let mark = logs::mark();
    let result = runtime.run_request_stream(&request("stalled.test", 1), |_| {});
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    assert_eq!(result.unwrap_err().to_string(), "HTTP request timed out.");
    assert_one_stall(mark, "stalled.test");
    gate.open();
    requests.arrived();
}

#[test]
fn a_silent_call_is_abandoned_at_the_read_timeout_and_logged_once() {
    let (runtime, gate, requests) = stalling("silent.test", |held| {
        held.wait();
        (200, String::new())
    });
    let mark = logs::mark();
    let error = runtime.http_get(&url("silent.test"), &[], "Failed.", &Stop::cancellable()).unwrap_err();
    assert!(matches!(error, Error::Stalled), "{error:?}");
    assert_one_stall(mark, "silent.test");
    gate.open();
    requests.arrived();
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
    let runtime = on(&routes);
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
fn a_send_cancelled_while_it_waits_returns_without_its_answer() {
    let routes = Routes::default();
    let request = request("held.test", 300);
    let cancel = request.clone();
    let _requests = routes.route("held.test", move |_, _| {
        cancel.cancel();
        Answer::Events(vec!["data: {\"token\":\"a\"}\n\n".to_owned()])
    });
    let mut deltas = 0;
    on(&routes).run_request_stream(&request, |_| deltas += 1).unwrap();
    assert_eq!(deltas, 0);
}

#[test]
fn a_call_cancelled_while_it_waits_is_cancelled() {
    let routes = Routes::default();
    let stop = Stop::cancellable();
    let cancel = stop.clone();
    let _requests = routes.route("held.test", move |_, _| {
        cancel.cancel();
        (200, String::new())
    });
    let result = on(&routes).http_get(&url("held.test"), &[], "Failed.", &stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

#[test]
fn a_send_or_call_cancelled_before_it_starts_sends_nothing() {
    let routes = Routes::default();
    let _requests = routes.route("stub.test", |_, _| (200, String::new()));
    let runtime = on(&routes);
    let request = request("stub.test", 300);
    request.cancel();
    assert!(runtime.send_request(&request).unwrap().is_none());
    let stop = Stop::cancellable();
    stop.cancel();
    let result = runtime.http_get(&url("stub.test"), &[], "Failed.", &stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(routes.requests(), 0);
}
