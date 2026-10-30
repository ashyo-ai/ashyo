use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use log::{error, warn};

use crate::chat::{self, Meta, Store};
use crate::report::Chain;
use crate::storage::{Name, Stamp, Storage};

use super::{Result, Runtime, Shared, StreamEvent};

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub meta: Meta,
    pub display_name: String,
    pub name: String,
    pub path: PathBuf,
    pub stamp: Stamp,
}

pub type Catalog = HashMap<String, CatalogEntry>;

pub(super) fn display_name(meta: &Meta) -> String {
    meta.name.clone().unwrap_or_else(|| chat::default_name(meta.time_created, &meta.id))
}

pub(super) fn unchanged(stamp: Stamp, listed: Stamp) -> bool {
    listed.modified.is_some() && (stamp.size, stamp.modified) == (listed.size, listed.modified)
}

pub(super) fn entry_at(storage: &dyn Storage, meta: Meta, name: &str, stamp: Stamp) -> CatalogEntry {
    let path = storage.place(Name::Chat(name));
    CatalogEntry { display_name: display_name(&meta), meta, name: name.to_owned(), path, stamp }
}

pub(super) fn entry(storage: &dyn Storage, meta: Meta, name: &str, listed: Option<&CatalogEntry>) -> CatalogEntry {
    let stamp = listed.filter(|listed| listed.name == name).map_or_else(Stamp::default, |listed| listed.stamp);
    entry_at(storage, meta, name, stamp)
}

pub(super) fn scan(storage: &Arc<dyn Storage>, listed: impl Fn(&str) -> Option<CatalogEntry>) -> Result<Catalog> {
    let mut catalog = Catalog::new();
    for (name, stamp) in storage.chats()? {
        let unchanged = listed(&name).filter(|entry| unchanged(stamp, entry.stamp));
        let read = || match Store::new(storage, &name).listing() {
            Ok(meta) => Some(entry_at(&**storage, meta, &name, stamp)),
            Err(failure) => {
                warn!("Skipped chat {name}: {}", Chain(&failure));
                None
            }
        };
        if let Some(entry) = unchanged.or_else(read)
            && !catalog.contains_key(&entry.meta.id)
        {
            catalog.insert(entry.meta.id.clone(), entry);
        }
    }
    Ok(catalog)
}

impl Runtime {
    pub fn start_rescan(&self) {
        self.spawn_worker("rescan", Runtime::rescan, |runtime, done| {
            if let Ok(Err(failure)) = &done {
                error!("Could not rescan the chats: {}", Chain(failure));
            }
            runtime.lock().publish(StreamEvent::Rescanned);
        });
    }

    pub(super) fn rescan(&self) -> Result<()> {
        let listed: HashMap<String, CatalogEntry> =
            self.lock().catalog.values().map(|entry| (entry.name.clone(), entry.clone())).collect();
        let scanned = scan(&self.storage, |name| listed.get(name).cloned())?;
        merge(&mut self.lock(), &*self.storage, scanned);
        Ok(())
    }
}

pub(super) fn merge(shared: &mut Shared, storage: &dyn Storage, mut scanned: Catalog) {
    let ids: HashSet<String> = shared.catalog.keys().chain(scanned.keys()).cloned().collect();
    let stored = |entry: &CatalogEntry| storage.exists(Name::Chat(&entry.name));
    let fresh = |entry: &CatalogEntry| stored(entry) && unchanged(storage.stamp(Name::Chat(&entry.name)), entry.stamp);
    let mut catalog = Catalog::new();
    for id in ids {
        let current = shared.catalog.get(&id);
        let held = shared.open_chats.contains_key(&id) || shared.busy(&id);
        let entry = match (current, scanned.remove(&id)) {
            (current, _) if held => current.cloned(),
            (Some(current), _) if fresh(current) => Some(current.clone()),
            (_, Some(scanned)) if stored(&scanned) => Some(scanned),
            _ => None,
        };
        catalog.extend(entry.map(|entry| (id, entry)));
    }
    shared.catalog = catalog;
}
