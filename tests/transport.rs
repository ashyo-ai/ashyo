use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::mem;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::config::Backend;
use ashyo::runtime::{Gate, Paths, Runtime};
use ashyo::transport::{Cause, Delta, Endpoint, Error, Request, Status, Verdict, probe_backoff};
use serde_json::Value;

#[path = "support/log.rs"]
mod logs;

/// A prepared runtime under a fresh scratch root, its config setting the read timeout if given.
fn runtime(name: &str, read_timeout: Option<i64>) -> Runtime {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("transport")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("data").join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    if let Some(seconds) = read_timeout {
        fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
        let text = format!(r#"{{"backend": {{"read_timeout": {seconds}}}}}"#);
        fs::write(&paths.config_file, text).unwrap();
    }
    Runtime::prepare(paths).unwrap()
}

/// A loopback port nothing listens on, held for the rest of the run so that no listener or
/// connection a parallel test opens can take it: a socket bound to it and never listening, which
/// refuses connections as a closed port does.
fn closed_port() -> u16 {
    let mut address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be(),
        },
        sin_zero: [0; 8],
    };
    let mut length = mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `address` is a valid sockaddr_in of `length` bytes for both calls; the socket is
    // deliberately never closed.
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

#[test]
fn a_closed_port_stays_closed_for_the_rest_of_the_run() {
    let port = closed_port();
    assert!(TcpListener::bind(("127.0.0.1", port)).is_err());
    let error = TcpStream::connect(("127.0.0.1", port)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
}

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/x")
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let result = f();
    (result, start.elapsed())
}

/// Read one request's head and body; None if the connection closed first, as a probe's does.
fn read_request(stream: &TcpStream) -> Option<String> {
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
    Some(head + &String::from_utf8(body).unwrap())
}

/// Listen on a loopback port, and for each connection that sends a request, hand the request to
/// the test and let `respond` answer it.
fn serve(respond: impl Fn(&mut TcpStream) + Send + 'static) -> (u16, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, requests) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            if let Some(request) = read_request(&stream) {
                let _ = sender.send(request);
                respond(&mut stream);
            }
        }
    });
    (port, requests)
}

fn reply(status: &'static str, body: &'static str) -> impl Fn(&mut TcpStream) + Send + 'static {
    move |stream| {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
    }
}

/// Answer with an event stream of `events`, then hold the connection open for `hold`.
fn event_stream(events: &'static str, hold: Duration) -> impl Fn(&mut TcpStream) + Send + 'static {
    move |stream| {
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(events.as_bytes()).unwrap();
        stream.flush().unwrap();
        thread::sleep(hold);
    }
}

/// Accept the request and answer nothing for `hold`.
fn silence(hold: Duration) -> impl Fn(&mut TcpStream) + Send + 'static {
    move |_| thread::sleep(hold)
}

fn parse_error(json: &Value) -> String {
    json["error"]["message"]
        .as_str()
        .unwrap_or("no message")
        .to_owned()
}

fn request(port: u16, read_timeout: i64) -> Request {
    let backend = Backend {
        read_timeout,
        ..Backend::default()
    };
    Request::new(
        &backend,
        &url(port),
        "key",
        r#"{"prompt":"hi"}"#.to_owned(),
        parse_error,
    )
}

fn status_of(runtime: &Runtime, port: u16) -> ashyo::transport::EndpointReport {
    let label = format!("127.0.0.1:{port}");
    runtime
        .transport_status()
        .endpoints
        .into_iter()
        .find(|report| report.label == label)
        .unwrap()
}

#[test]
fn gate_refused_fails_fast() {
    let runtime = runtime("refused-fails-fast", None);
    let url = url(closed_port());
    let (result, elapsed) = timed(|| runtime.claim_endpoint(&url, Gate::Immediate));
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert!(elapsed < Duration::from_secs(1));
    let (result, elapsed) = timed(|| runtime.claim_endpoint(&url, Gate::Immediate));
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert!(elapsed < Duration::from_millis(100));
}

#[test]
fn gate_wait_policy_refused_fails_fast() {
    let runtime = runtime("wait-refused-fails-fast", None);
    let stop = AtomicBool::new(false);
    let gate = Gate::Wait(Duration::from_secs(30), &stop);
    let (result, elapsed) = timed(|| runtime.claim_endpoint(&url(closed_port()), gate));
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert!(elapsed < Duration::from_secs(1));
}

