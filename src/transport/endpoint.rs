//! Endpoints: each remote address the backend dials, refused until a connect is observed.
//!
//! An endpoint's state changes only on an observed connect: a probe's verdict, or a call that
//! reached the server. Every wait is visible on it: the attempt, when a probe started, and when
//! the next one is due. Each change of an endpoint's status is logged at `info`, and each failed
//! probe at `warn`.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::{info, warn};
use serde::Serialize;
use ureq::http::Uri;

use super::{Error, Result};

/// The first probe backoff, in seconds.
const PROBE_BACKOFF_BASE: u64 = 1;

/// The longest probe backoff, in seconds.
const PROBE_BACKOFF_CAP: u64 = 30;

/// How long a connect or probe result stays current, in milliseconds.
const FRESHNESS: u64 = 10_000;

/// How long a metadata call's gate waits for its endpoint.
pub(crate) const IMMEDIATE_GATE: Duration = Duration::from_secs(3);

/// The connect timeout of a gated call, and of a probe.
pub(crate) const GATED_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a gate or a call's wait sleeps between checks, and the longest slice a cancellable
/// call's socket read waits before it checks whether its request was cancelled.
pub(crate) const WAIT_INTERVAL: Duration = Duration::from_millis(100);

/// How long after its last use a polled endpoint is still probed, in milliseconds.
const POLL_INTEREST: u64 = 600_000;

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// Where an endpoint stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// No connect has been observed, or the last one is in doubt.
    Unverified,
    /// A probe is running.
    Probing,
    /// A connect was observed.
    Connected,
    /// The last probe failed hard: refused, unresolvable, or unreachable.
    Refused,
    /// The last probe got no answer.
    NoAnswer,
}

/// Why an endpoint is not connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Refused,
    Dns,
    HostUnreachable,
    NoAnswer,
    /// A call through it received nothing within the read timeout.
    Stalled,
}

impl Cause {
    fn is_hard(self) -> bool {
        matches!(self, Cause::Refused | Cause::Dns | Cause::HostUnreachable)
    }
}

/// A probe's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Connected,
    Failed(Cause, String),
}

/// What an endpoint shows: its status, why, and its waits, each a time in milliseconds since the
/// Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointReport {
    pub label: String,
    pub status: Status,
    pub cause: Option<Cause>,
    pub cause_message: Option<String>,
    pub attempt: u32,
    pub probe_started_at: Option<u64>,
    pub next_probe_at: Option<u64>,
    pub last_connected_at: Option<u64>,
    pub last_activity_at: Option<u64>,
}

/// Every endpoint's report, sorted by label, and the time they were taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportStatus {
    pub now: u64,
    pub endpoints: Vec<EndpointReport>,
}

/// What one pass of a gate decided.
pub(crate) enum GateStep {
    /// The endpoint connected recently: the call may go.
    Pass,
    /// The gate was cancelled.
    Stopped,
    Fail(Error),
    /// Wait for a change, having launched the probe with this token, if any.
    Wait(Option<u64>),
}

/// The seconds to wait after the `attempt`th failed probe: doubling from 1, capped at 30.
pub fn probe_backoff(attempt: u32) -> u64 {
    let factor = 1u64
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u64::MAX);
    PROBE_BACKOFF_BASE
        .saturating_mul(factor)
        .min(PROBE_BACKOFF_CAP)
}

/// The host and port of `url`, the port defaulting by scheme.
pub(crate) fn address(url: &str) -> Result<(String, u16)> {
    let invalid = || Error::InvalidUrl(url.to_owned());
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let host = uri
        .host()
        .filter(|host| !host.is_empty())
        .ok_or_else(invalid)?;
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
        io::ErrorKind::ConnectionRefused => {
            Verdict::Failed(Cause::Refused, "connection refused".to_owned())
        }
        io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
            Verdict::Failed(Cause::HostUnreachable, "host unreachable".to_owned())
        }
        io::ErrorKind::TimedOut => Verdict::Failed(Cause::NoAnswer, "no answer".to_owned()),
        _ => Verdict::Failed(Cause::NoAnswer, error.to_string()),
    }
}

