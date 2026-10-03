pub(super) fn insert<T>(items: &mut Vec<T>, active: &mut Option<usize>, index: usize, item: T) {
    items.insert(index, item);
    if let Some(active) = active
        && *active >= index
    {
        *active += 1;
    }
}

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