#[test]
fn gate_accepting_passes() {
    let runtime = runtime("accepting-passes", None);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (result, elapsed) = timed(|| runtime.claim_endpoint(&url(port), Gate::Immediate));
    let claim = result.unwrap().unwrap();
    assert_eq!(claim.label(), format!("127.0.0.1:{port}"));
    assert_eq!(status_of(&runtime, port).status, Status::Connected);
    assert!(elapsed < Duration::from_secs(1));
}

#[test]
fn gate_cancellation_stops() {
    let runtime = runtime("cancellation-stops", None);
    let stop = AtomicBool::new(true);
    let gate = Gate::Wait(Duration::from_secs(30), &stop);
    assert!(
        runtime
            .claim_endpoint(&url(closed_port()), gate)
            .unwrap()
            .is_none()
    );
}

#[test]
fn gate_freshness_skips_probing() {
    let runtime = runtime("freshness-skips-probing", None);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url(listener.local_addr().unwrap().port());
    runtime.claim_endpoint(&url, Gate::Immediate).unwrap();
    drop(listener);
    let (result, elapsed) = timed(|| runtime.claim_endpoint(&url, Gate::Immediate));
    assert!(result.unwrap().is_some());
    assert!(elapsed < Duration::from_millis(100));
}

#[test]
fn a_gate_rejects_an_invalid_url() {
    let runtime = runtime("invalid-url", None);
    let result = runtime.claim_endpoint("not a url", Gate::Immediate);
    assert!(matches!(result, Err(Error::InvalidUrl(_))));
}

#[test]
fn probe_backoff_doubles_and_caps() {
    let backoffs: Vec<u64> = (1..=7).map(probe_backoff).collect();
    assert_eq!(backoffs, [1, 2, 4, 8, 16, 30, 30]);
}

#[test]
fn a_failed_probe_schedules_the_next_attempt() {
    let mut endpoint = Endpoint::new("127.0.0.1", 65000);
    let refused = || Verdict::Failed(Cause::Refused, "refused".to_owned());
    endpoint.report_probe_result(endpoint.probe_token(), refused(), 1000);
    assert_eq!(endpoint.status(), Status::Refused);
    assert_eq!(endpoint.attempt(), 1);
    assert_eq!(endpoint.next_probe_at(), Some(2000));
    endpoint.report_probe_result(endpoint.probe_token(), refused(), 2000);
    assert_eq!(endpoint.attempt(), 2);
    assert_eq!(endpoint.next_probe_at(), Some(4000));
}

#[test]
fn a_stale_probe_result_is_discarded() {
    let mut endpoint = Endpoint::new("127.0.0.1", 65001);
    let refused = Verdict::Failed(Cause::Refused, "refused".to_owned());
    endpoint.report_probe_result(endpoint.probe_token() + 1, refused, 1000);
    assert_eq!(endpoint.status(), Status::Unverified);
    assert_eq!(endpoint.last_result_at(), None);
}

#[test]
fn a_no_answer_probe_is_not_refused() {
    let mut endpoint = Endpoint::new("127.0.0.1", 65002);
    let silent = Verdict::Failed(Cause::NoAnswer, "no answer".to_owned());
    endpoint.report_probe_result(endpoint.probe_token(), silent, 1000);
    assert_eq!(endpoint.status(), Status::NoAnswer);
    endpoint.report_probe_result(endpoint.probe_token(), Verdict::Connected, 3000);
    assert_eq!(endpoint.status(), Status::Connected);
    assert_eq!(endpoint.attempt(), 0);
    assert_eq!(endpoint.next_probe_at(), None);
}

#[test]
fn a_refused_http_call_fails_under_a_second() {
    let runtime = runtime("refused-http", None);
    let (result, elapsed) = timed(|| runtime.http_get(&url(closed_port()), "", "Failed."));
    assert!(matches!(result, Err(Error::EndpointRefused { .. })));
    assert!(elapsed < Duration::from_secs(1));
}

