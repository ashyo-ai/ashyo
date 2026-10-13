use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use log::{info, warn};

use crate::chat::{self, Chat, Meta, Timestamp};
use crate::files::io_error;
use crate::report::Chain;

use super::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub meta: Meta,
    pub display_name: String,
    pub path: PathBuf,
    pub file_size: u64,
}

pub type Catalog = HashMap<String, CatalogEntry>;

fn directory_size(dir: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let path = entry.map_err(io_error(dir))?.path();
        let metadata = fs::metadata(&path).map_err(io_error(&path))?;
        size += if metadata.is_dir() { directory_size(&path)? } else { metadata.len() };
    }
    Ok(size)
}

pub(super) fn display_name(meta: &Meta) -> String {
    meta.name.clone().unwrap_or_else(|| format!("{} / {}", meta.persona, meta.character))
}

pub(super) fn catalog_chat(chats_dir: &Path, catalog: &mut Catalog, id: &str) -> Result<()> {
    let dir = chats_dir.join(id);
    let meta_path = dir.join("meta.json");
    let bytes = match fs::read(&meta_path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_error(&meta_path)(source).into()),
    };
    let meta = String::from_utf8(bytes).ok().and_then(|text| chat::parse_meta(&text).ok());
    let Some(meta) = meta else {
        warn!("Skipped chat {id}: metadata file has invalid JSON.");
        return Ok(());
    };
    let file_size = directory_size(&dir)?;
    catalog.insert(meta.id.clone(), CatalogEntry { display_name: display_name(&meta), meta, path: dir, file_size });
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
        } else if path.extension().is_some_and(|extension| extension == "db") {
            skip_database(&path, id);
        }
    }
    Ok(())
}

fn skip_database(path: &Path, name: &str) {
    match chat::version(path) {
        Ok(version) if version > chat::VERSION => {
            warn!("Skipped chat {name}: format version {version} is newer than this app reads.");
        }
        Ok(_) => {}
        Err(failure) => warn!("Skipped chat {name}: {}", Chain(&failure)),
    }
}

pub(super) fn save_chat(chats_dir: &Path, catalog: &mut Catalog, chat: &mut Chat) -> Result<bool> {
    chat.time_saved = Some(Timestamp::now());
    let journaled = chat.save(&chats_dir.join(&chat.id))?;
    info!("Saved chat {}", chat.id);
    catalog_chat(chats_dir, catalog, &chat.id)?;
    Ok(journaled)
}
