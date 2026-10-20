use std::io::Read;
use std::time::{Duration, Instant};

use log::{debug, trace};
use strum::IntoStaticStr;

use super::{Error, Network, Request, Stop};

pub(crate) enum Reply<T> {
    Ok(T),
    Rejected { status: u16, body: String },
    TimedOut,
    Failed(String),
    Broken(Error),
}

const SECRET_BODY_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum ContentType {
    #[strum(serialize = "application/json")]
    Json,
    #[strum(serialize = "application/x-www-form-urlencoded")]
    Form,
}

impl ContentType {
    pub(crate) fn mime(self) -> &'static str {
        self.into()
    }
}

fn classify<T>(error: Error) -> Reply<T> {
    match error {
        Error::Stalled => Reply::TimedOut,
        Error::Transport(message) => Reply::Failed(message),
        error => Reply::Broken(error),
    }
}

struct Call<'a> {
    method: &'static str,
    url: &'a str,
    start: Instant,
}

impl<'a> Call<'a> {
    fn start(request: &'a Request) -> Call<'a> {
        Call { method: request.method, url: &request.url, start: Instant::now() }
    }

    fn log(&self, status: Option<u16>) {
        let (method, url) = (self.method, self.url);
        let elapsed = self.start.elapsed().as_secs_f64();
        match status {
            Some(status) => debug!("{method} {url} answered {status} in {elapsed:.3} s"),
            None => debug!("{method} {url} got no answer after {elapsed:.3} s"),
        }
    }

    fn rejected<T>(&self, status: u16, body: String) -> Reply<T> {
        trace!("{} {} rejected with body: {body}", self.method, self.url);
        Reply::Rejected { status, body }
    }
}

fn send<T>(
    network: &dyn Network,
    request: &Request,
    stop: &Stop,
    rejecting: bool,
    read: impl FnOnce(&Call, u16, String) -> T,
) -> Reply<T> {
    let call = Call::start(request);
    let response = match network.call(request, stop) {
        Ok(response) => response,
        Err(error) => {
            call.log(None);
            return classify(error);
        }
    };
    let status = response.status;
    call.log(Some(status));
    if rejecting && status >= 400 {
        return call.rejected(status, response.body);
    }
    Reply::Ok(read(&call, status, response.body))
}

fn read_logged(call: &Call, body: String) -> String {
    trace!("{} {} answered with body: {body}", call.method, call.url);
    body
}

pub(crate) fn get(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = Request::call("GET", url, sent.to_vec(), (ContentType::Json, String::new()), read_timeout);
    send(network, &request, stop, true, |call, _, body| read_logged(call, body))
}

pub(crate) fn post(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    (content_type, content): (ContentType, &str),
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    trace!("POST {url} sends body: {content}");
    let request = Request::call("POST", url, sent.to_vec(), (content_type, content.to_owned()), read_timeout);
    send(network, &request, stop, true, |call, _, body| read_logged(call, body))
}

pub(crate) fn post_stream(network: &dyn Network, request: &Request) -> Reply<Box<dyn Read + Send>> {
    trace!("POST {} sends body: {}", request.url, request.prompt);
    let call = Call::start(request);
    match network.stream(request, &request.stop) {
        Ok(body) => {
            debug!("{} {} answered in {:.3} s", call.method, call.url, call.start.elapsed().as_secs_f64());
            Reply::Ok(body)
        }
        Err(Error::RequestFailed { status, body, .. }) => {
            call.log(Some(status));
            call.rejected(status, body)
        }
        Err(error) => {
            call.log(None);
            classify(error)
        }
    }
}

pub(crate) fn post_secret(
    network: &dyn Network,
    url: &str,
    (content_type, content): (ContentType, &str),
    timeout: Duration,
    stop: &Stop,
) -> Reply<(u16, String)> {
    let request = Request::call("POST", url, Vec::new(), (content_type, content.to_owned()), timeout);
    let request = Request { limit: SECRET_BODY_LIMIT, ..request };
    send(network, &request, stop, false, |_, status, body| (status, body))
}