#[test]
fn the_report_shows_the_wait_and_why() {
    let runtime = runtime("report", None);
    let (first, second) = (closed_port(), closed_port());
    let error = runtime
        .claim_endpoint(&url(second), Gate::Immediate)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "127.0.0.1:{second} is not accepting connections (connection refused). Is the server running?"
        )
    );
    runtime
        .claim_endpoint(&url(first), Gate::Immediate)
        .unwrap_err();
    let status = runtime.transport_status();
    let labels: Vec<&str> = status.endpoints.iter().map(|r| r.label.as_str()).collect();
    let mut sorted = labels.clone();
    sorted.sort();
    assert_eq!(labels, sorted);
    let report = status_of(&runtime, second);
    assert_eq!(report.status, Status::Refused);
    assert_eq!(report.cause, Some(Cause::Refused));
    assert_eq!(report.cause_message.as_deref(), Some("connection refused"));
    assert_eq!(report.attempt, 1);
    assert!(report.next_probe_at.is_some_and(|at| at > status.now));
    assert_eq!(report.last_connected_at, None);
}

#[test]
fn stop_retires_every_endpoint() {
    let runtime = runtime("stop", None);
    let _ = runtime.claim_endpoint(&url(closed_port()), Gate::Immediate);
    assert_eq!(runtime.transport_status().endpoints.len(), 1);
    runtime.stop();
    assert!(runtime.transport_status().endpoints.is_empty());
}

