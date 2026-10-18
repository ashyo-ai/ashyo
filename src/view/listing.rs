use std::cmp::Ordering;

use crate::chat::Meta;
use crate::config::{ChatSortBy, Ui};
use crate::runtime::{Catalog, CatalogEntry};

pub(super) fn folded(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars().flat_map(char::to_lowercase)
}

fn ordered(by: ChatSortBy, a: &CatalogEntry, b: &CatalogEntry) -> Ordering {
    let modified = |meta: &Meta| meta.time_modified.unwrap_or(meta.time_created);
    match by {
        ChatSortBy::DisplayName => folded(&a.display_name).cmp(folded(&b.display_name)),
        ChatSortBy::TimeCreated => a.meta.time_created.cmp(&b.meta.time_created),
        ChatSortBy::TimeModified => modified(&a.meta).cmp(&modified(&b.meta)),
        ChatSortBy::TurnCount => a.meta.turn_count.cmp(&b.meta.turn_count),
        ChatSortBy::Duration => a.meta.duration.cmp(&b.meta.duration),
        ChatSortBy::FileSize => a.file_size.cmp(&b.file_size),
    }
}

pub(crate) fn list_chats(catalog: &Catalog, ui: &Ui) -> Vec<CatalogEntry> {
    let mut entries: Vec<CatalogEntry> = catalog.values().cloned().collect();
    entries.sort_by(|a, b| {
        let order = ordered(ui.chat_sort_by, a, b);
        let order = if ui.chat_sort_ascending { order } else { order.reverse() };
        order.then_with(|| a.meta.id.cmp(&b.meta.id))
    });
    entries
}
