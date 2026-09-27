//! Writing: each file in its wire form, atomically.

use std::fs;
use std::path::Path;

use serde::{Serialize, Serializer};

use super::{Bundle, Error, Generation, Message, Meta, Result, Role, State, Timestamp, Turn};

/// A file's top-level object: its `kind` discriminator, then its fields.
#[derive(Serialize)]
struct Tagged<'a, T> {
    kind: &'static str,
    #[serde(flatten)]
    body: &'a T,
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            id: &'a str,
            role: Role,
            participant: &'a Option<String>,
            time_created: Timestamp,
            time_modified: Option<Timestamp>,
            content: &'a str,
            content_tokens: Option<u64>,
            content_hash: &'a Option<String>,
            generated: bool,
            #[serde(flatten)]
            generation: &'a Option<Generation>,
        }
        Wire {
            id: &self.id,
            role: self.role,
            participant: &self.participant,
            time_created: self.time_created,
            time_modified: self.time_modified,
            content: &self.content,
            content_tokens: self.content_tokens,
            content_hash: &self.content_hash,
            generated: self.generation.is_some(),
            generation: &self.generation,
        }
        .serialize(serializer)
    }
}

/// The text of `meta.json`: compact, on one line, without a trailing newline.
pub fn meta_to_string(meta: &Meta) -> String {
    serde_json::to_string(&Tagged {
        kind: "meta",
        body: meta,
    })
    .expect("meta serializes")
}

/// The text of `state.json`: two-space indentation, without a trailing newline.
pub fn state_to_string(state: &State) -> String {
    serde_json::to_string_pretty(&Tagged {
        kind: "state",
        body: state,
    })
    .expect("state serializes")
}

/// The text of `messages.jsonl`: each turn compact on its own newline-terminated line.
pub fn messages_to_string(turns: &[Turn]) -> String {
    turns
        .iter()
        .map(|turn| {
            serde_json::to_string(&Tagged {
                kind: "turn",
                body: turn,
            })
            .expect("a turn serializes")
                + "\n"
        })
        .collect()
}

/// Write `text` to `path` through a temporary file beside it with the extension `tmp`, renamed
/// into place.
pub(super) fn write_file(path: &Path, text: &str) -> Result<()> {
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })
}

impl Bundle {
    /// Write the bundle into `dir`, creating it. `meta.json` is written last, so a directory
    /// that first gains it already holds the other two files.
    pub fn write(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir).map_err(|source| Error::Io {
            path: dir.to_owned(),
            source,
        })?;
        write_file(
            &dir.join("messages.jsonl"),
            &messages_to_string(&self.turns),
        )?;
        write_file(&dir.join("state.json"), &state_to_string(&self.state))?;
        write_file(&dir.join("meta.json"), &meta_to_string(&self.meta))
    }
}
