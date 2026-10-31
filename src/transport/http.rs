use std::time::Duration;

use super::{Error, Network, Request, Result, Stop};

fn send(network: &dyn Network, request: &Request, stop: &Stop) -> Result<String> {
    let response = network.call(request, stop)?;
    if response.status >= 400 {
        return Err(Error::RequestFailed { message: String::new(), status: response.status, body: response.body });
    }
    Ok(response.body)
}

pub(crate) fn get(
    network: &dyn Network,
    url: &str,
    sent: &[(String, String)],
    read_timeout: Duration,
    stop: &Stop,
) -> Result<String> {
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
) -> Result<String> {
    let request = Request::call("POST", url, sent.to_vec(), content.to_owned(), read_timeout);
    send(network, &request, stop)
}
