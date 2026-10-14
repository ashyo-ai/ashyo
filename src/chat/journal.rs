use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

use super::{Error, Result};
use crate::config::Refusal;
use crate::files::io_error;

pub(super) const MESSAGES: &str = "messages.jsonl";
const JOURNAL: &str = "journal.jsonl";
const TURN_PREFIX: &str = r#"{"kind":"turn","id":""#;
const DELETED_PREFIX: &str = r#"{"kind":"deleted","id":""#;

#[derive(Deserialize)]
struct Keyed<'a> {
    #[serde(borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    id: Cow<'a, str>,
}

fn quoted(rest: &str) -> Option<&str> {
    let end = rest.find(['"', '\\'])?;
    (rest.as_bytes()[end] == b'"').then(|| &rest[..end])
}

fn keyed(line: &str) -> Option<(bool, Cow<'_, str>)> {
    if let Some(id) = line.strip_prefix(TURN_PREFIX).and_then(quoted) {
        return Some((false, Cow::Borrowed(id)));
    }
    if let Some(id) = line.strip_prefix(DELETED_PREFIX).and_then(quoted) {
        return Some((true, Cow::Borrowed(id)));
    }
    let keyed: Keyed = serde_json::from_str(line).ok()?;
    Some((keyed.kind == "deleted", keyed.id))
}

fn whole_length(bytes: &[u8]) -> usize {
    bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1)
}

pub(super) fn replay<'a>(messages: &'a str, journal: &'a str) -> Result<Vec<&'a str>> {
    let ops = journal
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let (deleted, id) = keyed(line)
                .ok_or_else(|| Error::InvalidValue { path: format!("journal[{index}]"), reason: Refusal::WrongType })?;
            Ok((id, (!deleted).then_some(line)))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut lines: Vec<Option<&str>> = messages.lines().map(Some).collect();
    if ops.is_empty() {
        return Ok(lines.into_iter().flatten().collect());
    }
    let named: HashSet<&str> = ops.iter().map(|(id, _)| id.as_ref()).collect();
    let mut at: HashMap<Cow<'a, str>, usize> = HashMap::new();
    for (index, line) in messages.lines().enumerate() {
        if let Some((_, id)) = keyed(line).filter(|(_, id)| named.contains(id.as_ref())) {
            at.insert(id, index);
        }
    }
    for (id, line) in ops {
        match (at.get(id.as_ref()).copied(), line) {
            (Some(index), Some(line)) => lines[index] = Some(line),
            (Some(index), None) => {
                lines[index] = None;
                at.remove(id.as_ref());
            }
            (None, Some(line)) => {
                lines.push(Some(line));
                at.insert(id, lines.len() - 1);
            }
            (None, None) => {}
        }
    }
    Ok(lines.into_iter().flatten().collect())
}

pub(super) fn read_journal(dir: &Path) -> Result<String> {
    let path = dir.join(JOURNAL);
    let read = || -> io::Result<String> {
        let mut bytes = fs::read(&path)?;
        bytes.truncate(whole_length(&bytes));
        String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    };
    match read() {
        Ok(text) => Ok(text),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(source) => Err(io_error(&path)(source).into()),
    }
}
