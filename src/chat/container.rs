pub(super) fn delete<T>(items: &mut Vec<T>, active: &mut Option<u16>, index: usize) -> T {
    let last_index = items.len() - 1;
    let item = items.remove(index);
    if last_index == 0 {
        *active = None;
    } else if let Some(current) = active.map(usize::from) {
        if index < current {
            *active = Some(swipe(current - 1));
        } else if index == current {
            *active = Some(swipe(index.min(last_index - 1)));
        }
    }
    item
}

pub(super) fn append<T>(items: &mut Vec<T>, active: &mut Option<u16>, item: T) {
    *active = Some(swipe(items.len()));
    items.push(item);
}

pub(super) fn swipe(index: usize) -> u16 {
    u16::try_from(index).expect("a turn holds at most SWIPE_LIMIT messages")
}
