use crate::chat::Meta;
use crate::runtime::{Catalog, CatalogEntry};

pub(crate) fn list_chats(catalog: &Catalog) -> Vec<CatalogEntry> {
    let modified = |meta: &Meta| meta.time_modified.unwrap_or(meta.time_created);
    let mut entries: Vec<CatalogEntry> = catalog.values().cloned().collect();
    entries.sort_by(|a, b| modified(&b.meta).cmp(&modified(&a.meta)).then_with(|| a.meta.id.cmp(&b.meta.id)));
    entries
}
