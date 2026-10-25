use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid URL {0:?}.")]
    InvalidUrl(String),
    #[error("{}", sentence(.message.as_deref().unwrap_or("connection refused")))]
    EndpointRefused { message: Option<String> },
    #[error("{label} did not accept a connection within {seconds} second{}.", plural(*.seconds))]
    EndpointUnavailable { label: String, seconds: u64 },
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

fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    chars.next().map_or_else(String::new, |first| format!("{}{}.", first.to_uppercase(), chars.as_str()))
}

fn plural(seconds: u64) -> &'static str {
    if seconds == 1 { "" } else { "s" }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_endpoint_reads_as_its_cause_in_one_short_sentence() {
        let refused =
            |message: Option<&str>| Error::EndpointRefused { message: message.map(str::to_owned) }.to_string();
        assert_eq!(refused(None), "Connection refused.");
        assert_eq!(refused(Some("connection refused")), "Connection refused.");
    }

    #[test]
    fn an_unavailable_endpoint_says_one_second_in_the_singular() {
        let unavailable = Error::EndpointUnavailable { label: "127.0.0.1:5001".to_owned(), seconds: 1 };
        assert_eq!(unavailable.to_string(), "127.0.0.1:5001 did not accept a connection within 1 second.");
    }
}