#[test]
fn a_get_returns_the_body_and_connects_the_endpoint() {
    let runtime = runtime("get", None);
    let (port, requests) = serve(reply("200 OK", r#"{"result":"m"}"#));
    let body = runtime.http_get(&url(port), "key", "Failed.").unwrap();
    assert_eq!(body, r#"{"result":"m"}"#);
    let request = requests.recv().unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /x http/1.1\r\n"));
    assert!(request.contains("content-type: application/json\r\n"));
    assert!(request.contains("authorization: bearer key\r\n"));
    let report = status_of(&runtime, port);
    assert_eq!(report.status, Status::Connected);
    assert!(report.last_activity_at.is_some());
}

#[test]
fn a_blank_api_key_sends_no_authorization() {
    let runtime = runtime("blank-key", None);
    let (port, requests) = serve(reply("200 OK", "{}"));
    runtime.http_get(&url(port), " ", "Failed.").unwrap();
    let request = requests.recv().unwrap().to_ascii_lowercase();
    assert!(!request.contains("authorization"));
}

#[test]
fn a_post_sends_the_content() {
    let runtime = runtime("post", None);
    let (port, requests) = serve(reply("200 OK", r#"{"value":3}"#));
    let body = runtime
        .http_post(&url(port), "", r#"{"prompt":"hi"}"#, "Failed.")
        .unwrap();
    assert_eq!(body, r#"{"value":3}"#);
    let request = requests.recv().unwrap();
    assert!(
        request
            .to_ascii_lowercase()
            .starts_with("post /x http/1.1\r\n")
    );
    assert!(request.ends_with("\r\n\r\n{\"prompt\":\"hi\"}"));
}

#[test]
fn a_rejected_call_fails_with_its_message_and_status() {
    let runtime = runtime("rejected", None);
    let (port, _requests) = serve(reply("500 Internal Server Error", "boom"));
    let error = runtime
        .http_get(&url(port), "", "Model listing failed.")
        .unwrap_err();
    assert_eq!(error.to_string(), "Model listing failed.");
    assert!(matches!(error, Error::RequestFailed { status: 500, .. }));
    assert_eq!(status_of(&runtime, port).status, Status::Connected);
}

#[test]
fn a_silent_server_times_the_call_out() {
    let runtime = runtime("silent", Some(1));
    let (port, _requests) = serve(silence(Duration::from_secs(3)));
    let error = runtime.http_get(&url(port), "", "Failed.").unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("HTTP request to 127.0.0.1:{port} timed out.")
    );
}

#[test]
fn a_rejected_send_reads_the_providers_message() {
    let runtime = runtime("rejected-send", None);
    let (port, _requests) = serve(reply(
        "400 Bad Request",
        r#"{"error":{"message":"too long"}}"#,
    ));
    let error = runtime.send_request(&request(port, 300)).unwrap_err();
    assert!(matches!(error, Error::RequestFailed { status: 400, .. }));
    assert_eq!(error.to_string(), "too long");
}

#[test]
fn a_rejected_send_with_a_body_that_is_not_json_reads_as_the_body() {
    let runtime = runtime("rejected-send-text", None);
    let (port, _requests) = serve(reply("503 Service Unavailable", "busy"));
    let error = runtime.send_request(&request(port, 300)).unwrap_err();
    assert_eq!(error.to_string(), "busy");
}

#[test]
fn a_cancelled_send_stops_before_its_gate() {
    let runtime = runtime("cancelled-send", None);
    let request = request(closed_port(), 300);
    request.cancel();
    assert!(runtime.send_request(&request).unwrap().is_none());
    assert!(request.stop_requested());
}

#[test]
fn a_stream_hands_back_each_delta_until_done() {
    let runtime = runtime("stream", None);
    let events = concat!(
        ": comment\n\n",
        "data: {\"token\":\"Hel\"}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"reasoning\":\"hm\"},",
        "\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,",
        "\"completion_tokens_details\":{\"reasoning_tokens\":1}},",
        "\"model\":\"m\",\"provider\":\"p\"}\r\n\r\n",
        "data: [DONE]\n\n",
        "data: {\"token\":\"never\"}\n\n",
    );
    let (port, requests) = serve(event_stream(events, Duration::ZERO));
    let mut deltas = Vec::new();
    runtime
        .run_request_stream(&request(port, 300), |delta| deltas.push(delta.clone()))
        .unwrap();
    assert_eq!(
        deltas,
        [
            Delta {
                content: "Hel".to_owned(),
                ..Delta::default()
            },
            Delta {
                content: "lo".to_owned(),
                reasoning: "hm".to_owned(),
                finish_reason: Some("stop".to_owned()),
                completion_tokens: 3,
                reasoning_tokens: 1,
                prompt_tokens: 7,
                model: Some("m".to_owned()),
                provider: Some("p".to_owned()),
            },
        ]
    );
    let request = requests.recv().unwrap();
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer key\r\n")
    );
    assert!(request.ends_with("{\"prompt\":\"hi\"}"));
    assert!(status_of(&runtime, port).last_activity_at.is_some());
}

#[test]
fn a_stream_ends_at_the_end_of_the_body() {
    let runtime = runtime("stream-eof", None);
    let (port, _requests) = serve(event_stream("data: {\"token\":\"a\"}", Duration::ZERO));
    let mut contents = Vec::new();
    runtime
        .run_request_stream(&request(port, 300), |delta| {
            contents.push(delta.content.clone())
        })
        .unwrap();
    assert_eq!(contents, ["a"]);
}

#[test]
fn a_stream_error_event_fails_the_stream() {
    let runtime = runtime("stream-error", None);
    let events = "data: {\"error\":{\"message\":\"overloaded\",\"code\":529}}\n\n";
    let (port, _requests) = serve(event_stream(events, Duration::ZERO));
    let error = runtime
        .run_request_stream(&request(port, 300), |_| {})
        .unwrap_err();
    assert_eq!(error.to_string(), "Error: overloaded (529)");
}

#[test]
fn a_stream_event_that_is_not_json_fails_to_decode() {
    let runtime = runtime("stream-decode", None);
    let (port, _requests) = serve(event_stream("data: {oops\n\n", Duration::ZERO));
    let error = runtime
        .run_request_stream(&request(port, 300), |_| {})
        .unwrap_err();
    assert!(matches!(error, Error::Decode(_)));
}

#[test]
fn a_stalled_stream_is_abandoned_and_marks_the_endpoint() {
    let runtime = runtime("stalled", None);
    let events = "data: {\"token\":\"a\"}\n\n";
    let (port, _requests) = serve(event_stream(events, Duration::from_secs(3)));
    let mut contents = Vec::new();
    let (result, elapsed) = timed(|| {
        runtime.run_request_stream(&request(port, 1), |delta| {
            contents.push(delta.content.clone())
        })
    });
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    assert_eq!(result.unwrap_err().to_string(), "HTTP request timed out.");
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(contents, ["a"]);
    let report = status_of(&runtime, port);
    assert_eq!(report.cause, Some(Cause::Stalled));
    assert_eq!(
        report.cause_message.as_deref(),
        Some("no data for 1 second; the request was aborted")
    );
}

/// A silent stream's socket read times out a read timeout after the event before it was read,
/// which a slow delta handler puts before the wait for the next event gives up; either way the
/// stream stalled.
#[test]
fn a_stream_whose_read_times_out_first_stalls() {
    let runtime = runtime("read-timeout", None);
    let events = "data: {\"token\":\"a\"}\n\n";
    let (port, _requests) = serve(event_stream(events, Duration::from_secs(3)));
    let result = runtime.run_request_stream(&request(port, 1), |_| {
        thread::sleep(Duration::from_millis(300));
    });
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    assert_eq!(status_of(&runtime, port).cause, Some(Cause::Stalled));
}

#[test]
fn a_stall_logs_the_read_error_behind_it_once() {
    let runtime = runtime("stall-log", None);
    let events = "data: {\"token\":\"a\"}\n\n";
    let (port, _requests) = serve(event_stream(events, Duration::from_secs(3)));
    let mark = logs::mark();
    let result = runtime.run_request_stream(&request(port, 1), |_| {
        thread::sleep(Duration::from_millis(300));
    });
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    let reports = logs::reports_since(mark, &format!("127.0.0.1:{port} "));
    assert_eq!(reports.len(), 1, "{reports:?}");
    let [report] = &reports[..] else {
        unreachable!()
    };
    assert!(
        report.starts_with("WARN ashyo::runtime::transport "),
        "{report}"
    );
    assert!(
        report.contains("stalled: a read got nothing for 1 s"),
        "{report}"
    );
    assert!(report.contains("abandoned: timeout"), "{report}");
}

#[test]
fn a_rejected_request_is_not_logged_where_it_is_raised() {
    let runtime = runtime("rejected-log", None);
    let body = r#"{"error":{"message":"rejected by the stub"}}"#;
    let (port, _requests) = serve(reply("400 Bad Request", body));
    let mark = logs::mark();
    let error = runtime
        .run_request_stream(&request(port, 300), |_| {})
        .unwrap_err();
    assert!(matches!(error, Error::RequestFailed { status: 400, .. }));
    assert_eq!(error.to_string(), "rejected by the stub");
    let reports = logs::reports_since(mark, &format!("127.0.0.1:{port}"));
    assert_eq!(reports, Vec::<String>::new());
}

#[test]
fn a_requests_debug_form_leaves_out_its_api_key() {
    let backend = Backend::default();
    let request = Request::new(&backend, &url(1), "sk-secret", String::new(), parse_error);
    assert!(!format!("{request:?}").contains("sk-secret"));
}

#[test]
fn a_cancelled_stream_stops_promptly() {
    let runtime = runtime("cancelled-stream", None);
    let events = "data: {\"token\":\"a\"}\n\n";
    let (port, _requests) = serve(event_stream(events, Duration::from_secs(3)));
    let request = request(port, 300);
    let (result, elapsed) = timed(|| runtime.run_request_stream(&request, |_| request.cancel()));
    result.unwrap();
    assert!(request.stop_requested());
    assert!(elapsed < Duration::from_secs(1));
}

#[test]
fn an_abandoned_stream_closes_its_connection_within_the_read_timeout() {
    let runtime = runtime("abandoned-stream", None);
    let (closed, closes) = mpsc::channel();
    let (port, _requests) = serve(move |stream| {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(b"data: {\"token\":\"a\"}\n\n").unwrap();
        stream.flush().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let start = Instant::now();
        let eof = matches!(stream.read(&mut [0; 1]), Ok(0));
        let _ = closed.send((eof, start.elapsed()));
    });
    let result = runtime.run_request_stream(&request(port, 1), |_| {});
    assert!(matches!(result, Err(Error::Stalled)), "{result:?}");
    let (eof, elapsed) = closes.recv().unwrap();
    assert!(eof);
    assert!(elapsed < Duration::from_secs(3));
}

/// Serve one request by writing `head`, then telling the test through `ready` and reading
/// until end of file, for at most 5 s: `closes` gets whether the read found end of file and when.
fn silent_after(
    head: &'static str,
    ready: mpsc::Sender<()>,
    closes: mpsc::Sender<(bool, Instant)>,
) -> impl Fn(&mut TcpStream) + Send + 'static {
    move |stream| {
        stream.write_all(head.as_bytes()).unwrap();
        stream.flush().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let _ = ready.send(());
        let eof = matches!(stream.read(&mut [0; 1]), Ok(0));
        let _ = closes.send((eof, Instant::now()));
    }
}

/// Cancel a stream once its backend has sent `head` and gone silent, with a read timeout of
/// 300 s, and assert the backend's side of the socket reads end of file within 1 s of the
/// cancel, the stream ending as a cancel does, handing back nothing.
fn assert_cancel_releases_connection(name: &str, head: &'static str) {
    let runtime = runtime(name, None);
    let (ready, readies) = mpsc::channel();
    let (closed, closes) = mpsc::channel();
    let (port, _requests) = serve(silent_after(head, ready, closed));
    let request = request(port, 300);
    let mut deltas = 0;
    let (result, cancelled) = thread::scope(|scope| {
        let stream = scope.spawn(|| runtime.run_request_stream(&request, |_| deltas += 1));
        readies.recv_timeout(Duration::from_secs(5)).unwrap();
        thread::sleep(Duration::from_millis(300));
        let cancelled = Instant::now();
        request.cancel();
        (stream.join().unwrap(), cancelled)
    });
    result.unwrap();
    assert_eq!(deltas, 0);
    let (eof, at) = closes.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(eof);
    let elapsed = at.saturating_duration_since(cancelled);
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[test]
fn a_cancelled_stream_releases_its_connection_at_once() {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
    assert_cancel_releases_connection("cancel-releases-stream", head);
}

/// The backend is still processing the prompt: it sent no response yet.
#[test]
fn a_cancelled_send_releases_its_connection_at_once() {
    assert_cancel_releases_connection("cancel-releases-send", "");
}

/// A loopback listener whose accept queue is full, so a connect to it gets no answer, and the
/// connections filling it.
fn unanswering_listener() -> (TcpListener, Vec<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let filling = fill_accept_queue(&listener);
    (listener, filling)
}

/// Connect to `listener` until its accept queue is full, returning the connections filling it.
fn fill_accept_queue(listener: &TcpListener) -> Vec<TcpStream> {
    let address = listener.local_addr().unwrap();
    let mut filling = Vec::new();
    while let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) {
        filling.push(stream);
        assert!(filling.len() < 10_000, "the accept queue never filled");
    }
    filling
}

#[test]
fn stop_ends_a_waiting_gate_without_re_creating_its_endpoint() {
    let runtime = runtime("stop-waiting-gate", None);
    let (listener, _filling) = unanswering_listener();
    let url = url(listener.local_addr().unwrap().port());
    let stop = AtomicBool::new(false);
    let (result, elapsed) = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            runtime.stop();
        });
        timed(|| runtime.claim_endpoint(&url, Gate::Wait(Duration::from_secs(30), &stop)))
    });
    assert!(matches!(result, Err(Error::EndpointUnavailable { .. })));
    assert!(elapsed < Duration::from_secs(1));
    assert!(runtime.transport_status().endpoints.is_empty());
}

