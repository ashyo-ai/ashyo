//! Ordered items with an optional active index: the turns of a chat and the alternates of a
//! turn. Each operation keeps the active index on the same item where one survives. The chat
//! keeps no active index, so it passes a scratch `None` that never changes.

/// Insert `item` at `index`, shifting later items up. Panics if `index` exceeds the length.
pub(super) fn insert<T>(items: &mut Vec<T>, active: &mut Option<usize>, index: usize, item: T) {
    items.insert(index, item);
    if let Some(active) = active
        && *active >= index
    {
        *active += 1;
    }
}

/// Remove and return the item at `index`, shifting later items down. With no items left the
/// active index becomes `None`; deleting the active item makes the one after it active, or the
/// new last item. Panics if `index` is out of range.
pub(super) fn delete<T>(items: &mut Vec<T>, active: &mut Option<usize>, index: usize) -> T {
    let last_index = items.len() - 1;
    let item = items.remove(index);
    if last_index == 0 {
        *active = None;
    } else if let Some(current) = *active {
        if index < current {
            *active = Some(current - 1);
        } else if index == current {
            *active = Some(index.min(last_index - 1));
        }
    }
    item
}

/// Append `item` and make it active.
pub(super) fn append<T>(items: &mut Vec<T>, active: &mut Option<usize>, item: T) {
    let index = items.len();
    insert(items, active, index, item);
    *active = Some(index);
}

/// Move the item at `from` to `to`, shifting the items between them toward `from`. The active
/// item stays active. Returns false, changing nothing, when `from` equals `to`. Panics if either
/// index is out of range.
pub(super) fn relocate<T>(
    items: &mut [T],
    active: &mut Option<usize>,
    from: usize,
    to: usize,
) -> bool {
    if from == to {
        return false;
    }
    if from < to {
        items[from..=to].rotate_left(1);
    } else {
        items[to..=from].rotate_right(1);
    }
    if let Some(current) = *active {
        if current == from {
            *active = Some(to);
        } else if from.min(to) <= current && current <= from.max(to) {
            *active = Some(if from < to { current - 1 } else { current + 1 });
        }
    }
    true
}
