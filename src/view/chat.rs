use std::sync::Arc;

use crate::chat::{self, Branched, Chat, Message, Role, Timestamp, TreeViewKind, Turn, authored};
use crate::config::Config;
use crate::context::hash_context_content;

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub name: Option<String>,
    pub temporary: bool,
    pub can_continue: bool,
    pub turns: Vec<TurnView>,
    pub above: usize,
    pub loading: Option<Loading>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loading {
    Path(usize, usize),
    Branches,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadView {
    pub turns: Vec<TurnView>,
    pub loading: Option<Loading>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeView {
    pub turns: Vec<TreeTurnView>,
    pub leaf: Option<String>,
    pub kind: TreeViewKind,
    pub time_created: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeTurnView {
    pub id: String,
    pub parent: Option<String>,
    pub role: Option<Role>,
    pub content: Arc<String>,
    pub label: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub active_message: Option<usize>,
    pub message_count: usize,
    pub provider: Option<String>,
    pub model: Option<String>,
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
pub struct BranchView {
    pub from: usize,
    pub copies: Vec<(String, TurnView)>,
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
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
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
                    content_duration: message.content_duration,
                    reasoning_duration: message.reasoning_duration,
                    reply_received_time: message.reply_received_time,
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

impl BranchView {
    pub(crate) fn new(chat: &Chat, branched: Branched) -> chat::Result<BranchView> {
        let from = branched.from;
        let copies = (branched.copies.into_iter().enumerate())
            .map(|(at, (original, copy))| Ok((original, TurnView::new(chat.find_turn(&copy)?, from + at))))
            .collect::<chat::Result<_>>()?;
        Ok(BranchView { from, copies })
    }
}

fn loading(chat: &Chat) -> Option<Loading> {
    chat.unloaded.as_ref().map(|unloaded| match unloaded.path {
        true => Loading::Branches,
        false => Loading::Path(unloaded.read, unloaded.read + unloaded.above),
    })
}

impl ChatView {
    pub(crate) fn new(chat: &Chat, config: &Config, temporary: bool) -> ChatView {
        let above = chat.above();
        let path = chat.path().into_iter().enumerate();
        ChatView {
            name: chat.name.clone(),
            temporary,
            can_continue: chat.protocol(config).is_some_and(|protocol| protocol.continues_message()),
            turns: path.map(|(index, turn)| TurnView::new(turn, above + index)).collect(),
            above,
            loading: loading(chat),
        }
    }
}

impl LoadView {
    pub(crate) fn new(chat: &Chat, top: Option<&str>) -> LoadView {
        let mut turns = Vec::new();
        let mut step = match top {
            Some(top) => chat.loaded_turn(top).and_then(|turn| turn.parent.as_deref()),
            None => chat.leaf(),
        };
        while let Some(turn) = step.and_then(|id| chat.loaded_turn(id)) {
            turns.push(TurnView::new(turn, chat.turn_position(&turn.id).unwrap_or(0)));
            step = turn.parent.as_deref();
        }
        turns.reverse();
        LoadView { turns, loading: loading(chat) }
    }
}

impl TreeView {
    pub(crate) fn new(chat: &Chat) -> TreeView {
        let turns = (chat.turns.iter())
            .map(|turn| {
                let message = turn.active();
                let times = message.map(|message| authored!(message, m => (m.time_created, m.time_modified)));
                let (provider, model) = match message {
                    Some(Message::Model(message)) => (message.provider.clone(), message.model.clone()),
                    _ => (None, None),
                };
                TreeTurnView {
                    id: turn.id.clone(),
                    parent: turn.parent.clone(),
                    role: message.map(Message::role),
                    content: message.map(|message| authored!(message, m => Arc::clone(&m.content))).unwrap_or_default(),
                    label: turn.label.clone(),
                    time_created: times.map_or(turn.time_created, |(created, _)| created),
                    time_modified: times.and_then(|(_, modified)| modified),
                    active_message: turn.active_message,
                    message_count: turn.item_count(),
                    provider,
                    model,
                }
            })
            .collect();
        TreeView {
            turns,
            leaf: chat.leaf().map(str::to_owned),
            kind: chat.state.tree_view,
            time_created: chat.time_created,
        }
    }
}
