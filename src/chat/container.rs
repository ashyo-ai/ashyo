//! Ordered alternates with an optional active index, kept on the same item where one survives.

pub(super) fn insert<T>(items: &mut Vec<T>, active: &mut Option<usize>, index: usize, item: T) {
    items.insert(index, item);
    if let Some(active) = active
        && *active >= index
    {
        *active += 1;
    }
}

/// Deleting the active item activates the next one, or the new last; none left makes it `None`.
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

pub(super) fn append<T>(items: &mut Vec<T>, active: &mut Option<usize>, item: T) {
    let index = items.len();
    insert(items, active, index, item);
    *active = Some(index);
}

/// The active item stays active; returns false, changing nothing, when `from` equals `to`.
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
