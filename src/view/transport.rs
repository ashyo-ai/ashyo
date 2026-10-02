use crate::transport::{EndpointReport, Status, TransportStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportView {
    pub endpoints: Vec<EndpointView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointView {
    pub label: String,
    pub status: Status,
    pub cause: Option<String>,
}

impl EndpointView {
    fn new(report: &EndpointReport) -> EndpointView {
        EndpointView { label: report.label.clone(), status: report.status, cause: report.cause_message.clone() }
    }
}

impl From<&TransportStatus> for TransportView {
    fn from(status: &TransportStatus) -> TransportView {
        TransportView { endpoints: status.endpoints.iter().map(EndpointView::new).collect() }
    }
}
