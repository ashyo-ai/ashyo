use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::write::turn_to_string;
use super::{Chat, Error, Result, Turn};
use crate::config::Refusal;
use crate::files::{io_error, write_atomic};

pub(super) const MESSAGES: &str = "messages.jsonl";
const JOURNAL: &str = "journal.jsonl";
const MERGED: &str = "messages.merged.tmp";
const TURN_PREFIX: &str = r#"{"kind":"turn","id":""#;
const DELETED_PREFIX: &str = r#"{"kind":"deleted","id":""#;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unsaved {
    changed: HashSet<String>,
    appended: HashSet<String>,
    removed: Vec<String>,
    state: bool,
    fresh: bool,
    held: Option<Held>,
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    before: Turn,
    pending: bool,
}

impl Unsaved {
    pub(super) fn fresh() -> Unsaved {
        Unsaved { fresh: true, ..Unsaved::default() }
    }

    pub(super) fn change(&mut self, id: &str) {
        if !self.changed.contains(id) {
            self.changed.insert(id.to_owned());
        }
    }

    pub(super) fn append(&mut self, id: &str) {
        self.appended.insert(id.to_owned());
    }

    pub(super) fn remove(&mut self, id: &str) {
        self.changed.remove(id);
        if !self.appended.remove(id) {
            self.removed.push(id.to_owned());
        }
    }

    pub(super) fn touched(&self) -> impl Iterator<Item = &String> {
        self.changed.iter().chain(&self.appended)
    }

    pub(super) fn removed(&self) -> &[String] {
        &self.removed
    }

    pub(super) fn change_state(&mut self) {
        self.state = true;
    }

    fn quiet(&self) -> Option<&str> {
        self.held.as_ref().filter(|held| !held.pending).map(|held| held.before.id.as_str())
    }

    fn is_empty(&self) -> bool {
        let quiet = self.quiet();
        let held = |id: &String| Some(id.as_str()) == quiet;
        self.changed.iter().all(held) && self.appended.iter().all(held) && self.removed.is_empty() && !self.state
    }

    fn saved(&mut self) -> Unsaved {
        let held = self.held.take().map(|held| Held { pending: false, ..held });
        Unsaved { held, ..Unsaved::default() }
    }
}

#[derive(Serialize)]
struct Deleted<'a> {
    kind: &'static str,
    id: &'a str,
}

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

fn whole_length_in(file: &mut File, mut end: u64) -> io::Result<u64> {
    let mut chunk = [0; 4096];
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let chunk = &mut chunk[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        match whole_length(chunk) {
            0 => end = start,
            whole => return Ok(start + whole as u64),
        }
    }
    Ok(0)
}

fn or_absent<T>(path: &Path, result: io::Result<T>, absent: T) -> Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(absent),
        Err(source) => Err(io_error(path)(source).into()),
    }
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
    or_absent(&path, read(), String::new())
}

pub(crate) fn journal_length(dir: &Path) -> Result<u64> {
    let path = dir.join(JOURNAL);
    let scan = || -> io::Result<u64> {
        let mut file = File::open(&path)?;
        let end = file.metadata()?.len();
        whole_length_in(&mut file, end)
    };
    or_absent(&path, scan(), 0)
}

fn append_journal(dir: &Path, text: &str) -> Result<()> {
    let path = dir.join(JOURNAL);
    let append = || -> io::Result<()> {
        let mut file = OpenOptions::new().read(true).append(true).create(true).open(&path)?;
        let end = file.metadata()?.len();
        let whole = whole_length_in(&mut file, end)?;
        if whole < end {
            file.set_len(whole)?;
        }
        file.write_all(text.as_bytes())
    };
    append().map_err(io_error(&path))?;
    Ok(())
}

pub(crate) fn merge_journal(dir: &Path, length: u64) -> Result<PathBuf> {
    let messages_path = dir.join(MESSAGES);
    let messages = fs::read_to_string(&messages_path).map_err(io_error(&messages_path))?;
    let journal = read_journal(dir)?;
    let journal = journal.get(..usize::try_from(length).unwrap_or(usize::MAX)).unwrap_or(&journal);
    let lines = replay(&messages, journal)?;
    let temp = dir.join(MERGED);
    let write = || -> io::Result<()> {
        let mut out = BufWriter::new(File::create(&temp)?);
        for line in lines {
            out.write_all(line.as_bytes())?;
            out.write_all(b"\n")?;
        }
        out.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()
    };
    if let Err(source) = write() {
        let _ = fs::remove_file(&temp);
        return Err(io_error(&temp)(source).into());
    }
    Ok(temp)
}

