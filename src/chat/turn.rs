//! On its own a turn or message marks only itself; [`Chat`] methods also mark the chat.

use uuid::Uuid;

use super::container;
use super::{Chat, HumanMessage, Message, ModelMessage, Role, Timestamp, Turn};

fn participant(chat: &Chat, role: Role) -> String {
    let participants = &chat.state.participants;
    match role {
        Role::User => participants.persona.preset.clone(),
        Role::Assistant => participants.character.preset.clone(),
    }
}

impl HumanMessage {
    pub fn new(chat: &Chat, content: String) -> HumanMessage {
        HumanMessage::with_participant(Role::User, participant(chat, Role::User), content)
    }

    /// A character's greeting speaks as the character.
    pub fn with_participant(role: Role, participant: String, content: String) -> HumanMessage {
        HumanMessage {
            id: Uuid::new_v4().to_string(),
            role,
            participant,
            time_created: Timestamp::now(),
            time_modified: None,
            content,
            content_tokens: None,
            content_hash: None,
        }
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }
}

impl ModelMessage {
    pub fn new(chat: &Chat) -> ModelMessage {
        ModelMessage::with_role(chat, Role::Assistant)
    }

    /// A swipe generates its alternate with the role of the message it replaces.
    pub fn with_role(chat: &Chat, role: Role) -> ModelMessage {
        ModelMessage {
            id: Uuid::new_v4().to_string(),
            role,
            participant: participant(chat, role),
            time_created: Timestamp::now(),
            time_modified: None,
            content: String::new(),
            content_tokens: None,
            content_hash: None,
            provider: None,
            model: None,
            reasoning: String::new(),
            completion_tokens: 0,
            reasoning_tokens: 0,
            reasoning_hash: None,
            content_duration: 0.0,
            reasoning_duration: 0.0,
            reply_received_time: None,
            finish_reason: None,
        }
    }

    pub fn duration(&self) -> f64 {
        self.content_duration + self.reasoning_duration
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub fn edit_reasoning(&mut self, reasoning: String) {
        self.reasoning = reasoning;
        self.mark_modified();
    }
}

impl Message {
    pub fn id(&self) -> &str {
        match self {
            Message::Human(message) => &message.id,
            Message::Model(message) => &message.id,
        }
    }

    pub fn role(&self) -> Role {
        match self {
            Message::Human(message) => message.role,
            Message::Model(message) => message.role,
        }
    }

    pub fn participant(&self) -> &str {
        match self {
            Message::Human(message) => &message.participant,
            Message::Model(message) => &message.participant,
        }
    }

    pub fn content(&self) -> &str {
        match self {
            Message::Human(message) => &message.content,
            Message::Model(message) => &message.content,
        }
    }

    pub fn content_tokens(&self) -> (Option<u64>, Option<&str>) {
        match self {
            Message::Human(message) => (message.content_tokens, message.content_hash.as_deref()),
            Message::Model(message) => (message.content_tokens, message.content_hash.as_deref()),
        }
    }

    /// Does not mark the message modified.
    pub fn stamp_content_tokens(&mut self, tokens: u64, hash: String) {
        let (content_tokens, content_hash) = match self {
            Message::Human(message) => (&mut message.content_tokens, &mut message.content_hash),
            Message::Model(message) => (&mut message.content_tokens, &mut message.content_hash),
        };
        *content_tokens = Some(tokens);
        *content_hash = Some(hash);
    }

    pub fn duration(&self) -> f64 {
        match self {
            Message::Human(_) => 0.0,
            Message::Model(message) => message.duration(),
        }
    }

    pub fn edit(&mut self, content: String) {
        match self {
            Message::Human(message) => {
                message.content = content;
                message.mark_modified();
            }
            Message::Model(message) => {
                message.content = content;
                message.mark_modified();
            }
        }
    }
}

impl Turn {
    /// Hangs from nothing until its chat registers it.
    pub fn new(message: Message) -> Turn {
        let mut turn = Turn {
            id: Uuid::new_v4().to_string(),
            parent: None,
            label: None,
            enabled: true,
            time_created: Timestamp::now(),
            time_modified: None,
            active_message: None,
            alternates: Vec::new(),
        };
        turn.append_item(message);
        turn
    }

    /// Copies each message with a fresh uuid; label, parent, and all else stay as they are.
    pub(super) fn copied(&self) -> Turn {
        let mut turn = self.clone();
        turn.id = Uuid::new_v4().to_string();
        for message in &mut turn.alternates {
            let id = match message {
                Message::Human(message) => &mut message.id,
                Message::Model(message) => &mut message.id,
            };
            *id = Uuid::new_v4().to_string();
        }
        turn
    }

    pub fn item_count(&self) -> usize {
        self.alternates.len()
    }

    pub fn find_message(&self, id: &str) -> Option<&Message> {
        self.alternates.iter().find(|message| message.id() == id)
    }

    pub(super) fn message_index(&self, id: &str) -> Option<usize> {
        self.alternates
            .iter()
            .position(|message| message.id() == id)
    }

    pub fn active(&self) -> Option<&Message> {
        self.active_message.map(|index| &self.alternates[index])
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    /// Keeps the active alternate active; panics if `index` exceeds the alternate count.
    pub fn insert_item(&mut self, index: usize, message: Message) {
        container::insert(
            &mut self.alternates,
            &mut self.active_message,
            index,
            message,
        );
        self.mark_modified();
    }

    /// Deleting the active alternate activates the next, or the new last; panics if out of range.
    pub fn delete_item(&mut self, index: usize) -> Message {
        let message = container::delete(&mut self.alternates, &mut self.active_message, index);
        self.mark_modified();
        message
    }

    pub fn append_item(&mut self, message: Message) {
        container::append(&mut self.alternates, &mut self.active_message, message);
        self.mark_modified();
    }

    /// Keeps the active alternate active; panics if either index is out of range.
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

    pub fn toggle(&mut self) {
        if self.enabled {
            self.disable();
        } else {
            self.enable();
        }
    }

    /// False, changing nothing, when the turn has no alternates.
    pub fn cycle_left(&mut self) -> bool {
        let count = self.item_count();
        self.cycle(|active| (active + count - 1) % count)
    }

    /// False, changing nothing, when the turn has no alternates.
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
