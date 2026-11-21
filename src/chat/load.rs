use std::sync::Arc;

use super::database::Reader;
use super::domain::collapse_extra_whitespace;
use super::settings::SLOTS;
use super::{Bundle, Chat, Meta, Result, State, Store, Turn, Unsaved};
use crate::config::{Config, Kind};

impl State {
    pub(crate) fn delete_selection(&mut self, kind: Kind, config: &Config) -> bool {
        if kind == Kind::LoreBook {
            let count = self.lore.books.len();
            self.lore.books.retain(|name| config.lore_book(name).is_some());
            return self.lore.books.len() != count;
        }
        let before = self.clone();
        if self.selection(kind).is_some_and(|name| !config.item_exists(kind, name)) {
            self.select(kind, kind.default_name().map(str::to_owned));
            if kind != Kind::Connection {
                self.clear_overrides(kind);
            }
        }
        if kind == Kind::Connection && self.refresh_connection(config).is_err() {
            self.clear_overrides(kind);
            self.select(kind, None);
        }
        *self != before
    }
}

fn duration(turn: &Turn) -> f64 {
    turn.active().duration()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Unloaded {
    pub above: usize,
    seconds: f64,
    stored: u64,
}

impl Chat {
    pub fn from_bundle(bundle: Bundle) -> Chat {
        let Bundle { meta, mut state, turns, draft, inputs } = bundle;
        for kind in [Kind::SystemPrompt, Kind::ContextTemplate, Kind::InstructTemplate] {
            if state.selection(kind).is_none() {
                state.select(kind, kind.default_name().map(str::to_owned));
            }
        }
        Chat {
            id: meta.id,
            name: meta.name,
            time_created: meta.time_created,
            time_modified: meta.time_modified,
            state,
            turns: Arc::new(turns),
            unsaved: Unsaved::default(),
            draft,
            inputs,
            ..Chat::new(None)
        }
    }

    pub fn meta(&self) -> Meta {
        let unread = self.unloaded.as_ref().map_or(0.0, |unloaded| unloaded.seconds.max(0.0));
        let seconds = self.turns.iter().map(|turn| duration(turn)).sum::<f64>() + unread;
        let tail = self.turns.last().map(|turn| turn.active());
        Meta {
            id: self.id.clone(),
            name: self.name.clone(),
            time_created: self.time_created,
            time_modified: self.time_modified,
            duration: seconds.round_ties_even() as u64,
            turn_count: self.item_count() as u64,
            last_message_excerpt: tail.map(|message| collapse_extra_whitespace(&message.content)).unwrap_or_default(),
            persona: self.state.selection(Kind::Persona).unwrap_or_default().to_owned(),
            character: self.state.selection(Kind::Character).unwrap_or_default().to_owned(),
        }
    }

    pub(crate) fn open(store: &Store, config: &Config, rows: usize) -> Result<(Chat, Option<Reader>)> {
        let (bundle, reader) = store.reader(rows)?;
        let read: f64 = bundle.turns.iter().map(|turn| duration(turn)).sum();
        #[expect(clippy::cast_precision_loss)]
        let seconds = bundle.meta.duration as f64 - read;
        let above = reader.total - reader.read();
        let unloaded = Unloaded { above, seconds, stored: bundle.meta.duration };
        let mut chat = Chat { unloaded: Some(unloaded), ..Chat::from_bundle(bundle) };
        let reader = if above > 0 {
            Some(reader)
        } else {
            chat.finish_load(reader)?;
            None
        };
        chat.normalize_state(config);
        Ok((chat, reader))
    }

    pub(crate) fn merge(&mut self, batch: Vec<Arc<Turn>>) {
        let unloaded = self.unloaded.as_mut().expect("a chat takes batches while it loads");
        unloaded.above = unloaded.above.saturating_sub(batch.len());
        unloaded.seconds -= batch.iter().map(|turn| duration(turn)).sum::<f64>();
        self.turns_mut().splice(0..0, batch);
    }

    pub(crate) fn finish_load(&mut self, reader: Reader) -> Result<()> {
        reader.finish()?;
        self.land_load();
        Ok(())
    }

    pub(crate) fn land_load(&mut self) {
        let unloaded = self.unloaded.take().expect("a chat lands its load once");
        if unloaded.stored != self.meta().duration {
            self.unsaved.change_state();
        }
    }

    pub(crate) fn normalize_state(&mut self, config: &Config) {
        let kinds = SLOTS.into_iter().map(|slot| slot.kind).chain([Kind::LoreBook]);
        if kinds.fold(false, |changed, kind| self.state.delete_selection(kind, config) | changed) {
            self.unsaved.change_state_unless_fresh();
        }
    }
}
