pub(super) fn append<T>(items: &mut Vec<T>, active: &mut Option<u16>, item: T) {
    *active = Some(swipe(items.len()));
    items.push(item);
}

pub(super) fn swipe(index: usize) -> u16 {
    u16::try_from(index).expect("a turn holds at most SWIPE_LIMIT messages")
}
