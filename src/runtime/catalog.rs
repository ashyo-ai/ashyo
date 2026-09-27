//! The chat catalog, and saving an open chat.
//!
//! Saving lives here rather than in [`crate::chat`] because it ends by re-cataloging the chat,
//! and the catalog is runtime state, which the chat module holds none of.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use log::{info, warn};
use serde::Serialize;

use crate::chat::{self, Chat, Meta, Timestamp};

use super::{Error, Result};

/// What the catalog knows of a chat, read from its `meta.json` alone. A chat list shows it as
/// the metadata's fields beside its own.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogEntry {
    #[serde(flatten)]
    pub meta: Meta,
    /// The chat's name, or else `"{persona} / {character}"`.
    pub display_name: String,
    /// The chat's directory.
    #[serde(rename = "file_path")]
    pub path: PathBuf,
    /// The byte total of every file under the chat's directory, recursively.
    pub file_size: u64,
}

/// The catalog, keyed by chat id.
pub type Catalog = HashMap<String, CatalogEntry>;

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    move |source| Error::Io { path, source }
}

/// The byte total of every file under `dir`, recursively.
fn directory_size(dir: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let path = entry.map_err(io_error(dir))?.path();
        let metadata = fs::metadata(&path).map_err(io_error(&path))?;
        size += if metadata.is_dir() {
            directory_size(&path)?
        } else {
            metadata.len()
        };
    }
    Ok(size)
}

/// Catalog the chat in `<chats_dir>/<id>`, keyed by the id its `meta.json` holds. A directory
/// without `meta.json` catalogs nothing; one whose `meta.json` fails to parse is skipped with a
/// warning logged, leaving the catalog as it was.
pub(super) fn catalog_chat(chats_dir: &Path, catalog: &mut Catalog, id: &str) -> Result<()> {
    let dir = chats_dir.join(id);
    let meta_path = dir.join("meta.json");
    let bytes = match fs::read(&meta_path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_error(&meta_path)(source)),
    };
    let meta = String::from_utf8(bytes)
        .ok()
        .and_then(|text| chat::parse_meta(&text).ok());
    let Some(meta) = meta else {
        warn!("Skipped chat {id}: metadata file has invalid JSON.");
        return Ok(());
    };
    let display_name = meta
        .name
        .clone()
        .unwrap_or_else(|| format!("{} / {}", meta.persona, meta.character));
    let file_size = directory_size(&dir)?;
    catalog.insert(
        meta.id.clone(),
        CatalogEntry {
            meta,
            display_name,
            path: dir,
            file_size,
        },
    );
    Ok(())
}

/// Catalog every chat: each immediate subdirectory of `chats_dir` holding `meta.json`.
pub(super) fn catalog_chats(chats_dir: &Path, catalog: &mut Catalog) -> Result<()> {
    for entry in fs::read_dir(chats_dir).map_err(io_error(chats_dir))? {
        let path = entry.map_err(io_error(chats_dir))?.path();
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.join("meta.json").is_file() {
            catalog_chat(chats_dir, catalog, id)?;
        }
    }
    Ok(())
}

/// Save an open chat: stamp `time_saved`, write its bundle to `<chats_dir>/<id>`, and re-catalog
/// it.
pub(super) fn save_chat(chats_dir: &Path, catalog: &mut Catalog, chat: &mut Chat) -> Result<()> {
    chat.time_saved = Some(Timestamp::now());
    chat.to_bundle().write(&chats_dir.join(&chat.id))?;
    info!("Saved chat {}", chat.id);
    catalog_chat(chats_dir, catalog, &chat.id)
}
