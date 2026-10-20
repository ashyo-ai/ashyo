use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid URL {0:?}.")]
    InvalidUrl(String),
    #[error("{label} is not accepting connections ({}). Is the server running?", .message.as_deref().unwrap_or("connection refused"))]
    EndpointRefused { label: String, message: Option<String> },
    #[error("{label} did not accept a connection within {seconds} second{}{}.", plural(*.seconds), parenthesized(.message.as_deref()))]
    EndpointUnavailable { label: String, message: Option<String>, seconds: u64 },
    #[error("{message}")]
    RequestFailed { message: String, status: u16, body: String },
    #[error("HTTP transport error: {0:?}")]
    Transport(String),
    #[error("{0}")]
    Http(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("HTTP request timed out.")]
    Stalled,
    #[error("The response was cut off.")]
    Read(#[source] io::Error),
    #[error("The response was not valid text.")]
    NotText(#[source] std::str::Utf8Error),
    #[error("Error: {0}")]
    Stream(String),
    #[error("The request was cancelled.")]
    Cancelled,
    #[error("Failed to decode JSON: {0}")]
    Decode(serde_json::Error),
}

fn plural(seconds: u64) -> &'static str {
    if seconds == 1 { "" } else { "s" }
}

fn parenthesized(message: Option<&str>) -> String {
    message.map_or_else(String::new, |message| format!(" ({message})"))
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
