use serde::{Deserialize, Serialize};

use crate::config::LoreEntry;

use super::SkipReason;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedEffect {
    pub book: String,
    pub uid: i64,
    pub start: i64,
    pub end: i64,
    pub protected: bool,
}

impl TimedEffect {
    fn holds(&self, book: &str, uid: i64) -> bool {
        self.book == book && self.uid == uid
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedEffects {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sticky: Vec<TimedEffect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooldown: Vec<TimedEffect>,
}

impl TimedEffects {
    pub fn is_empty(&self) -> bool {
        self.sticky.is_empty() && self.cooldown.is_empty()
    }
}

enum Fate {
    Running,
    Ended,
    Gone,
}

fn fate(effect: &TimedEffect, count: i64, length: Option<i64>) -> Fate {
    if count <= effect.start && !effect.protected {
        return Fate::Gone;
    }
    match length {
        None if count >= effect.end => Fate::Gone,
        None => Fate::Running,
        Some(0) => Fate::Gone,
        Some(_) if count >= effect.end => Fate::Ended,
        Some(_) => Fate::Running,
    }
}

fn remaining(effects: &[TimedEffect], book: &str, uid: i64, count: i64) -> Option<i64> {
    effects.iter().find(|effect| effect.holds(book, uid)).map(|effect| effect.end - count)
}

pub(super) struct Clock {
    count: i64,
    pub(super) effects: TimedEffects,
}

impl Clock {
    pub(super) fn new<'a>(
        carried: &TimedEffects,
        count: i64,
        find: impl Fn(&str, i64) -> Option<&'a LoreEntry>,
    ) -> Clock {
        let mut cooldown = carried.cooldown.clone();
        let mut sticky = Vec::new();
        for effect in &carried.sticky {
            let entry = find(&effect.book, effect.uid);
            match fate(effect, count, entry.map(|entry| entry.sticky)) {
                Fate::Running => sticky.push(effect.clone()),
                Fate::Ended => {
                    let Some(entry) = entry.filter(|entry| entry.cooldown > 0) else {
                        continue;
                    };
                    let end = count.saturating_add(entry.cooldown);
                    let protected = TimedEffect { start: count, end, protected: true, ..effect.clone() };
                    match cooldown.iter_mut().find(|running| running.holds(&effect.book, effect.uid)) {
                        Some(running) => *running = protected,
                        None => cooldown.push(protected),
                    }
                }
                Fate::Gone => {}
            }
        }
        cooldown.retain(|effect| {
            let length = find(&effect.book, effect.uid).map(|entry| entry.cooldown);
            matches!(fate(effect, count, length), Fate::Running)
        });
        Clock { count, effects: TimedEffects { sticky, cooldown } }
    }

    pub(super) fn sticky(&self, book: &str, entry: &LoreEntry) -> Option<i64> {
        remaining(&self.effects.sticky, book, entry.uid, self.count)
    }

    pub(super) fn hold(&self, book: &str, entry: &LoreEntry) -> Option<SkipReason> {
        if self.count < entry.delay {
            return Some(SkipReason::Delayed { messages: entry.delay });
        }
        let cooling = remaining(&self.effects.cooldown, book, entry.uid, self.count);
        cooling.filter(|_| self.sticky(book, entry).is_none()).map(|remaining| SkipReason::OnCooldown { remaining })
    }

    pub(super) fn start(&mut self, book: &str, entry: &LoreEntry) {
        let TimedEffects { sticky, cooldown } = &mut self.effects;
        for (effects, length) in [(sticky, entry.sticky), (cooldown, entry.cooldown)] {
            if length > 0 && !effects.iter().any(|effect| effect.holds(book, entry.uid)) {
                let (start, end) = (self.count, self.count.saturating_add(length));
                effects.push(TimedEffect { book: book.to_owned(), uid: entry.uid, start, end, protected: false });
            }
        }
    }
}
