use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::chat::{self, Branched, Chat, Message, Role, Text, Timestamp, TreeViewKind, Turn, authored};
use crate::config::Config;
use crate::context::hash_context_content;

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
    pub id: String,
    pub parent: Option<usize>,
    pub shares: Option<TreeLink>,
    pub role: Option<Role>,
    pub content: Arc<Text>,
    pub label: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub active_message: Option<usize>,
    pub message_count: usize,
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
    pub id: String,
    pub was: Option<String>,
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
    pub content: Arc<Text>,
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
        let (content_tokens, _) = message.content_tokens();
        let content_current = message.content_current();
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
            id: turn.id.clone(),
            was: None,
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
        let path = if branched.copies.is_empty() { Vec::new() } else { chat.path() };
        let (from, above) = (branched.from, chat.above());
        let copies = (branched.copies.into_iter().enumerate())
            .map(|(at, (original, copy))| {
                let placed = (from + at).checked_sub(above).and_then(|at| path.get(at).copied());
                let placed = placed.filter(|turn| turn.id == copy);
                Ok((original, TurnView::new(placed.map_or_else(|| chat.find_turn(&copy), Ok)?, from + at)))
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
    pub(crate) fn new(chat: &Chat, top: Option<&str>) -> LoadView {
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

fn named(names: &mut Vec<String>, name: Option<&String>) -> Option<usize> {
    let name = name?;
    Some(names.iter().position(|known| known == name).unwrap_or_else(|| {
        names.push(name.clone());
        names.len() - 1
    }))
}

impl TreeView {
    pub(crate) fn new(chat: &Chat) -> TreeView {
        let at = chat.at();
        let order = written(chat, &at);
        let mut placed = vec![0; chat.turns.len()];
        for (position, &index) in order.iter().enumerate() {
            placed[index] = position;
        }
        let find = |id: &str| at.get(id).map(|&index| placed[index]);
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
                    id: turn.id.clone(),
                    parent: turn.parent.as_deref().and_then(find),
                    shares: (turn.shares.as_ref())
                        .map(|stretch| TreeLink { first: find(&stretch.first), last: find(&stretch.last) }),
                    role: message.map(Message::role),
                    content: Arc::clone(message.map_or(&empty, |message| authored!(message, m => &m.content))),
                    label: turn.label.clone(),
                    time_created: times.map_or(turn.time_created, |(created, _)| created),
                    time_modified: times.and_then(|(_, modified)| modified),
                    active_message: turn.active_message,
                    message_count: turn.item_count(),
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

fn written(chat: &Chat, at: &HashMap<String, usize>) -> Vec<usize> {
    let mut children = vec![Vec::new(); chat.turns.len()];
    let mut roots = Vec::new();
    for (index, turn) in chat.turns.iter().enumerate() {
        match turn.parent.as_deref().and_then(|parent| at.get(parent)) {
            Some(&parent) => children[parent].push(index),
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