/// A request cancelled while its backend holds the connect, its accept queue full, sends
/// nothing once the backend accepts the connection.
#[test]
fn a_request_cancelled_while_connecting_sends_nothing_once_connected() {
    let runtime = runtime("cancel-while-connecting", None);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.claim_endpoint(&url(port), Gate::Immediate).unwrap();
    // The probe the gate ran is the first connection queued.
    let _probe = listener.accept().unwrap();
    let filling = fill_accept_queue(&listener);
    let fillers: Vec<_> = filling
        .iter()
        .map(|stream| stream.local_addr().unwrap())
        .collect();
    let request = request(port, 300);
    let (result, elapsed) = thread::scope(|scope| {
        let send = scope.spawn(|| timed(|| runtime.send_request(&request)));
        thread::sleep(Duration::from_millis(300));
        request.cancel();
        send.join().unwrap()
    });
    assert!(result.unwrap().is_none());
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut drained = Vec::new();
    let mut connection = loop {
        assert!(
            Instant::now() < deadline,
            "the cancelled request never connected"
        );
        match listener.accept() {
            Ok((stream, peer)) if fillers.contains(&peer) => drained.push(stream),
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("{error}"),
        }
    };
    connection.set_nonblocking(false).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut sent = Vec::new();
    connection.read_to_end(&mut sent).unwrap();
    assert_eq!(String::from_utf8_lossy(&sent), "");
}
