
use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::runtime::{Catalog, CatalogEntry};

/// What a chat list is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatSort {
    DisplayName,
    TimeCreated,
    /// When it was last modified, else when it was created.
    TimeModified,
    TurnCount,
    Duration,
    FileSize,
}

/// Which chats to list: those matching `query`, sorted by `sort_by`, descending unless
/// `ascending`, the `page`th run of `page_size`, from 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuery {
    pub page: usize,
    pub page_size: usize,
    pub sort_by: ChatSort,
    pub ascending: bool,
    pub query: String,
}

/// A page of the chat list and how many chats the query matched. A page past the end has no
/// items.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatList {
    pub items: Option<Vec<CatalogEntry>>,
    pub total: usize,
}

/// Whether `entry` matches `query`, a lowercase needle: its display name, excerpt, persona,
/// character, or a participant name of its transcript holds it, ignoring case.
fn matches(entry: &CatalogEntry, query: &str) -> bool {
    let meta = &entry.meta;
    [
        &entry.display_name,
        &meta.last_message_excerpt,
        &meta.persona,
        &meta.character,
    ]
    .into_iter()
    .chain(&meta.personas)
    .chain(&meta.characters)
    .any(|text| text.to_lowercase().contains(query))
}

/// `a` against `b` by `sort`, ascending.
fn compare(sort: ChatSort, a: &CatalogEntry, b: &CatalogEntry) -> Ordering {
    let (a_meta, b_meta) = (&a.meta, &b.meta);
    match sort {
        ChatSort::DisplayName => a.display_name.cmp(&b.display_name),
        ChatSort::TimeCreated => a_meta.time_created.cmp(&b_meta.time_created),
        ChatSort::TimeModified => {
            let modified =
                |meta: &crate::chat::Meta| meta.time_modified.unwrap_or(meta.time_created);
            modified(a_meta).cmp(&modified(b_meta))
        }
        ChatSort::TurnCount => a_meta.turn_count.cmp(&b_meta.turn_count),
        ChatSort::Duration => a_meta.duration.cmp(&b_meta.duration),
        ChatSort::FileSize => a.file_size.cmp(&b.file_size),
    }
}

/// The page of `catalog` that `query` asks for. The query's whitespace is collapsed first; an
/// empty one matches every chat. Chats sorting equal keep the order of their ids.
pub(crate) fn list_chats(catalog: &Catalog, query: &ChatQuery) -> ChatList {
    let needle = crate::chat::collapse_extra_whitespace(&query.query).to_lowercase();
    let mut matching: Vec<&CatalogEntry> = catalog
        .values()
        .filter(|entry| needle.is_empty() || matches(entry, &needle))
        .collect();
    matching.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
    matching.sort_by(|a, b| compare(query.sort_by, b, a));
    if query.ascending {
        matching.reverse();
    }
    let total = matching.len();
    let page_size = query.page_size.max(1);
    let start = (query.page.max(1) - 1).saturating_mul(page_size);
    let items = (start < total).then(|| {
        let end = total.min(start + page_size);
        matching[start..end]
            .iter()
            .map(|&entry| entry.clone())
            .collect()
    });
    ChatList { items, total }
}
