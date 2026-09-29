//! Saving lives here, not in [`crate::chat`]: it re-catalogs, and the catalog is runtime state.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use log::{info, warn};
use serde::Serialize;

use crate::chat::{self, Chat, Meta, Timestamp};

use super::{Error, Result};

/// Read from the chat's `meta.json` alone.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogEntry {
    #[serde(flatten)]
    pub meta: Meta,
    /// The chat's name, or else `"{persona} / {character}"`.
    pub display_name: String,
    #[serde(rename = "file_path")]
    pub path: PathBuf,
    /// Recursive byte total of the chat's directory.
    pub file_size: u64,
}

pub type Catalog = HashMap<String, CatalogEntry>;

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    move |source| Error::Io { path, source }
}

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

/// Keyed by the id in `meta.json`; one that fails to parse is skipped with a warning.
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

pub(super) fn save_chat(chats_dir: &Path, catalog: &mut Catalog, chat: &mut Chat) -> Result<()> {
    chat.time_saved = Some(Timestamp::now());
    chat.to_bundle().write(&chats_dir.join(&chat.id))?;
    info!("Saved chat {}", chat.id);
    catalog_chat(chats_dir, catalog, &chat.id)
}
