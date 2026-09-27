//! Turn and message behavior. A turn or message on its own marks only itself modified; the
//! [`Chat`](super::Chat) methods that reach one through its chat also mark the chat.

use super::container;
use super::{Message, Timestamp, Turn};

impl Message {
    /// Seconds spent generating the message: 0 for a human message, else its content and
    /// reasoning durations summed.
    pub fn duration(&self) -> f64 {
        self.generation.as_ref().map_or(0.0, |generation| {
            generation.content_duration + generation.reasoning_duration
        })
    }

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }
}

impl Turn {
    /// The number of alternates.
    pub fn item_count(&self) -> usize {
        self.alternates.len()
    }

    /// The alternate with `id`.
    pub fn find_message(&self, id: &str) -> Option<&Message> {
        self.alternates.iter().find(|message| message.id == id)
    }

    /// The index of the alternate with `id`.
    pub(super) fn message_index(&self, id: &str) -> Option<usize> {
        self.alternates.iter().position(|message| message.id == id)
    }

    /// The active alternate.
    pub fn active(&self) -> Option<&Message> {
        self.active_message.map(|index| &self.alternates[index])
    }

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    /// Insert `message` as the alternate at `index`, keeping the active alternate active.
    /// Panics if `index` exceeds the alternate count.
    pub fn insert_item(&mut self, index: usize, message: Message) {
        container::insert(
            &mut self.alternates,
            &mut self.active_message,
            index,
            message,
        );
        self.mark_modified();
    }

    /// Remove and return the alternate at `index`. Deleting the active alternate makes the next
    /// one active, or the new last one. Panics if `index` is out of range.
    pub fn delete_item(&mut self, index: usize) -> Message {
        let message = container::delete(&mut self.alternates, &mut self.active_message, index);
        self.mark_modified();
        message
    }

    /// Append `message` as an alternate and make it active.
    pub fn append_item(&mut self, message: Message) {
        container::append(&mut self.alternates, &mut self.active_message, message);
        self.mark_modified();
    }

    /// Move the alternate at `from` to `to`, keeping the active alternate active. Moving an
    /// alternate onto its own index changes nothing. Panics if either index is out of range.
    pub fn move_item(&mut self, from: usize, to: usize) {
        if container::relocate(&mut self.alternates, &mut self.active_message, from, to) {
            self.mark_modified();
        }
    }

    pub fn enable(&mut self) {
        self.enabled = true;
        self.mark_modified();
    }

    pub fn disable(&mut self) {
        self.enabled = false;
        self.mark_modified();
    }

    /// Disable the turn if enabled, else enable it.
    pub fn toggle(&mut self) {
        if self.enabled {
            self.disable();
        } else {
            self.enable();
        }
    }

    /// Make the previous alternate active, wrapping from the first to the last. Returns false,
    /// changing nothing, when the turn has no alternates.
    pub fn cycle_left(&mut self) -> bool {
        let count = self.item_count();
        self.cycle(|active| (active + count - 1) % count)
    }

    /// Make the next alternate active, wrapping from the last to the first. Returns false,
    /// changing nothing, when the turn has no alternates.
    pub fn cycle_right(&mut self) -> bool {
        let count = self.item_count();
        self.cycle(|active| (active + 1) % count)
    }

    fn cycle(&mut self, next: impl FnOnce(usize) -> usize) -> bool {
        let Some(active) = self.active_message else {
            return false;
        };
        self.active_message = Some(next(active));
        self.mark_modified();
        true
    }
}
