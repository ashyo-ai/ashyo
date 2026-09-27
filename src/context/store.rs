
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ring::digest;
use serde_json::Value;

use crate::chat::{Error, Result};

/// How old an unreferenced blob or a temporary file must be before a sweep deletes it, so that
/// one a generation is writing survives.
pub const CONTEXT_SWEEP_GRACE: Duration = Duration::from_secs(600);

/// The lowercase hexadecimal SHA-256 of `content`'s UTF-8 bytes.
pub fn hash_context_content(content: &str) -> String {
    let digest = digest::digest(&digest::SHA256, content.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        write!(hex, "{byte:02x}").expect("writing to a string succeeds");
    }
    hex
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    move |source| Error::Io { path, source }
}

/// The text of `path`, or none when it does not exist.
fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error(path)(source)),
    }
}

/// The files directly in `dir`, or none when it does not exist.
fn list_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(io_error(dir)(source)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(io_error(dir))?.path();
        if path.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

/// The files anywhere under `dir` with the extension `tmp`.
fn collect_temp_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let path = entry.map_err(io_error(dir))?.path();
        if path.is_dir() {
            collect_temp_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "tmp") {
            files.push(path);
        }
    }
    Ok(())
}

/// Whether `path` was last written no later than `deadline`.
fn written_by(path: &Path, deadline: SystemTime) -> Result<bool> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map_err(io_error(path))?;
    Ok(modified <= deadline)
}

fn delete_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(source) if source.kind() != io::ErrorKind::NotFound => Err(io_error(path)(source)),
        _ => Ok(()),
    }
}

/// Whether the file at `path` exists and its last byte is not a line feed.
fn ends_torn(path: &Path) -> io::Result<bool> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(source),
    };
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Write `text` to `path` atomically, creating its directory.
fn write_atomically(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().expect("a store file has a directory");
    fs::create_dir_all(dir).map_err(io_error(dir))?;
    crate::chat::write_file(path, text)
}

/// The complete lines of `text` that parse as JSON objects, each with its entry. A last line
/// without its line feed was torn by a crash and is skipped.
fn parse_item_log(text: &str) -> Vec<(&str, Value)> {
    text.split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
        .filter_map(|line| match serde_json::from_str(line) {
            Ok(entry @ Value::Object(_)) => Some((line, entry)),
            _ => None,
        })
        .collect()
}

