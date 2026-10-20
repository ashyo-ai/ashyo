use std::io::BufRead;

use serde_json::Value;

use super::{Error, Result};
use crate::json::{non_empty, plain, value};

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Done,
    Failed(String),
    Delta(Delta),
    Last(Delta),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Delta {
    pub content: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub prompt_tokens: u64,
    pub model: Option<String>,
    pub provider: Option<String>,
}

pub(crate) fn read_event(reader: &mut impl BufRead) -> Result<Option<String>> {
    let mut data: Vec<String> = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).map_err(Error::Read)? == 0 {
            break;
        }
        let line = std::str::from_utf8(&line).map_err(Error::NotText)?;
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                break;
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.trim_start_matches(' ').to_owned());
        }
    }
    Ok((!data.is_empty()).then(|| data.join("\n")))
}

fn string(data: &Value, key: &str) -> Option<String> {
    value(data, key).and_then(Value::as_str).map(str::to_owned)
}

fn count(data: &Value, key: &str) -> u64 {
    value(data, key).and_then(Value::as_u64).unwrap_or(0)
}

fn error_message(error: &Value) -> String {
    match error {
        Value::Object(_) => {
            let message = non_empty(error, "message");
            let code = value(error, "code").map(plain);
            match (message, code) {
                (Some(message), Some(code)) => format!("{message} ({code})"),
                (Some(message), None) => message.to_owned(),
                (None, Some(code)) => format!("Provider returned stream error code {code}."),
                (None, None) => "Provider returned a stream error.".to_owned(),
            }
        }
        Value::String(message) => message.clone(),
        error => error.to_string(),
    }
}

pub(crate) fn decode(event: Option<&str>) -> Result<Event> {
    let Some(event) = event.filter(|event| *event != "[DONE]") else {
        return Ok(Event::Done);
    };
    let data: Value = serde_json::from_str(event).map_err(Error::Decode)?;
    if let Some(error) = value(&data, "error") {
        return Ok(Event::Failed(error_message(error)));
    }
    let mut delta = Delta { model: string(&data, "model"), provider: string(&data, "provider"), ..Delta::default() };
    if let Some(Value::String(token)) = value(&data, "token") {
        return Ok(Event::Delta(Delta { content: token.clone(), ..delta }));
    }
    if let Some(usage) = value(&data, "usage") {
        delta.completion_tokens = count(usage, "completion_tokens");
        delta.prompt_tokens = count(usage, "prompt_tokens");
        delta.reasoning_tokens =
            value(usage, "completion_tokens_details").map_or(0, |details| count(details, "reasoning_tokens"));
    }
    let choice = value(&data, "choices").and_then(Value::as_array).and_then(|choices| choices.first());
    let choice_delta = choice.and_then(|choice| value(choice, "delta"));
    let content =
        choice.and_then(|choice| value(choice, "text")).or_else(|| choice_delta.and_then(|d| value(d, "content")));
    let reasoning = choice_delta.and_then(|d| non_empty(d, "reasoning_content").or_else(|| non_empty(d, "reasoning")));
    Ok(Event::Delta(Delta {
        content: content.and_then(Value::as_str).unwrap_or_default().to_owned(),
        reasoning: reasoning.unwrap_or_default().to_owned(),
        finish_reason: choice.and_then(|choice| string(choice, "finish_reason")),
        ..delta
    }))
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::report::Chain;

    fn decoded(body: &str) -> Result<Vec<Event>> {
        let mut reader = body.as_bytes();
        let mut events = Vec::new();
        loop {
            let event = decode(read_event(&mut reader)?.as_deref())?;
            let end = !matches!(event, Event::Delta(_));
            events.push(event);
            if end {
                return Ok(events);
            }
        }
    }

    #[test]
    fn a_stream_hands_back_each_delta_until_done() {
        let events = concat!(
            ": comment\n\n",
            "data: {\"choices\":[],\"prompt_filter_results\":[]}\n\n",
            "data: {\"token\":\"Hel\"}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"reasoning\":\"hm\"},",
            "\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,",
            "\"completion_tokens_details\":{\"reasoning_tokens\":1}},",
            "\"model\":\"m\",\"provider\":\"p\"}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"so\",\"reasoning\":\"so\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
            "data: {\"token\":\"never\"}\n\n",
        );
        assert_eq!(
            decoded(events).unwrap(),
            [
                Event::Delta(Delta::default()),
                Event::Delta(Delta { content: "Hel".to_owned(), ..Delta::default() }),
                Event::Delta(Delta {
                    content: "lo".to_owned(),
                    reasoning: "hm".to_owned(),
                    finish_reason: Some("stop".to_owned()),
                    completion_tokens: 3,
                    reasoning_tokens: 1,
                    prompt_tokens: 7,
                    model: Some("m".to_owned()),
                    provider: Some("p".to_owned()),
                }),
                Event::Delta(Delta { reasoning: "so".to_owned(), ..Delta::default() }),
                Event::Delta(Delta { prompt_tokens: 8, completion_tokens: 4, ..Delta::default() }),
                Event::Done,
            ]
        );
    }

    #[test]
    fn a_stream_ends_at_the_body_s_end_an_error_event_or_an_undecodable_event() {
        let token = Event::Delta(Delta { content: "a".to_owned(), ..Delta::default() });
        let cases = [
            ("data: {\"token\":\"a\"}", Ok(vec![token, Event::Done])),
            (
                "data: {\"error\":{\"message\":\"overloaded\",\"code\":529}}\n\n",
                Ok(vec![Event::Failed("overloaded (529)".to_owned())]),
            ),
            ("data: {oops\n\n", Err("Failed to decode JSON: key must be a string at line 1 column 2".to_owned())),
        ];
        for (body, expected) in cases {
            assert_eq!(decoded(body).map_err(|error| Chain(&error).to_string()), expected, "{body}");
        }
    }

    #[test]
    fn a_read_error_cuts_the_stream_off_and_only_bytes_that_are_not_utf8_are_not_text() {
        struct Broken;
        impl io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::InvalidData, "received fatal alert: BadRecordMac"))
            }
        }
        let cut_off = read_event(&mut io::BufReader::new(Broken)).unwrap_err();
        assert!(matches!(&cut_off, Error::Read(source) if source.kind() == io::ErrorKind::InvalidData), "{cut_off:?}");
        assert_eq!(
            Chain(&cut_off).to_string(),
            "The response was cut off.; caused by: received fatal alert: BadRecordMac"
        );
        let not_text = read_event(&mut &b"data: \xff\xfe\n\n"[..]).unwrap_err();
        assert!(matches!(not_text, Error::NotText(_)), "{not_text:?}");
        assert_eq!(
            Chain(&not_text).to_string(),
            "The response was not valid text.; caused by: invalid utf-8 sequence of 1 bytes from index 6"
        );
    }
}
