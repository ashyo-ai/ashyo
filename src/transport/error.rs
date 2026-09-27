//! Transport errors.

use std::fmt;
use std::io;

use super::endpoint::Cause;

/// An error raised while claiming an endpoint or making a call through it.
#[derive(Debug)]
pub enum Error {
    /// The URL has no host, or no port and a scheme without a default one.
    InvalidUrl(String),
    /// The endpoint answered a probe with a hard failure: refused, unresolvable, or unreachable.
    EndpointRefused {
        label: String,
        cause: Option<Cause>,
        message: Option<String>,
    },
    /// The endpoint did not accept a connection before the gate's deadline.
    EndpointUnavailable {
        label: String,
        cause: Option<Cause>,
        message: Option<String>,
        seconds: u64,
    },
    /// The server answered with a 4xx or 5xx status; the message is the caller's, or the one it
    /// parsed from the response body.
    RequestFailed { message: String, status: u16 },
    /// Connecting to, or receiving from, the endpoint hit a timeout.
    Timeout { label: String },
    /// The connection failed: name resolution, a socket error, or no route.
    Transport(String),
    /// Any other failure of the HTTP client.
    Http(ureq::Error),
    /// The call's worker produced nothing within the read timeout, so the call was abandoned.
    Stalled,
    /// Reading a streamed response body failed.
    Read(io::Error),
    /// A stream event carried an error.
    Stream(String),
    /// A stream event is not JSON.
    Decode(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidUrl(url) => write!(f, "Invalid URL {url:?}."),
            Error::EndpointRefused { label, message, .. } => write!(
                f,
                "{label} is not accepting connections ({}). Is the server running?",
                message.as_deref().unwrap_or("connection refused")
            ),
            Error::EndpointUnavailable {
                label,
                message,
                seconds,
                ..
            } => {
                let plural = if *seconds == 1 { "" } else { "s" };
                write!(
                    f,
                    "{label} did not accept a connection within {seconds} second{plural}"
                )?;
                if let Some(message) = message {
                    write!(f, " ({message})")?;
                }
                write!(f, ".")
            }
            Error::RequestFailed { message, .. } => write!(f, "{message}"),
            Error::Timeout { label } => write!(f, "HTTP request to {label} timed out."),
            Error::Transport(message) => write!(f, "HTTP transport error: {message:?}"),
            Error::Http(error) => error.fmt(f),
            Error::Stalled => write!(f, "HTTP request timed out."),
            Error::Read(_) => write!(f, "Request timed out."),
            Error::Stream(message) => write!(f, "Error: {message}"),
            Error::Decode(error) => write!(f, "Failed to decode JSON: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Http(error) => Some(error),
            Error::Read(error) => Some(error),
            Error::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// The transport result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
