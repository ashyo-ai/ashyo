
use serde::Serialize;

use crate::chat::{Chat, Message, Role, Timestamp, Turn};
use crate::config::Config;
use crate::context::hash_context_content;

/// A chat as a frontend shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatView {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    /// Whether it is the temporary chat, never saved.
    pub temporary: bool,
    /// Whether its connection's protocol continues a message.
    pub can_continue: bool,
    pub turns: Vec<TurnView>,
}

/// How much of its context a chat's prompts use, as a frontend's meter reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ContextUsage {
    /// The total tokens of the last prompt built for the chat this session, as its itemization
    /// totals them; none before one was.
    pub used: Option<i64>,
    /// The connection's context size, through the chat's overrides; none when it has none.
    pub size: Option<i64>,
}

/// A turn as a frontend shows it: its place, and its active message.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnView {
    pub id: String,
    /// Its position among the chat's turns, from 0.
    pub index: usize,
    pub enabled: bool,
    pub active_message: Option<usize>,
    pub message_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageDeletion {
    /// The id of the message's turn.
    pub id: String,
    /// Whether the turn was unregistered, the message having been its only alternate.
    pub deleted: bool,
    /// The turn without the message, unless it was unregistered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnView>,
}

/// A message as a frontend shows it. A count is null once the text it counted was edited.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageView {
    pub id: String,
    pub role: Role,
    /// The persona or character name the message was stamped with.
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: String,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
    pub generated: bool,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelView>,
}

/// What a generated message adds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelView {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning: String,
    pub completion_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub reasoning_hash: Option<String>,
    /// Seconds.
    pub content_duration: f64,
    /// Seconds.
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
    pub finish_reason: Option<String>,
}

/// Whether a count stamped with `hash` still counts `text`: it has no hash, or the hash is
/// `text`'s.
fn count_current(hash: Option<&str>, text: &str) -> bool {
    hash.is_none_or(|hash| hash == hash_context_content(text))
}

/// `count` unless the text it counted is no longer the text.
fn current(count: Option<u64>, current: bool) -> Option<u64> {
    count.filter(|_| current)
}

impl MessageView {
    /// `message` as a frontend shows it: the content and completion counts null once the
    /// content was edited, the reasoning count once the reasoning was.
    pub(crate) fn new(message: &Message) -> MessageView {
        let (content_tokens, content_hash) = message.content_tokens();
        let content_current = count_current(content_hash, message.content());
        let model = match message {
            Message::Human(_) => None,
            Message::Model(message) => {
                let hash = message.reasoning_hash.as_deref();
                Some(ModelView {
                    provider: message.provider.clone(),
                    model: message.model.clone(),
                    reasoning: message.reasoning.clone(),
                    completion_tokens: current(Some(message.completion_tokens), content_current),
                    reasoning_tokens: current(
                        Some(message.reasoning_tokens),
                        count_current(hash, &message.reasoning),
                    ),
                    reasoning_hash: message.reasoning_hash.clone(),
                    content_duration: message.content_duration,
                    reasoning_duration: message.reasoning_duration,
                    reply_received_time: message.reply_received_time,
                    finish_reason: message.finish_reason.clone(),
                })
            }
        };
        let (id, role, participant, time_created, time_modified) = match message {
            Message::Human(message) => (
                &message.id,
                message.role,
                &message.participant,
                message.time_created,
                message.time_modified,
            ),
            Message::Model(message) => (
                &message.id,
                message.role,
                &message.participant,
                message.time_created,
                message.time_modified,
            ),
        };
        MessageView {
            id: id.clone(),
            role,
            participant: participant.clone(),
            time_created,
            time_modified,
            content: message.content().to_owned(),
            content_tokens: current(content_tokens, content_current),
            content_hash: content_hash.map(str::to_owned),
            generated: model.is_some(),
            model,
        }
    }
}

impl TurnView {
    /// `turn`, at `index` among its chat's turns, as a frontend shows it.
    pub(crate) fn new(turn: &Turn, index: usize) -> TurnView {
        TurnView {
            id: turn.id.clone(),
            index,
            enabled: turn.enabled,
            active_message: turn.active_message,
            message_count: turn.item_count(),
            message: turn.active().map(MessageView::new),
        }
    }
}

impl ChatView {
    /// `chat` as a frontend shows it, `temporary` if it is the temporary chat.
    pub(crate) fn new(chat: &Chat, config: &Config, temporary: bool) -> ChatView {
        ChatView {
            id: chat.id.clone(),
            name: chat.name.clone(),
            time_created: chat.time_created,
            time_modified: chat.time_modified,
            temporary,
            can_continue: chat
                .protocol(config)
                .is_some_and(|protocol| protocol.continues_message()),
            turns: chat
                .turns
                .iter()
                .enumerate()
                .map(|(index, turn)| TurnView::new(turn, index))
                .collect(),
        }
    }
}