/// The `context/` directory of one chat bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The store of the chat bundle in `chat_dir`.
    pub fn new(chat_dir: &Path) -> Store {
        Store {
            dir: chat_dir.join("context"),
        }
    }

    /// The `context/` directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.dir.join("blobs")
    }

    pub fn records_dir(&self) -> PathBuf {
        self.dir.join("records")
    }

    pub fn blob_file(&self, hash: &str) -> PathBuf {
        self.blobs_dir().join(hash)
    }

    pub fn record_file(&self, message_id: &str) -> PathBuf {
        self.records_dir().join(format!("{message_id}.json"))
    }

    pub fn item_log_file(&self) -> PathBuf {
        self.dir.join("items.jsonl")
    }

    /// Write `content` as a blob unless one with its hash exists; its hash.
    pub fn write_blob(&self, content: &str) -> Result<String> {
        let hash = hash_context_content(content);
        let file = self.blob_file(&hash);
        if !file.exists() {
            write_atomically(&file, content)?;
        }
        Ok(hash)
    }

    /// The blob with `hash`, if it exists.
    pub fn read_blob(&self, hash: &str) -> Result<Option<String>> {
        read_optional(&self.blob_file(hash))
    }

    /// The hash of every blob, skipping temporary files.
    pub fn list_blob_hashes(&self) -> Result<Vec<String>> {
        Ok(list_files(&self.blobs_dir())?
            .iter()
            .filter(|file| file.extension().is_none())
            .filter_map(|file| file.file_name()?.to_str().map(str::to_owned))
            .collect())
    }

    pub fn delete_blob(&self, hash: &str) -> Result<()> {
        delete_file(&self.blob_file(hash))
    }

    /// Delete every blob `live` rejects that was written at least `grace` ago; how many.
    pub fn sweep_blobs(&self, live: impl Fn(&str) -> bool, grace: Duration) -> Result<usize> {
        let deadline = SystemTime::now() - grace;
        let mut count = 0;
        for hash in self.list_blob_hashes()? {
            let file = self.blob_file(&hash);
            if !live(&hash) && written_by(&file, deadline)? {
                delete_file(&file)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Write `data` as the record of the message with `message_id`, replacing any.
    pub fn write_record(&self, message_id: &str, data: &str) -> Result<()> {
        if data.is_empty() {
            return Err(Error::EmptyContextRecord {
                message_id: message_id.to_owned(),
            });
        }
        write_atomically(&self.record_file(message_id), data)
    }

    /// The record of the message with `message_id`, if it exists and parses.
    pub fn read_record(&self, message_id: &str) -> Result<Option<Value>> {
        Ok(read_optional(&self.record_file(message_id))?
            .and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// The message id of every record, skipping temporary files.
    pub fn list_record_ids(&self) -> Result<Vec<String>> {
        Ok(list_files(&self.records_dir())?
            .iter()
            .filter(|file| {
                file.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .filter_map(|file| file.file_stem()?.to_str().map(str::to_owned))
            .collect())
    }

    pub fn delete_record(&self, message_id: &str) -> Result<()> {
        delete_file(&self.record_file(message_id))
    }

    /// Append each of `lines`, none empty, to the item log, creating it. A torn last line is
    /// ended first, so it stays a line of its own that reading skips.
    pub fn append_item_log(&self, lines: &[String]) -> Result<()> {
        if lines.iter().any(String::is_empty) {
            return Err(Error::EmptyContextItemLogLine {
                lines: lines.to_vec(),
            });
        }
        let file = self.item_log_file();
        let mut text = if ends_torn(&file).map_err(io_error(&file))? {
            "\n".to_owned()
        } else {
            String::new()
        };
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        fs::create_dir_all(&self.dir).map_err(io_error(&self.dir))?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .and_then(|mut log| log.write_all(text.as_bytes()))
            .map_err(io_error(&file))
    }

    /// Every entry of the item log, in order, skipping lines that are torn or fail to parse.
    pub fn read_item_log(&self) -> Result<Vec<Value>> {
        let text = read_optional(&self.item_log_file())?.unwrap_or_default();
        Ok(parse_item_log(&text)
            .into_iter()
            .map(|(_, entry)| entry)
            .collect())
    }

    /// The text of every entry of the item log, in order, skipping lines that are torn or fail
    /// to parse.
    pub fn read_item_log_lines(&self) -> Result<Vec<String>> {
        let text = read_optional(&self.item_log_file())?.unwrap_or_default();
        Ok(parse_item_log(&text)
            .into_iter()
            .map(|(line, _)| line.to_owned())
            .collect())
    }

    /// Rewrite the item log with only the entries `retain` accepts, dropping torn and unparsable
    /// lines; how many it keeps. An absent log stays absent.
    pub fn compact_item_log(&self, retain: impl Fn(&Value) -> bool) -> Result<usize> {
        let file = self.item_log_file();
        let Some(text) = read_optional(&file)? else {
            return Ok(0);
        };
        let kept: String = parse_item_log(&text)
            .into_iter()
            .filter(|(_, entry)| retain(entry))
            .map(|(line, _)| format!("{line}\n"))
            .collect();
        write_atomically(&file, &kept)?;
        Ok(kept.lines().count())
    }

    /// Delete every temporary file under the store written at least `grace` ago; how many.
    pub fn sweep_temp_files(&self, grace: Duration) -> Result<usize> {
        if !self.dir.is_dir() {
            return Ok(0);
        }
        let deadline = SystemTime::now() - grace;
        let mut files = Vec::new();
        collect_temp_files(&self.dir, &mut files)?;
        let mut count = 0;
        for file in files {
            if written_by(&file, deadline)? {
                delete_file(&file)?;
                count += 1;
            }
        }
        Ok(count)
    }
}
