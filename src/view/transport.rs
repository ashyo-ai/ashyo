//! Transport status and how an endpoint displays.

use serde::Serialize;

use crate::transport::{EndpointReport, Status, TransportStatus};

/// Whether the detail counts the seconds since its anchor or until it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Since,
    Until,
}

/// `now` is in milliseconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransportView {
    pub now: u64,
    pub endpoints: Vec<EndpointView>,
}

/// `{seconds}` in `detail_template` counts from `now` to `detail_anchor`; all three null if none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EndpointView {
    pub label: String,
    pub status: Status,
    pub status_label: &'static str,
    /// Why it is not connected.
    pub cause: Option<String>,
    pub attempt: u32,
    pub detail_template: Option<&'static str>,
    pub detail_anchor: Option<u64>,
    pub detail_direction: Option<Direction>,
    pub last_activity_at: Option<u64>,
}

impl EndpointView {
    fn new(report: &EndpointReport) -> EndpointView {
        let (status_label, detail) = match report.status {
            Status::Connected => (
                "Connected",
                Some((
                    "verified {seconds}s ago",
                    report.last_connected_at,
                    Direction::Since,
                )),
            ),
            Status::Probing => (
                "Checking",
                Some((
                    "waiting {seconds}s for an answer",
                    report.probe_started_at,
                    Direction::Since,
                )),
            ),
            Status::Refused => (
                "Refused",
                Some((
                    "next check in {seconds}s",
                    report.next_probe_at,
                    Direction::Until,
                )),
            ),
            Status::NoAnswer => (
                "No answer",
                Some((
                    "next check in {seconds}s",
                    report.next_probe_at,
                    Direction::Until,
                )),
            ),
            Status::Unverified => ("Not connected", None),
        };
        let detail = detail.and_then(|(template, anchor, direction)| {
            anchor.map(|anchor| (template, anchor, direction))
        });
        EndpointView {
            label: report.label.clone(),
            status: report.status,
            status_label,
            cause: report.cause_message.clone(),
            attempt: report.attempt,
            detail_template: detail.map(|(template, _, _)| template),
            detail_anchor: detail.map(|(_, anchor, _)| anchor),
            detail_direction: detail.map(|(_, _, direction)| direction),
            last_activity_at: report.last_activity_at,
        }
    }
}

impl From<&TransportStatus> for TransportView {
    fn from(status: &TransportStatus) -> TransportView {
        TransportView {
            now: status.now,
            endpoints: status.endpoints.iter().map(EndpointView::new).collect(),
        }
    }
}
