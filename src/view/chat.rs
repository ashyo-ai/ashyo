use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use uuid::Uuid;

use crate::chat::{self, Branched, Chat, Role, Text, Timestamp, TreeViewKind, Turn};
use crate::config::{Config, Protocol};

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub name: String,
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
    pub turn: Arc<Turn>,
    pub index: u32,
    pub was: Option<Uuid>,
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

impl TurnView {
    pub(crate) fn new(turn: &Arc<Turn>, index: usize) -> TurnView {
        TurnView { turn: Arc::clone(turn), index: u32::try_from(index).unwrap_or(u32::MAX), was: None }
    }
}

impl Deref for TurnView {
    type Target = Turn;

    fn deref(&self) -> &Turn {
        &self.turn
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
    chat.unloaded.as_ref().map(|unloaded| {
        if unloaded.path { Loading::Branches } else { Loading::Path(unloaded.read, unloaded.read + unloaded.above) }
    })
}

impl ChatView {
    pub(crate) fn new(chat: &Chat, config: &Config, temporary: bool) -> ChatView {
        let above = chat.above();
        let path = chat.path().into_iter().enumerate();
        ChatView {
            name: chat.name.clone().unwrap_or_else(|| chat::default_name(chat.time_created, &chat.id)),
            temporary,
            can_continue: chat.state.protocol(config).is_some_and(Protocol::continues_message),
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
                let times = message.map(|message| (message.time_created, message.time_modified));
                let (provider, model) = match message.and_then(|message| message.reply.as_deref()) {
                    Some(model) => (model.provider.as_ref(), model.model.as_ref()),
                    None => (None, None),
                };
                TreeTurnView {
                    id: turn.id,
                    parent: turn.parent.and_then(find),
                    shares: turn
                        .shares
                        .map(|stretch| TreeLink { first: find(stretch.first), last: find(stretch.last) }),
                    role: message.map(|message| message.role),
                    content: Arc::clone(message.map_or(&empty, |message| &message.content)),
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