/// Resolve `host` and connect to each of its addresses in turn, closing the first that
/// connects: connected, or the last address's failure.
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

/// One remote address.
#[derive(Debug, Clone)]
pub struct Endpoint {
    label: String,
    status: Status,
    cause: Option<Cause>,
    cause_message: Option<String>,
    attempt: u32,
    probe_token: u64,
    probe_started_at: Option<u64>,
    next_probe_at: Option<u64>,
    last_result_at: Option<u64>,
    last_connected_at: Option<u64>,
    last_used_at: Option<u64>,
    last_activity_at: Option<u64>,
}

impl Endpoint {
    /// An unverified endpoint for `host` and `port`, labeled `host:port`.
    pub fn new(host: &str, port: u16) -> Endpoint {
        Endpoint {
            label: format!("{host}:{port}"),
            status: Status::Unverified,
            cause: None,
            cause_message: None,
            attempt: 0,
            probe_token: 0,
            probe_started_at: None,
            next_probe_at: None,
            last_result_at: None,
            last_connected_at: None,
            last_used_at: None,
            last_activity_at: None,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// The failed probes since the last connect.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The token of the latest probe launched; only its verdict is applied.
    pub fn probe_token(&self) -> u64 {
        self.probe_token
    }

    pub fn next_probe_at(&self) -> Option<u64> {
        self.next_probe_at
    }

    pub fn last_result_at(&self) -> Option<u64> {
        self.last_result_at
    }

    /// Apply the verdict of the probe with `token` at `now`, unless a later probe superseded
    /// it. A connect clears the cause and the attempts; a failure counts an attempt and
    /// schedules the next probe after its backoff.
    pub fn report_probe_result(&mut self, token: u64, verdict: Verdict, now: u64) {
        if token != self.probe_token {
            return;
        }
        self.last_result_at = Some(now);
        self.probe_started_at = None;
        match verdict {
            Verdict::Connected => self.connect(now),
            Verdict::Failed(cause, message) => {
                self.attempt += 1;
                let backoff = probe_backoff(self.attempt);
                warn!(
                    "{} failed probe {} ({message}); the next is due in {backoff} s",
                    self.label, self.attempt
                );
                self.set_status(if cause.is_hard() {
                    Status::Refused
                } else {
                    Status::NoAnswer
                });
                self.cause = Some(cause);
                self.cause_message = Some(message);
                self.next_probe_at = Some(now + 1000 * backoff);
            }
        }
    }

    /// Change the status, logging a change.
    fn set_status(&mut self, status: Status) {
        if status != self.status {
            info!("{} is {status:?}, was {:?}", self.label, self.status);
            self.status = status;
        }
    }

    fn connect(&mut self, now: u64) {
        self.set_status(Status::Connected);
        self.cause = None;
        self.cause_message = None;
        self.attempt = 0;
        self.next_probe_at = None;
        self.last_connected_at = Some(now);
    }

    /// Start a probe: returns its token, for the supervisor to run it under.
    fn launch_probe(&mut self, now: u64) -> u64 {
        self.probe_token += 1;
        self.set_status(Status::Probing);
        self.probe_started_at = Some(now);
        self.probe_token
    }

    /// Launch a probe unless one is running or the backoff has not passed, which
    /// `override_backoff` ignores. Returns the launched probe's token.
    fn ensure_probe_scheduled(&mut self, now: u64, override_backoff: bool) -> Option<u64> {
        let due = override_backoff || self.next_probe_at.is_none_or(|at| now >= at);
        (self.status != Status::Probing && due).then(|| self.launch_probe(now))
    }

    fn stale_result(&self, now: u64) -> bool {
        self.last_result_at
            .is_none_or(|at| now.saturating_sub(at) > FRESHNESS)
    }

    fn fresh(&self, now: u64) -> bool {
        self.last_connected_at
            .is_some_and(|at| now.saturating_sub(at) <= FRESHNESS)
    }

    fn hard_failure(&self, since: u64) -> bool {
        self.status == Status::Refused && self.last_result_at.is_some_and(|at| at >= since)
    }

    fn refused(&self) -> Error {
        Error::EndpointRefused {
            label: self.label.clone(),
            cause: self.cause,
            message: self.cause_message.clone(),
        }
    }

    fn unavailable(&self, seconds: u64) -> Error {
        Error::EndpointUnavailable {
            label: self.label.clone(),
            cause: self.cause,
            message: self.cause_message.clone(),
            seconds,
        }
    }

    /// The failure of a gate of `seconds` that ends without a connect: refused if
    /// `hard_fail_only` and the endpoint is refused, else unavailable.
    pub(crate) fn deadline_error(&self, seconds: u64, hard_fail_only: bool) -> Error {
        if hard_fail_only && self.status == Status::Refused {
            self.refused()
        } else {
            self.unavailable(seconds)
        }
    }

    /// One pass of a gate that started at `start` and waits until `deadline`: pass if the
    /// endpoint connected recently; stop if `cancelled`; fail on a hard failure since 10 s before
    /// the gate started, or at the deadline, refused if `hard_fail_only` and the endpoint is
    /// refused, else unavailable; otherwise probe if none is running and the backoff has passed,
    /// or regardless if the last result is stale, and wait.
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

    /// Mark a call as using the endpoint.
    pub(crate) fn touch(&mut self, now: u64) {
        self.last_used_at = Some(now);
    }

    /// A call reached the server: the endpoint is connected.
    pub(crate) fn record_success(&mut self, now: u64) {
        self.connect(now);
        self.last_activity_at = Some(now);
    }

    /// A call received data.
    pub(crate) fn record_activity(&mut self, now: u64) {
        self.last_activity_at = Some(now);
    }

    /// A call failed to connect or receive: a connected endpoint is in doubt, and a probe is
    /// launched unless one is running. Returns the launched probe's token.
    pub(crate) fn note_failure(&mut self, now: u64) -> Option<u64> {
        if self.status == Status::Connected {
            self.set_status(Status::Unverified);
        }
        self.ensure_probe_scheduled(now, true)
    }

    /// A call received nothing for `seconds` and was abandoned.
    pub(crate) fn note_stalled(&mut self, seconds: u64, now: u64) {
        let plural = if seconds == 1 { "" } else { "s" };
        self.set_status(Status::Unverified);
        self.cause = Some(Cause::Stalled);
        self.cause_message = Some(format!(
            "no data for {seconds} second{plural}; the request was aborted"
        ));
        self.last_result_at = Some(now);
    }

    /// Launch a probe if the endpoint is neither connected nor probing, was used within the
    /// last 10 minutes, and its backoff has passed. Returns the launched probe's token.
    pub(crate) fn poll(&mut self, now: u64) -> Option<u64> {
        let interested = self
            .last_used_at
            .is_some_and(|used| now.saturating_sub(used) <= POLL_INTEREST);
        let idle = !matches!(self.status, Status::Connected | Status::Probing);
        if idle && interested {
            self.ensure_probe_scheduled(now, false)
        } else {
            None
        }
    }

    pub fn report(&self) -> EndpointReport {
        EndpointReport {
            label: self.label.clone(),
            status: self.status,
            cause: self.cause,
            cause_message: self.cause_message.clone(),
            attempt: self.attempt,
            probe_started_at: self.probe_started_at,
            next_probe_at: self.next_probe_at,
            last_connected_at: self.last_connected_at,
            last_activity_at: self.last_activity_at,
        }
    }
}
