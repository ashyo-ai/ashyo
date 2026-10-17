use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use log::{error, warn};

use crate::chat::{Meta, Store};
use crate::files::io_error;
use crate::report::Chain;

use super::{Result, Runtime, Shared, StreamEvent};

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub meta: Meta,
    pub display_name: String,
    pub path: PathBuf,
    pub file_size: u64,
    pub modified: Option<SystemTime>,
}

pub type Catalog = HashMap<String, CatalogEntry>;

pub(super) type Stamp = (u64, Option<SystemTime>);

pub(super) fn stamp(path: &Path) -> Stamp {
    fs::metadata(path).map_or((0, None), |metadata| (metadata.len(), metadata.modified().ok()))
}

pub(super) fn display_name(meta: &Meta) -> String {
    meta.name.clone().unwrap_or_else(|| format!("{} / {}", meta.persona, meta.character))
}

pub(super) fn entry_at(meta: Meta, path: PathBuf, (file_size, modified): Stamp) -> CatalogEntry {
    CatalogEntry { display_name: display_name(&meta), meta, path, file_size, modified }
}

pub(super) fn entry(meta: Meta, path: PathBuf, listed: Option<&CatalogEntry>) -> CatalogEntry {
    let stamp =
        listed.filter(|listed| listed.path == path).map_or((0, None), |listed| (listed.file_size, listed.modified));
    entry_at(meta, path, stamp)
}

fn database_entry(path: &Path, name: &str) -> Option<CatalogEntry> {
    match Store::new(path).listing() {
        Ok(meta) => Some(entry_at(meta, path.to_owned(), stamp(path))),
        Err(failure) => {
            warn!("Skipped chat {name}: {}", Chain(&failure));
            None
        }
    }
}

pub(super) fn scan(chats_dir: &Path, listed: impl Fn(&Path) -> Option<CatalogEntry>) -> Result<Catalog> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(chats_dir).map_err(io_error(chats_dir))? {
        paths.push(entry.map_err(io_error(chats_dir))?.path());
    }
    paths.sort_unstable();
    let databases =
        paths.iter().filter(|path| path.is_file() && path.extension().is_some_and(|extension| extension == "db"));
    let mut catalog = Catalog::new();
    for path in databases {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let unchanged =
            listed(path).filter(|entry| entry.modified.is_some() && (entry.file_size, entry.modified) == stamp(path));
        if let Some(entry) = unchanged.or_else(|| database_entry(path, name))
            && !catalog.contains_key(&entry.meta.id)
        {
            catalog.insert(entry.meta.id.clone(), entry);
        }
    }
    Ok(catalog)
}

impl Runtime {
    pub fn start_rescan(&self) {
        self.spawn_worker(
            "rescan",
            |runtime| runtime.rescan(),
            |runtime, done| {
                if let Some(Err(failure)) = &done {
                    error!("Could not rescan the chats: {}", Chain(failure));
                }
                runtime.lock().publish(StreamEvent::Rescanned);
            },
        );
    }

    pub(super) fn rescan(&self) -> Result<()> {
        let listed: HashMap<PathBuf, CatalogEntry> =
            self.lock().catalog.values().map(|entry| (entry.path.clone(), entry.clone())).collect();
        let scanned = scan(&self.paths.chats_dir, |path| listed.get(path).cloned())?;
        merge(&mut self.lock(), scanned);
        Ok(())
    }
}

pub(super) fn merge(shared: &mut Shared, mut scanned: Catalog) {
    let ids: HashSet<String> = shared.catalog.keys().chain(scanned.keys()).cloned().collect();
    let fresh = |entry: &CatalogEntry| entry.path.is_file() && stamp(&entry.path) == (entry.file_size, entry.modified);
    let mut catalog = Catalog::new();
    for id in ids {
        let current = shared.catalog.get(&id);
        let gone = current.is_none_or(|entry| !entry.path.exists());
        let held = shared.registered_chats.contains_key(&id) || shared.busy(&id) || (shared.closing(&id) && !gone);
        let entry = match (current, scanned.remove(&id)) {
            (current, _) if held => current.cloned(),
            (Some(current), _) if fresh(current) => Some(current.clone()),
            (_, Some(scanned)) if scanned.path.exists() => Some(scanned),
            _ => None,
        };
        catalog.extend(entry.map(|entry| (id, entry)));
    }
    let Shared { catalog: listed, rewrites, .. } = shared;
    rewrites.retain(|rewrite| catalog.contains_key(&rewrite.id));
    *listed = catalog;
}
