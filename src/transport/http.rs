use std::io::Read;
use std::time::Duration;

use strum::IntoStaticStr;

use super::{Error, Network, Request, Stop};

pub(crate) enum Reply<T> {
    Ok(T),
    Rejected { status: u16, body: String },
    TimedOut,
    Failed(Error),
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
        error @ (Error::Transport(_) | Error::EndpointRefused { .. }) => Reply::Failed(error),
        error => Reply::Broken(error),
    }
}

fn send<T>(
    network: &dyn Network,
    request: &Request,
    stop: &Stop,
    rejecting: bool,
    read: impl FnOnce(u16, String) -> T,
) -> Reply<T> {
    let response = match network.call(request, stop) {
        Ok(response) => response,
        Err(error) => return classify(error),
    };
    if rejecting && response.status >= 400 {
        return Reply::Rejected { status: response.status, body: response.body };
    }
    Reply::Ok(read(response.status, response.body))
}

pub(crate) fn get(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = Request::call("GET", url, sent.to_vec(), (ContentType::Json, String::new()), read_timeout);
    send(network, &request, stop, true, |_, body| body)
}

pub(crate) fn post(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    (content_type, content): (ContentType, &str),
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = Request::call("POST", url, sent.to_vec(), (content_type, content.to_owned()), read_timeout);
    send(network, &request, stop, true, |_, body| body)
}

pub(crate) fn post_stream(network: &dyn Network, request: &Request) -> Reply<Box<dyn Read + Send>> {
    match network.stream(request, &request.stop) {
        Ok(body) => Reply::Ok(body),
        Err(Error::RequestFailed { status, body, .. }) => Reply::Rejected { status, body },
        Err(error) => classify(error),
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
    send(network, &request, stop, false, |status, body| (status, body))
}