pub(crate) fn commit_merge(dir: &Path, merged: &Path, length: u64) -> Result<()> {
    let messages = dir.join(MESSAGES);
    fs::rename(merged, &messages).map_err(io_error(&messages))?;
    let path = dir.join(JOURNAL);
    let journal = read_journal(dir)?;
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    match journal.get(length..) {
        Some(rest) if !rest.is_empty() => Ok(write_atomic(&path, rest)?),
        _ => or_absent(&path, fs::remove_file(&path), ()),
    }
}

pub(crate) fn discard_merge(merged: &Path) {
    let _ = fs::remove_file(merged);
}

impl Chat {
    pub fn unwritten(&self) -> bool {
        self.unsaved.fresh || self.unsaved()
    }

    pub fn unsaved(&self) -> bool {
        !self.unsaved.is_empty() || self.time_modified.is_some_and(|modified| self.time_saved < Some(modified))
    }

    pub(crate) fn hold(&mut self, id: &str) -> Result<()> {
        let before = self.find_turn(id)?.clone();
        let pending = self.unsaved.touched().any(|touched| touched == id);
        self.unsaved.held = Some(Held { before, pending });
        Ok(())
    }

    pub(crate) fn release(&mut self) {
        if let Some(held) = self.unsaved.held.take()
            && self.find_turn(&held.before.id).is_ok()
        {
            self.unsaved.change(&held.before.id);
        }
    }

    pub(super) fn standing(&self, id: &str) -> Result<&Turn> {
        match &self.unsaved.held {
            Some(held) if held.before.id == id => Ok(&held.before),
            _ => self.find_turn(id),
        }
    }

    fn journaled<'a>(&'a self, turn: &'a Turn) -> Option<&'a Turn> {
        match &self.unsaved.held {
            Some(held) if held.before.id == turn.id => held.pending.then_some(&held.before),
            _ => Some(turn),
        }
    }

    fn journal(&self) -> String {
        let unsaved = &self.unsaved;
        let mut text = String::new();
        for id in &unsaved.removed {
            text += &serde_json::to_string(&Deleted { kind: "deleted", id }).expect("a marker serializes");
            text.push('\n');
        }
        let tail = self.turns.len().saturating_sub(unsaved.appended.len());
        let mut placed: Vec<usize> = (unsaved.changed.iter())
            .filter(|id| !unsaved.appended.contains(*id))
            .filter_map(|id| self.turn_index(id).ok())
            .filter(|&index| index < tail)
            .collect();
        placed.sort_unstable();
        let placed = placed.into_iter().map(|index| &self.turns[index]);
        for turn in placed.chain(&self.turns[tail..]).filter_map(|turn| self.journaled(turn)) {
            push_turn(&mut text, turn);
        }
        text
    }

    pub fn save(&mut self, dir: &Path) -> Result<bool> {
        fs::create_dir_all(dir).map_err(io_error(dir))?;
        let messages = dir.join(MESSAGES);
        let journaled = if messages.exists() {
            let journal = self.journal();
            if !journal.is_empty() {
                append_journal(dir, &journal)?;
            }
            !journal.is_empty()
        } else {
            write_atomic(&messages, &super::messages_to_string(&self.turns))?;
            false
        };
        super::write_state(dir, &self.state)?;
        write_atomic(&dir.join("meta.json"), &super::meta_to_string(&self.meta()))?;
        self.unsaved = self.unsaved.saved();
        Ok(journaled)
    }
}

fn push_turn(text: &mut String, turn: &Turn) {
    text.push_str(&turn_to_string(turn));
    text.push('\n');
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::journal_length;

    #[test]
    fn a_journal_s_length_counts_only_its_whole_lines() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/chat/journal-length");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(journal_length(&dir).unwrap(), 0, "no journal");
        let path = dir.join("journal.jsonl");
        let torn = "x".repeat(5000);
        fs::write(&path, &torn).unwrap();
        assert_eq!(journal_length(&dir).unwrap(), 0, "a torn line longer than one read");
        fs::write(&path, format!("ab\n{torn}")).unwrap();
        assert_eq!(journal_length(&dir).unwrap(), 3, "up to the newline before it");
        fs::write(&path, "ab\ncd\n").unwrap();
        assert_eq!(journal_length(&dir).unwrap(), 6);
    }
}
