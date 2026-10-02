use crate::chat::{Chat, Message, Role, Timestamp, TreeViewKind, Turn, authored, collapse_extra_whitespace};
use crate::config::Config;
use crate::context::hash_context_content;

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub temporary: bool,
    pub can_continue: bool,
    pub turns: Vec<TurnView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeView {
    pub turns: Vec<TreeTurnView>,
    pub leaf: Option<String>,
    pub kind: TreeViewKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeTurnView {
    pub id: String,
    pub parent: Option<String>,
    pub role: Option<Role>,
    pub participant: Option<String>,
    pub content: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub used: Option<i64>,
    pub size: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnView {
    pub id: String,
    pub index: usize,
    pub enabled: bool,
    pub active_message: Option<usize>,
    pub message_count: usize,
    pub message: Option<MessageView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageDeletion {
    pub id: String,
    pub deleted: bool,
    pub turn: Option<TurnView>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GreetingChange {
    pub removed: Option<String>,
    pub seeded: Option<TurnView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageView {
    pub id: String,
    pub role: Role,
    pub participant: String,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: String,
    pub content_tokens: Option<u64>,
    pub content_hash: Option<String>,
    pub generated: bool,
    pub model: Option<ModelView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelView {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning: String,
    pub completion_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub reasoning_hash: Option<String>,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
    pub finish_reason: Option<String>,
}

fn count_current(hash: Option<&str>, text: &str) -> bool {
    hash.is_none_or(|hash| hash == hash_context_content(text))
}

fn current(count: Option<u64>, current: bool) -> Option<u64> {
    count.filter(|_| current)
}

impl MessageView {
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
                    reasoning_tokens: current(Some(message.reasoning_tokens), count_current(hash, &message.reasoning)),
                    reasoning_hash: message.reasoning_hash.clone(),
                    content_duration: message.content_duration,
                    reasoning_duration: message.reasoning_duration,
                    reply_received_time: message.reply_received_time,
                    finish_reason: message.finish_reason.clone(),
                })
            }
        };
        let (id, role, participant, time_created, time_modified) = authored!(message, message => (
            &message.id,
            message.role,
            &message.participant,
            message.time_created,
            message.time_modified,
        ));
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
    pub(crate) fn new(chat: &Chat, config: &Config, temporary: bool) -> ChatView {
        ChatView {
            id: chat.id.clone(),
            name: chat.name.clone(),
            time_created: chat.time_created,
            time_modified: chat.time_modified,
            temporary,
            can_continue: chat.protocol(config).is_some_and(|protocol| protocol.continues_message()),
            turns: chat.path().into_iter().enumerate().map(|(index, turn)| TurnView::new(turn, index)).collect(),
        }
    }
}

impl TreeView {
    pub(crate) fn new(chat: &Chat) -> TreeView {
        let turns = (chat.turns.iter())
            .map(|turn| {
                let message = turn.active();
                TreeTurnView {
                    id: turn.id.clone(),
                    parent: turn.parent.clone(),
                    role: message.map(Message::role),
                    participant: message.map(|message| message.participant().to_owned()),
                    content: message.map(|message| collapse_extra_whitespace(message.content())).unwrap_or_default(),
                    label: turn.label.clone(),
                }
            })
            .collect();
        TreeView { turns, leaf: chat.leaf().map(str::to_owned), kind: chat.state.tree_view }
    }
}
