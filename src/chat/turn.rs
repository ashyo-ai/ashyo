use std::sync::Arc;

use uuid::Uuid;

use super::container;
use super::{Chat, Hash, Message, ModelReply, Role, SWIPE_LIMIT, SYSTEM_NAME, Stretch, Text, Timestamp, Tokens, Turn};
use crate::config::{Config, Kind};

pub(crate) fn participant(chat: &Chat, config: &Config, role: Role) -> String {
    match role {
        Role::User => chat.state.speaker(config, Kind::Persona),
        Role::Assistant => chat.state.speaker(config, Kind::Character),
        Role::System => SYSTEM_NAME.to_owned(),
    }
}

pub(crate) fn token_count(count: u64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

impl Message {
    pub fn human(chat: &Chat, config: &Config, content: String) -> Message {
        Message::with_participant(Role::User, participant(chat, config, Role::User), content)
    }

    pub fn system(content: String) -> Message {
        Message::with_participant(Role::System, SYSTEM_NAME, content)
    }

    pub fn with_participant(role: Role, participant: impl Into<Arc<str>>, content: String) -> Message {
        Message {
            id: Uuid::new_v4(),
            role,
            participant: participant.into(),
            time_created: Timestamp::now(),
            time_modified: None,
            content: Arc::new(Text::new(content)),
            content_tokens: None,
            content_hash: None,
            moved: false,
            reply: None,
        }
    }

    pub fn model(chat: &Chat, config: &Config) -> Message {
        Message::model_as(chat, config, Role::Assistant)
    }

    pub fn model_as(chat: &Chat, config: &Config, role: Role) -> Message {
        let reply = Some(Box::new(ModelReply { reasoning: Text::empty(), ..ModelReply::default() }));
        Message { reply, ..Message::with_participant(role, participant(chat, config, role), String::new()) }
    }

    pub fn reply_mut(&mut self) -> &mut ModelReply {
        self.reply.get_or_insert_default()
    }

    pub fn current_tokens(&self) -> Tokens {
        let current = self.content_hash.is_none_or(|hash| self.content.matches(&hash));
        let model = self.reply.as_deref();
        let reasoned = model.filter(|model| model.reasoning_hash.is_none_or(|hash| model.reasoning.matches(&hash)));
        Tokens {
            content: self.content_tokens.filter(|_| current),
            completion: model.filter(|_| current).map(|model| model.completion_tokens),
            reasoning: reasoned.map(|model| model.reasoning_tokens),
        }
    }

    pub fn stamp_content_tokens(&mut self, tokens: u32, hash: Hash) {
        (self.content_tokens, self.content_hash) = (Some(tokens), Some(hash));
    }

    pub fn duration(&self) -> f64 {
        self.reply.as_ref().map_or(0.0, |model| model.timing.content_duration + model.timing.reasoning_duration)
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub fn edit(&mut self, content: String) {
        self.content = Arc::new(Text::new(content));
        self.mark_modified();
    }

    pub fn edit_reasoning(&mut self, reasoning: String) {
        if let Some(model) = &mut self.reply {
            model.reasoning = Arc::new(Text::new(reasoning));
            self.mark_modified();
        }
    }
}

impl Turn {
    pub fn new(message: Message) -> Turn {
        let mut turn = Turn {
            id: Uuid::new_v4(),
            parent: None,
            label: None,
            enabled: true,
            time_created: Timestamp::now(),
            time_modified: None,
            active_message: None,
            alternates: Vec::new(),
            shares: None,
            copy_of: None,
        };
        turn.append_item(message);
        turn
    }

    pub(super) fn link(first: Uuid, last: Uuid, parent: Option<Uuid>) -> Turn {
        Turn {
            id: Uuid::new_v4(),
            parent,
            label: None,
            enabled: true,
            time_created: Timestamp::now(),
            time_modified: None,
            active_message: None,
            alternates: Vec::new(),
            shares: Some(Stretch { first, last }),
            copy_of: None,
        }
    }

    pub(super) fn copied(mut self) -> Turn {
        self.id = Uuid::new_v4();
        self.copy_of = None;
        for message in &mut self.alternates {
            message.id = Uuid::new_v4();
        }
        self
    }

    pub(super) fn hangs_from(&self, id: Uuid) -> bool {
        self.parent == Some(id) || self.shares.is_some_and(|stretch| stretch.first == id || stretch.last == id)
    }

    pub(super) fn mark_moved(&mut self) {
        for message in &mut self.alternates {
            message.moved = true;
        }
    }

    pub fn item_count(&self) -> usize {
        self.alternates.len()
    }

    pub fn message_count(&self) -> u16 {
        container::swipe(self.alternates.len())
    }

    pub(super) fn message_index(&self, id: Uuid) -> Option<usize> {
        self.alternates.iter().position(|message| message.id == id)
    }

    pub fn active(&self) -> Option<&Message> {
        self.active_message.map(|index| &self.alternates[usize::from(index)])
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub fn delete_item(&mut self, index: usize) -> Message {
        let message = container::delete(&mut self.alternates, &mut self.active_message, index);
        self.mark_modified();
        message
    }

    pub fn append_item(&mut self, message: Message) {
        container::append(&mut self.alternates, &mut self.active_message, message);
        self.mark_modified();
    }

    pub fn enable(&mut self) {
        self.enabled = true;
        self.mark_modified();
    }

    pub fn disable(&mut self) {
        self.enabled = false;
        self.mark_modified();
    }

    pub fn toggle(&mut self) {
        if self.enabled {
            self.disable();
        } else {
            self.enable();
        }
    }

    pub fn cycle_left(&mut self) {
        let count = self.item_count();
        self.cycle(|active| (active + count - 1) % count);
    }

    pub fn cycle_right(&mut self) {
        let count = self.item_count();
        self.cycle(|active| (active + 1) % count);
    }

    fn cycle(&mut self, next: impl FnOnce(usize) -> usize) {
        if let Some(active) = self.active_message {
            self.active_message = Some(container::swipe(next(usize::from(active))));
            self.mark_modified();
        }
    }

    pub fn has_room(&self) -> bool {
        self.alternates.len() < SWIPE_LIMIT
    }
}
