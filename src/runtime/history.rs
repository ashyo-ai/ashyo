use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::Result;
use crate::files::{io_error, read_optional};

pub const FILE: &str = "history.jsonl";

pub const LIMIT: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub text: String,
    pub at: Timestamp,
}

#[derive(Serialize, Deserialize)]
struct Line {
    text: String,
    at: String,
}

impl Line {
    fn encode(entry: &Entry) -> String {
        let line = Line { text: entry.text.clone(), at: entry.at.to_string() };
        serde_json::to_string(&line).expect("a history line serializes")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    path: PathBuf,
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true).read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn line_opener(file: &mut File) -> io::Result<&'static str> {
    let size = file.metadata()?.len();
    if size == 0 {
        return Ok("");
    }
    let mut last = [0; 1];
    file.seek(SeekFrom::Start(size - 1))?;
    file.read_exact(&mut last)?;
    Ok(if last[0] == b'\n' { "" } else { "\n" })
}

impl History {
    pub fn new(path: PathBuf) -> History {
        History { path }
    }

    pub fn read(&self) -> Result<Vec<Entry>> {
        Ok(self.read_lines()?.0)
    }

    pub fn append(&self, text: &str, at: Timestamp, limit: usize) -> Result<Vec<Entry>> {
        if text.trim().is_empty() {
            return self.read();
        }
        let limit = limit.max(1);
        let line = Line::encode(&Entry { text: text.to_owned(), at });
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(io_error(&self.path))?;
        }
        let write = || -> io::Result<()> {
            let mut file = open_append(&self.path)?;
            let opener = line_opener(&mut file)?;
            file.write_all(format!("{opener}{line}\n").as_bytes())
        };
        write().map_err(io_error(&self.path))?;
        let (mut entries, lines) = self.read_lines()?;
        entries.truncate(limit);
        if lines > limit {
            self.rewrite(&entries)?;
        }
        Ok(entries)
    }

    fn read_lines(&self) -> Result<(Vec<Entry>, usize)> {
        let Some(data) = read_optional(&self.path)? else {
            return Ok((Vec::new(), 0));
        };
        let mut written = Vec::new();
        let mut lines = 0;
        for line in data.split('\n').filter(|line| !line.trim().is_empty()) {
            lines += 1;
            let Ok(line) = serde_json::from_str::<Line>(line) else {
                continue;
            };
            if let Ok(at) = line.at.parse() {
                written.push(Entry { text: line.text, at });
            }
        }
        let mut seen = HashSet::new();
        let entries = (written.into_iter().rev()).filter(|entry| seen.insert(entry.text.clone())).collect();
        Ok((entries, lines))
    }

    fn rewrite(&self, entries: &[Entry]) -> Result<()> {
        let text: String = (entries.iter().rev()).map(|entry| Line::encode(entry) + "\n").collect();
        let temp = self.path.with_file_name(format!("history-{}.tmp", uuid::Uuid::new_v4()));
        let write = || -> io::Result<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&temp)?.write_all(text.as_bytes())?;
            fs::rename(&temp, &self.path)
        };
        write().map_err(|e| {
            let _ = fs::remove_file(&temp);
            io_error(&self.path)(e).into()
        })
    }
}
