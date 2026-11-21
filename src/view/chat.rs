use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use uuid::Uuid;

use crate::chat::{self, Branched, Chat, Turn};

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub name: String,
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
    pub(crate) fn new(chat: &Chat) -> ChatView {
        let above = chat.above();
        let path = chat.path().into_iter().enumerate();
        ChatView {
            name: chat.name.clone().unwrap_or_else(|| chat::default_name(chat.time_created, &chat.id)),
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
