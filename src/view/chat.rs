use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use uuid::Uuid;

use crate::chat::{self, Chat, Spliced, Turn};

#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub name: String,
    pub turns: VecDeque<TurnView>,
    pub above: usize,
    pub loading: Option<Loading>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loading {
    pub read: usize,
    pub total: usize,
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChangedTurns {
    pub from: usize,
    pub gone: usize,
    pub turns: Vec<TurnView>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GreetingChange {
    pub removed: Option<Uuid>,
    pub seeded: Option<TurnView>,
}

impl TurnView {
    pub(crate) fn new(turn: &Arc<Turn>, index: usize) -> TurnView {
        TurnView { turn: Arc::clone(turn), index: u32::try_from(index).unwrap_or(u32::MAX) }
    }
}

impl Deref for TurnView {
    type Target = Turn;

    fn deref(&self) -> &Turn {
        &self.turn
    }
}

impl ChangedTurns {
    pub(crate) fn new(chat: &Chat, Spliced { from, gone, laid }: Spliced) -> ChangedTurns {
        let turns = (from..from + laid).filter_map(|at| Some(TurnView::new(chat.turn_at(at)?, at))).collect();
        ChangedTurns { from, gone, turns }
    }
}

fn loading(chat: &Chat) -> Option<Loading> {
    chat.unloaded.is_some().then(|| Loading { read: chat.turns.len(), total: chat.item_count() })
}

impl ChatView {
    pub(crate) fn new(chat: &Chat) -> ChatView {
        let above = chat.above();
        let turns = chat.turns.iter().enumerate();
        ChatView {
            name: chat.name.clone().unwrap_or_else(|| chat::default_name(chat.time_created, &chat.id)),
            turns: turns.map(|(index, turn)| TurnView::new(turn, above + index)).collect(),
            above,
            loading: loading(chat),
        }
    }
}

impl LoadView {
    pub(crate) fn new(chat: &Chat, top: Option<Uuid>) -> LoadView {
        let above = chat.above();
        let end = match top {
            Some(top) => chat.turn_position(top).unwrap_or(above),
            None => chat.item_count(),
        };
        let turns = (above..end).filter_map(|at| Some(TurnView::new(chat.turn_at(at)?, at))).collect();
        LoadView { turns, loading: loading(chat) }
    }
}
