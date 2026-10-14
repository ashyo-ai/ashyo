use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::chat::{Message, Result, hash, hex};
use crate::files::{io_error, read_optional};

pub fn hash_context_content(content: &str) -> String {
    hex(&hash(content))
}

pub fn stamped_content_tokens(message: &Message) -> Option<u64> {
    let (Some(count), Some(hash)) = message.content_tokens() else {
        return None;
    };
    (hash == hash_context_content(message.content())).then_some(count)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Store {
    dir: PathBuf,
}

impl Store {
    pub(crate) fn new(chat_dir: &Path) -> Store {
        Store { dir: chat_dir.join("context") }
    }

    pub(crate) fn read_blob(&self, hash: &str) -> Result<Option<String>> {
        Ok(read_optional(&self.dir.join("blobs").join(hash))?)
    }

    pub(crate) fn list_record_ids(&self) -> Result<Vec<String>> {
        let dir = self.dir.join("records");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(io_error(&dir)(source).into()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let path = entry.map_err(io_error(&dir))?.path();
            if path.is_file()
                && path.extension().is_some_and(|extension| extension == "json")
                && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            {
                ids.push(id.to_owned());
            }
        }
        Ok(ids)
    }

    pub(crate) fn read_record(&self, message_id: &str) -> Result<Option<Value>> {
        let file = self.dir.join("records").join(format!("{message_id}.json"));
        Ok(read_optional(&file)?.and_then(|text| serde_json::from_str(&text).ok()))
    }

    pub(crate) fn read_item_log(&self) -> Result<Vec<Value>> {
        let text = read_optional(&self.dir.join("items.jsonl"))?.unwrap_or_default();
        Ok(text
            .split_inclusive('\n')
            .filter_map(|line| line.strip_suffix('\n'))
            .filter_map(|line| serde_json::from_str(line).ok().filter(Value::is_object))
            .collect())
    }
}
