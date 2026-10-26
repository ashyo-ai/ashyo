use std::io::Read;
use std::time::Duration;

use super::{Error, Network, Request, Stop};

pub(crate) enum Reply<T> {
    Ok(T),
    Rejected { status: u16, body: String },
    Failed(Error),
}

fn send(network: &dyn Network, request: &Request, stop: &Stop) -> Reply<String> {
    let response = match network.call(request, stop) {
        Ok(response) => response,
        Err(error) => return Reply::Failed(error),
    };
    if response.status >= 400 {
        return Reply::Rejected { status: response.status, body: response.body };
    }
    Reply::Ok(response.body)
}

pub(crate) fn get(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = Request::call("GET", url, sent.to_vec(), String::new(), read_timeout);
    send(network, &request, stop)
}

pub(crate) fn post(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    content: &str,
    read_timeout: Duration,
    stop: &Stop,
) -> Reply<String> {
    let request = Request::call("POST", url, sent.to_vec(), content.to_owned(), read_timeout);
    send(network, &request, stop)
}

pub(crate) fn post_stream(network: &dyn Network, request: &Request) -> Reply<Box<dyn Read + Send>> {
    match network.stream(request, &request.stop) {
        Ok(body) => Reply::Ok(body),
        Err(Error::RequestFailed { status, body, .. }) => Reply::Rejected { status, body },
        Err(error) => Reply::Failed(error),
    }
}
