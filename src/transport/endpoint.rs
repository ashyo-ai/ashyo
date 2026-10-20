use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::{info, warn};
use ureq::http::Uri;

use super::{Error, Result};

const PROBE_BACKOFF_BASE: u64 = 1;

const PROBE_BACKOFF_CAP: u64 = 30;

const FRESHNESS: u64 = 10_000;

pub(crate) const IMMEDIATE_GATE: Duration = Duration::from_secs(3);

pub(crate) const GATED_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) const WAIT_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Unverified,
    Probing,
    Connected,
    Refused,
    NoAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Refused,
    Dns,
    HostUnreachable,
    NoAnswer,
}

impl Cause {
    fn is_hard(self) -> bool {
        matches!(self, Cause::Refused | Cause::Dns | Cause::HostUnreachable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Connected,
    Failed(Cause, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointReport {
    pub label: String,
    pub status: Status,
    pub cause_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportStatus {
    pub endpoints: Vec<EndpointReport>,
}

pub(crate) enum GateStep {
    Pass,
    Stopped,
    Fail(Error),
    Wait(Option<u64>),
}

pub fn probe_backoff(attempt: u32) -> u64 {
    let factor = 1u64.checked_shl(attempt.saturating_sub(1)).unwrap_or(u64::MAX);
    PROBE_BACKOFF_BASE.saturating_mul(factor).min(PROBE_BACKOFF_CAP)
}

pub(crate) fn label(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

pub(crate) fn address(url: &str) -> Result<(String, u16)> {
    let invalid = || Error::InvalidUrl(url.to_owned());
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let host = uri.host().filter(|host| !host.is_empty()).ok_or_else(invalid)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = match (uri.port_u16(), uri.scheme_str()) {
        (Some(port), _) => port,
        (None, Some("http")) => 80,
        (None, Some("https")) => 443,
        _ => return Err(invalid()),
    };
    Ok((host.to_owned(), port))
}

fn probe_failure(error: &io::Error) -> Verdict {
    match error.kind() {
        io::ErrorKind::ConnectionRefused => Verdict::Failed(Cause::Refused, "connection refused".to_owned()),
        io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
            Verdict::Failed(Cause::HostUnreachable, "host unreachable".to_owned())
        }
        io::ErrorKind::TimedOut => Verdict::Failed(Cause::NoAnswer, "no answer".to_owned()),
        _ => Verdict::Failed(Cause::NoAnswer, error.to_string()),
    }
}

pub(crate) fn run_probe(host: &str, port: u16) -> Verdict {
    let addresses: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(addresses) => addresses.collect(),
        Err(_) => Vec::new(),
    };
    let mut verdict = Verdict::Failed(Cause::Dns, format!("cannot resolve host {host}"));
    for address in addresses {
        match TcpStream::connect_timeout(&address, GATED_CONNECT_TIMEOUT) {
            Ok(_) => return Verdict::Connected,
            Err(error) => verdict = probe_failure(&error),
        }
    }
    verdict
}

#[derive(Debug, Clone, Default)]
pub struct Endpoint {
    label: String,
    status: Status,
    cause_message: Option<String>,
    attempt: u32,
    probe_token: u64,
    next_probe_at: Option<u64>,
    last_result_at: Option<u64>,
    last_connected_at: Option<u64>,
}

impl Endpoint {
    pub fn new(host: &str, port: u16) -> Endpoint {
        Endpoint { label: label(host, port), ..Endpoint::default() }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn report_probe_result(&mut self, token: u64, verdict: Verdict, now: u64) {
        if token != self.probe_token {
            return;
        }
        self.last_result_at = Some(now);
        match verdict {
            Verdict::Connected => self.connect(now),
            Verdict::Failed(cause, message) => {
                self.attempt += 1;
                let backoff = probe_backoff(self.attempt);
                warn!("{} failed probe {} ({message}); the next is due in {backoff} s", self.label, self.attempt);
                self.set_status(if cause.is_hard() { Status::Refused } else { Status::NoAnswer });
                self.cause_message = Some(message);
                self.next_probe_at = Some(now + 1000 * backoff);
            }
        }
    }

    fn set_status(&mut self, status: Status) {
        if status != self.status {
            info!("{} is {status:?}, was {:?}", self.label, self.status);
            self.status = status;
        }
    }

    fn connect(&mut self, now: u64) {
        self.set_status(Status::Connected);
        self.cause_message = None;
        self.attempt = 0;
        self.next_probe_at = None;
        self.last_connected_at = Some(now);
    }

    fn launch_probe(&mut self) -> u64 {
        self.probe_token += 1;
        self.set_status(Status::Probing);
        self.probe_token
    }

    fn ensure_probe_scheduled(&mut self, now: u64, override_backoff: bool) -> Option<u64> {
        let due = override_backoff || self.next_probe_at.is_none_or(|at| now >= at);
        (self.status != Status::Probing && due).then(|| self.launch_probe())
    }

    fn stale_result(&self, now: u64) -> bool {
        self.last_result_at.is_none_or(|at| now.saturating_sub(at) > FRESHNESS)
    }

    fn fresh(&self, now: u64) -> bool {
        self.last_connected_at.is_some_and(|at| now.saturating_sub(at) <= FRESHNESS)
    }

    fn hard_failure(&self, since: u64) -> bool {
        self.status == Status::Refused && self.last_result_at.is_some_and(|at| at >= since)
    }

    fn refused(&self) -> Error {
        Error::EndpointRefused { label: self.label.clone(), message: self.cause_message.clone() }
    }

    fn unavailable(&self, seconds: u64) -> Error {
        Error::EndpointUnavailable { label: self.label.clone(), message: self.cause_message.clone(), seconds }
    }

    pub(crate) fn deadline_error(&self, seconds: u64, hard_fail_only: bool) -> Error {
        if hard_fail_only && self.status == Status::Refused { self.refused() } else { self.unavailable(seconds) }
    }

    pub(crate) fn gate_step(
        &mut self,
        now: u64,
        start: u64,
        seconds: u64,
        hard_fail_only: bool,
        cancelled: bool,
    ) -> GateStep {
        if self.fresh(now) {
            GateStep::Pass
        } else if cancelled {
            GateStep::Stopped
        } else if self.hard_failure(start.saturating_sub(FRESHNESS)) {
            GateStep::Fail(self.refused())
        } else if now >= start + 1000 * seconds {
            GateStep::Fail(self.deadline_error(seconds, hard_fail_only))
        } else {
            let stale = self.stale_result(now);
            GateStep::Wait(self.ensure_probe_scheduled(now, stale))
        }
    }

    pub(crate) fn record_success(&mut self, now: u64) {
        self.connect(now);
    }

    pub(crate) fn note_failure(&mut self, now: u64) -> Option<u64> {
        if self.status == Status::Connected {
            self.set_status(Status::Unverified);
        }
        self.ensure_probe_scheduled(now, true)
    }

    pub(crate) fn note_stalled(&mut self, seconds: u64, now: u64) {
        let plural = if seconds == 1 { "" } else { "s" };
        self.set_status(Status::Unverified);
        self.cause_message = Some(format!("no data for {seconds} second{plural}; the request was aborted"));
        self.last_result_at = Some(now);
    }

    pub fn report(&self) -> EndpointReport {
        EndpointReport { label: self.label.clone(), status: self.status, cause_message: self.cause_message.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_probe_result_sets_the_status_and_backoff() {
        let backoffs: Vec<u64> = (1..=7).map(probe_backoff).collect();
        assert_eq!(backoffs, [1, 2, 4, 8, 16, 30, 30]);
        let mut endpoint = Endpoint::new("127.0.0.1", 65000);
        let refused = || Verdict::Failed(Cause::Refused, "refused".to_owned());
        endpoint.report_probe_result(endpoint.probe_token + 1, refused(), 500);
        assert_eq!(endpoint.status, Status::Unverified, "a stale result is discarded");
        assert_eq!(endpoint.last_result_at, None);
        endpoint.report_probe_result(endpoint.probe_token, refused(), 1000);
        assert_eq!(endpoint.status, Status::Refused);
        assert_eq!(endpoint.attempt, 1);
        assert_eq!(endpoint.next_probe_at, Some(2000));
        endpoint.report_probe_result(endpoint.probe_token, refused(), 2000);
        assert_eq!(endpoint.attempt, 2);
        assert_eq!(endpoint.next_probe_at, Some(4000));
        let silent = Verdict::Failed(Cause::NoAnswer, "no answer".to_owned());
        endpoint.report_probe_result(endpoint.probe_token, silent, 4000);
        assert_eq!(endpoint.status, Status::NoAnswer);
        endpoint.report_probe_result(endpoint.probe_token, Verdict::Connected, 6000);
        assert_eq!(endpoint.status, Status::Connected);
        assert_eq!(endpoint.attempt, 0);
        assert_eq!(endpoint.next_probe_at, None);
    }
}
