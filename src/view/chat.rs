use std::collections::VecDeque;
use std::sync::Arc;

use uuid::Uuid;

use crate::chat::{self, Branched, Chat, Message, Role, Text, Timestamp, TreeViewKind, Turn, authored};
use crate::config::Config;

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub name: Option<String>,
    pub temporary: bool,
    pub can_continue: bool,
    pub turns: VecDeque<TurnView>,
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
    pub names: Vec<String>,
    pub leaf: Option<usize>,
    pub kind: TreeViewKind,
    pub time_created: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeTurnView {
    pub id: Uuid,
    pub parent: Option<usize>,
    pub shares: Option<TreeLink>,
    pub role: Option<Role>,
    pub content: Arc<Text>,
    pub label: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub active_message: Option<u16>,
    pub message_count: u16,
    pub provider: Option<usize>,
    pub model: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeLink {
    pub first: Option<usize>,
    pub last: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub used: Option<i64>,
    pub size: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnView {
    pub id: Uuid,
    pub was: Option<Uuid>,
    pub index: u32,
    pub enabled: bool,
    pub active_message: Option<u16>,
    pub message_count: u16,
    pub message: Option<MessageView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BranchView {
    pub from: usize,
    pub copies: Vec<(Uuid, TurnView)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GreetingChange {
    pub removed: Option<Uuid>,
    pub seeded: Option<TurnView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageView {
    pub id: Uuid,
    pub role: Role,
    pub participant: Arc<str>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub content: Arc<Text>,
    pub content_tokens: Option<u32>,
    pub generated: bool,
    pub model: Option<ModelView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelView {
    pub provider: Option<Arc<str>>,
    pub model: Option<Arc<str>>,
    pub reasoning: Arc<Text>,
    pub completion_tokens: Option<u32>,
    pub reasoning_tokens: Option<u32>,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
}

fn current(count: Option<u32>, current: bool) -> Option<u32> {
    count.filter(|_| current)
}

impl MessageView {
    pub(crate) fn new(message: &Message) -> MessageView {
        let (content_tokens, _) = message.content_tokens();
        let content_current = message.content_current();
        let model = match message {
            Message::Human(_) => None,
            Message::Model(message) => {
                let stored = message.reasoning_hash;
                Some(ModelView {
                    provider: message.provider.clone(),
                    model: message.model.clone(),
                    reasoning: Arc::clone(&message.reasoning),
                    completion_tokens: current(Some(message.completion_tokens), content_current),
                    reasoning_tokens: current(
                        Some(message.reasoning_tokens),
                        stored.is_none_or(|stored| message.reasoning.matches(&stored)),
                    ),
                    content_duration: message.content_duration,
                    reasoning_duration: message.reasoning_duration,
                    reply_received_time: message.reply_received_time,
                })
            }
        };
        let (id, role, participant, time_created, time_modified) = authored!(message, message => (
            message.id,
            message.role,
            &message.participant,
            message.time_created,
            message.time_modified,
        ));
        MessageView {
            id,
            role,
            participant: Arc::clone(participant),
            time_created,
            time_modified,
            content: Arc::clone(message.text()),
            content_tokens: current(content_tokens, content_current),
            generated: model.is_some(),
            model,
        }
    }
}

impl TurnView {
    pub(crate) fn new(turn: &Turn, index: usize) -> TurnView {
        TurnView {
            id: turn.id,
            was: None,
            index: u32::try_from(index).unwrap_or(u32::MAX),
            enabled: turn.enabled,
            active_message: turn.active_message,
            message_count: turn.message_count(),
            message: turn.active().map(MessageView::new),
        }
    }
}

impl BranchView {
    pub(crate) fn new(chat: &Chat, branched: Branched) -> chat::Result<BranchView> {
        let path = if branched.copies.is_empty() { Vec::new() } else { chat.path() };
        let (from, above) = (branched.from, chat.above());
        let copies = (branched.copies.into_iter().enumerate())
            .map(|(at, (original, copy))| {
                let placed = (from + at).checked_sub(above).and_then(|at| path.get(at).copied());
                let placed = placed.filter(|turn| turn.id == copy);
                Ok((original, TurnView::new(placed.map_or_else(|| chat.find_turn(copy), Ok)?, from + at)))
            })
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
    pub(crate) fn new(chat: &Chat, top: Option<Uuid>) -> LoadView {
        let above = chat.above();
        let end = match top {
            Some(top) => chat.position(top).unwrap_or(above),
            None => chat.item_count(),
        };
        let turns = (above..end).filter_map(|at| Some(TurnView::new(chat.path_turn(at)?, at))).collect();
        LoadView { turns, loading: loading(chat) }
    }
}

const NOWHERE: usize = usize::MAX;

fn ends(link: TreeLink) -> (usize, usize) {
    (link.first.unwrap_or(NOWHERE), link.last.unwrap_or(NOWHERE))
}

fn named(names: &mut Vec<String>, name: Option<&Arc<str>>) -> Option<usize> {
    let name = name?;
    Some(names.iter().position(|known| **known == **name).unwrap_or_else(|| {
        names.push(name.to_string());
        names.len() - 1
    }))
}

impl TreeView {
    pub(crate) fn new(chat: &Chat) -> TreeView {
        let at = chat.placed_indexes();
        let order = written(chat, &at);
        let mut placed = vec![0; chat.turns.len()];
        for (position, &index) in order.iter().enumerate() {
            placed[index] = position;
        }
        let find = |id: Uuid| at(id).map(|index| placed[index]);
        let mut names = Vec::new();
        let empty = Arc::new(Text::default());
        let turns = (order.iter().map(|&index| &chat.turns[index]))
            .map(|turn| {
                let message = turn.active();
                let times = message.map(|message| authored!(message, m => (m.time_created, m.time_modified)));
                let (provider, model) = match message {
                    Some(Message::Model(message)) => (message.provider.as_ref(), message.model.as_ref()),
                    _ => (None, None),
                };
                TreeTurnView {
                    id: turn.id,
                    parent: turn.parent.and_then(find),
                    shares: turn
                        .shares
                        .map(|stretch| TreeLink { first: find(stretch.first), last: find(stretch.last) }),
                    role: message.map(Message::role),
                    content: Arc::clone(message.map_or(&empty, |message| authored!(message, m => &m.content))),
                    label: turn.label.clone(),
                    time_created: times.map_or(turn.time_created, |(created, _)| created),
                    time_modified: times.and_then(|(_, modified)| modified),
                    active_message: turn.active_message,
                    message_count: turn.message_count(),
                    provider: named(&mut names, provider),
                    model: named(&mut names, model),
                }
            })
            .collect();
        let leaf = chat.leaf().and_then(find);
        TreeView { turns, names, leaf, kind: chat.state.tree_view, time_created: chat.time_created }
    }

    pub fn shared_turns(&self, link: usize) -> Vec<usize> {
        let Some(shares) = self.turns[link].shares else {
            return Vec::new();
        };
        let node = |at: usize| self.turns.get(at).map(|turn| (turn.parent, turn.shares.map(ends)));
        chat::shared_positions(link, ends(shares), self.turns.len(), node)
    }
}

fn written(chat: &Chat, at: &impl Fn(Uuid) -> Option<usize>) -> Vec<usize> {
    let mut children = vec![Vec::new(); chat.turns.len()];
    let mut roots = Vec::new();
    for (index, turn) in chat.turns.iter().enumerate() {
        match turn.parent.and_then(at) {
            Some(parent) => children[parent].push(index),
            None => roots.push(index),
        }
    }
    let mut first: Vec<usize> = (0..chat.turns.len()).collect();
    let mut stack: Vec<(usize, bool)> = roots.into_iter().map(|root| (root, false)).collect();
    while let Some((node, visited)) = stack.pop() {
        if visited {
            first[node] = children[node].iter().fold(first[node], |least, &child| least.min(first[child]));
        } else {
            stack.push((node, true));
            stack.extend(children[node].iter().map(|&child| (child, false)));
        }
    }
    let mut order: Vec<usize> = (0..chat.turns.len()).collect();
    order.sort_by_key(|&index| (first[index], index));
    order
}
