use std::io;

use super::endpoint::Cause;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The URL has no host, or no port and a scheme without a default one.
    #[error("Invalid URL {0:?}.")]
    InvalidUrl(String),
    /// A probe's hard failure: refused, unresolvable, or unreachable.
    #[error("{label} is not accepting connections ({}). Is the server running?", .message.as_deref().unwrap_or("connection refused"))]
    EndpointRefused { label: String, cause: Option<Cause>, message: Option<String> },
    /// No connection accepted before the gate's deadline.
    #[error("{label} did not accept a connection within {seconds} second{}{}.", plural(.seconds), parenthesized(.message))]
    EndpointUnavailable { label: String, cause: Option<Cause>, message: Option<String>, seconds: u64 },
    /// A 4xx or 5xx status; the message is the caller's, parsed from a JSON body, or the provider
    /// answering the status.
    #[error("{message}")]
    RequestFailed {
        message: String,
        status: u16,
        /// The response body as it came.
        body: String,
    },
    #[error("HTTP request to {label} timed out.")]
    Timeout { label: String },
    /// Name resolution, a socket error, or no route.
    #[error("HTTP transport error: {0:?}")]
    Transport(String),
    #[error("{0}")]
    Http(#[source] ureq::Error),
    /// The call's worker produced nothing within the read timeout, so the call was abandoned.
    #[error("HTTP request timed out.")]
    Stalled,
    #[error("Request timed out.")]
    Read(#[source] io::Error),
    #[error("Error: {0}")]
    Stream(String),
    #[error("Failed to decode JSON: {0}")]
    Decode(#[source] serde_json::Error),
}

fn plural(seconds: &u64) -> &'static str {
    if *seconds == 1 { "" } else { "s" }
}

fn parenthesized(message: &Option<String>) -> String {
    message.as_ref().map_or_else(String::new, |message| format!(" ({message})"))
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
