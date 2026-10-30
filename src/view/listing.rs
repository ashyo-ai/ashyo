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
        ChatSortBy::FileSize => a.stamp.size.cmp(&b.stamp.size),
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::storage::Stamp;
    use crate::support::bundle::{bundle, ts, uuid};

    #[test]
    fn the_chat_list_follows_the_chosen_sort_ties_breaking_on_the_id() {
        let chats = [
            ("a", "Cherry", 1, 50, 100),
            ("b", "apple", 3, 10, 400),
            ("c", "banana", 0, 40, 300),
            ("d", "Apple", 2, 30, 200),
        ];
        let catalog: Catalog = (chats.into_iter())
            .map(|(id, name, turns, duration, file_size)| {
                let mut meta = bundle(&uuid(id).to_string(), "User", "Assistant", Vec::new()).meta;
                meta.name = Some(name.to_owned());
                (meta.turn_count, meta.duration) = (turns, duration);
                match id {
                    "a" => meta.time_modified = Some(ts("2026-08-05T10:00:00.000000Z")),
                    "c" => meta.time_created = ts("2026-08-03T10:00:00.000000Z"),
                    _ => {}
                }
                let display_name = name.to_owned();
                let (name, path, stamp) =
                    (String::new(), PathBuf::new(), Stamp { size: file_size, ..Stamp::default() });
                (meta.id.clone(), CatalogEntry { meta, display_name, name, path, stamp })
            })
            .collect();
        let named = |id: String| ["a", "b", "c", "d"].into_iter().find(|name| uuid(name).to_string() == id).unwrap();
        let listed =
            |ui: &Ui| -> Vec<&str> { list_chats(&catalog, ui).into_iter().map(|e| named(e.meta.id)).collect() };
        assert_eq!(
            listed(&Ui::default()),
            ["a", "c", "b", "d"],
            "by default the latest change first, else the creation"
        );
        for (chat_sort_by, chat_sort_ascending, order) in [
            (ChatSortBy::TimeModified, true, ["b", "d", "c", "a"]),
            (ChatSortBy::DisplayName, true, ["b", "d", "c", "a"]),
            (ChatSortBy::TimeCreated, false, ["c", "a", "b", "d"]),
            (ChatSortBy::TurnCount, false, ["b", "d", "a", "c"]),
            (ChatSortBy::Duration, true, ["b", "d", "c", "a"]),
            (ChatSortBy::FileSize, false, ["b", "c", "d", "a"]),
        ] {
            let ui = Ui { chat_sort_by, chat_sort_ascending, ..Ui::default() };
            assert_eq!(listed(&ui), order, "{chat_sort_by:?}, ascending {chat_sort_ascending}");
        }
    }
}
