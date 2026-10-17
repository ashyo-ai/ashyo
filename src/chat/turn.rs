use std::sync::Arc;

use uuid::Uuid;

use super::container;
use super::{
    Chat, Hash, HumanMessage, Message, ModelMessage, Role, SWIPE_LIMIT, SYSTEM_NAME, Stretch, Text, Timestamp, Timing,
    Tokens, Turn,
};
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

impl HumanMessage {
    pub fn new(chat: &Chat, config: &Config, content: String) -> HumanMessage {
        HumanMessage::with_participant(Role::User, participant(chat, config, Role::User), content)
    }

    pub fn system(content: String) -> HumanMessage {
        HumanMessage::with_participant(Role::System, SYSTEM_NAME, content)
    }

    pub fn with_participant(role: Role, participant: impl Into<Arc<str>>, content: String) -> HumanMessage {
        HumanMessage {
            id: Uuid::new_v4(),
            role,
            participant: participant.into(),
            time_created: Timestamp::now(),
            time_modified: None,
            content: Arc::new(Text::new(content)),
            content_tokens: None,
            content_hash: None,
            moved: false,
        }
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }
}

impl ModelMessage {
    pub fn new(chat: &Chat, config: &Config) -> ModelMessage {
        ModelMessage::with_role(chat, config, Role::Assistant)
    }

    pub fn with_role(chat: &Chat, config: &Config, role: Role) -> ModelMessage {
        ModelMessage {
            id: Uuid::new_v4(),
            role,
            participant: participant(chat, config, role).into(),
            time_created: Timestamp::now(),
            time_modified: None,
            content: Arc::default(),
            content_tokens: None,
            content_hash: None,
            provider: None,
            model: None,
            reasoning: Text::empty(),
            completion_tokens: 0,
            reasoning_tokens: 0,
            reasoning_hash: None,
            timing: Timing::default(),
            finish_reason: None,
            moved: false,
        }
    }

    pub fn duration(&self) -> f64 {
        self.timing.content_duration + self.timing.reasoning_duration
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub fn edit_reasoning(&mut self, reasoning: String) {
        self.reasoning = Arc::new(Text::new(reasoning));
        self.mark_modified();
    }
}

impl Message {
    pub fn id(&self) -> Uuid {
        authored!(self, message => message.id)
    }

    pub fn role(&self) -> Role {
        authored!(self, message => message.role)
    }

    pub fn participant(&self) -> &str {
        authored!(self, message => &message.participant)
    }

    pub fn content(&self) -> &str {
        authored!(self, message => &message.content)
    }

    pub fn text(&self) -> &Arc<Text> {
        authored!(self, message => &message.content)
    }

    pub fn time_created(&self) -> Timestamp {
        authored!(self, message => message.time_created)
    }

    pub fn time_modified(&self) -> Option<Timestamp> {
        authored!(self, message => message.time_modified)
    }

    pub fn model(&self) -> Option<&ModelMessage> {
        match self {
            Message::Human(_) => None,
            Message::Model(message) => Some(message),
        }
    }

    pub fn current_tokens(&self) -> Tokens {
        let current =
            authored!(self, message => message.content_hash.is_none_or(|hash| message.content.matches(&hash)));
        let content = authored!(self, message => message.content_tokens.filter(|_| current));
        match self {
            Message::Human(_) => Tokens { content, completion: None, reasoning: None },
            Message::Model(message) => {
                let reasoned = message.reasoning_hash.is_none_or(|hash| message.reasoning.matches(&hash));
                Tokens {
                    content,
                    completion: current.then_some(message.completion_tokens),
                    reasoning: reasoned.then_some(message.reasoning_tokens),
                }
            }
        }
    }

    pub fn content_tokens(&self) -> (Option<u32>, Option<Hash>) {
        authored!(self, message => (message.content_tokens, message.content_hash))
    }

    pub fn stamp_content_tokens(&mut self, tokens: u32, hash: Hash) {
        authored!(self, message => {
            message.content_tokens = Some(tokens);
            message.content_hash = Some(hash);
        })
    }

    pub fn moved(&self) -> bool {
        authored!(self, message => message.moved)
    }

    pub fn duration(&self) -> f64 {
        match self {
            Message::Human(_) => 0.0,
            Message::Model(message) => message.duration(),
        }
    }

    pub fn edit(&mut self, content: String) {
        authored!(self, message => {
            message.content = Arc::new(Text::new(content));
            message.mark_modified();
        })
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
            authored!(message, message => message.id = Uuid::new_v4());
        }
        self
    }

    pub(super) fn hangs_from(&self, id: Uuid) -> bool {
        self.parent == Some(id) || self.shares.is_some_and(|stretch| stretch.first == id || stretch.last == id)
    }

    pub(super) fn mark_moved(&mut self) {
        for message in &mut self.alternates {
            authored!(message, message => message.moved = true);
        }
    }

    pub fn item_count(&self) -> usize {
        self.alternates.len()
    }

    pub fn message_count(&self) -> u16 {
        container::swipe(self.alternates.len())
    }

    pub(super) fn message_index(&self, id: Uuid) -> Option<usize> {
        self.alternates.iter().position(|message| message.id() == id)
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
