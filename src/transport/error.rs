use std::fmt;
use std::io;

use super::endpoint::Cause;

#[derive(Debug)]
pub enum Error {
    /// The URL has no host, or no port and a scheme without a default one.
    InvalidUrl(String),
    /// A probe's hard failure: refused, unresolvable, or unreachable.
    EndpointRefused {
        label: String,
        cause: Option<Cause>,
        message: Option<String>,
    },
    /// No connection accepted before the gate's deadline.
    EndpointUnavailable {
        label: String,
        cause: Option<Cause>,
        message: Option<String>,
        seconds: u64,
    },
    /// A 4xx or 5xx status; the message is the caller's, or parsed from the response body.
    RequestFailed {
        message: String,
        status: u16,
        /// The response body as it came.
        body: String,
    },
    Timeout {
        label: String,
    },
    /// Name resolution, a socket error, or no route.
    Transport(String),
    Http(ureq::Error),
    /// The call's worker produced nothing within the read timeout, so the call was abandoned.
    Stalled,
    Read(io::Error),
    Stream(String),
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

pub type Result<T, E = Error> = std::result::Result<T, E>;
