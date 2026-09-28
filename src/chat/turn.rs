//! Turn and message construction and behavior. A turn or message on its own marks only itself
//! modified; the [`Chat`] methods that reach one through its chat also mark the chat.

use uuid::Uuid;

use super::container;
use super::{Chat, HumanMessage, Message, ModelMessage, Role, Timestamp, Turn};

/// The name `chat` stamps on a message with `role`: its selected persona's for `user`, its
/// selected character's for `assistant`.
fn participant(chat: &Chat, role: Role) -> String {
    let participants = &chat.state.participants;
    match role {
        Role::User => participants.persona.preset.clone(),
        Role::Assistant => participants.character.preset.clone(),
    }
}

impl HumanMessage {
    /// A `user` message holding `content`, with a fresh random (version 4) uuid, created now,
    /// stamped with `chat`'s selected persona.
    pub fn new(chat: &Chat, content: String) -> HumanMessage {
        HumanMessage::with_participant(Role::User, participant(chat, Role::User), content)
    }

    /// A message with `role` holding `content`, with a fresh random (version 4) uuid, created
    /// now, stamped with `participant`: a character's greeting speaks as the character.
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

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }
}

impl ModelMessage {
    /// An empty `assistant` message with a fresh random (version 4) uuid, created now, stamped
    /// with `chat`'s selected character.
    pub fn new(chat: &Chat) -> ModelMessage {
        ModelMessage::with_role(chat, Role::Assistant)
    }

    /// An empty message with `role` and a fresh random (version 4) uuid, created now, stamped
    /// with the name `chat` stamps on a message with `role`: a swipe generates its alternate with
    /// the role of the message it replaces.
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

    /// Seconds spent generating the message: its content and reasoning durations summed.
    pub fn duration(&self) -> f64 {
        self.content_duration + self.reasoning_duration
    }

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    /// Replace the reasoning and mark the message modified.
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

    /// The cached token count of the content, and the hash of the content it counted.
    pub fn content_tokens(&self) -> (Option<u64>, Option<&str>) {
        match self {
            Message::Human(message) => (message.content_tokens, message.content_hash.as_deref()),
            Message::Model(message) => (message.content_tokens, message.content_hash.as_deref()),
        }
    }

    /// Cache `tokens` as the token count of the content hashing to `hash`, without marking the
    /// message modified.
    pub fn stamp_content_tokens(&mut self, tokens: u64, hash: String) {
        let (content_tokens, content_hash) = match self {
            Message::Human(message) => (&mut message.content_tokens, &mut message.content_hash),
            Message::Model(message) => (&mut message.content_tokens, &mut message.content_hash),
        };
        *content_tokens = Some(tokens);
        *content_hash = Some(hash);
    }

    /// Seconds spent generating the message: 0 for a human message.
    pub fn duration(&self) -> f64 {
        match self {
            Message::Human(_) => 0.0,
            Message::Model(message) => message.duration(),
        }
    }

    /// Replace the content and mark the message modified.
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
    /// An enabled, unlabeled turn with a fresh random (version 4) uuid, created now, holding
    /// `message` as its active alternate, hanging from nothing until its chat registers it.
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

    /// A copy of the turn with a fresh random (version 4) uuid, each of its messages copied with
    /// one of its own; its label, parent, and everything else as they are.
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

    /// The number of alternates.
    pub fn item_count(&self) -> usize {
        self.alternates.len()
    }

    /// The alternate with `id`.
    pub fn find_message(&self, id: &str) -> Option<&Message> {
        self.alternates.iter().find(|message| message.id() == id)
    }

    /// The index of the alternate with `id`.
    pub(super) fn message_index(&self, id: &str) -> Option<usize> {
        self.alternates
            .iter()
            .position(|message| message.id() == id)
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
