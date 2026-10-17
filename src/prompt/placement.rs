use std::borrow::Borrow;
use std::cmp::Reverse;

use serde::{Deserialize, Serialize};

use super::{Candidate, CandidateKind, Role};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    #[default]
    Top,
    Depth(usize),
    AfterHistory,
}

impl Placement {
    pub fn is_top(&self) -> bool {
        *self == Placement::Top
    }

    pub fn label(self, role: Role) -> Option<String> {
        match self {
            Placement::Top => None,
            Placement::Depth(depth) => Some(format!("Depth {depth} · {}", role.label())),
            Placement::AfterHistory => Some("After history".to_owned()),
        }
    }

    fn depth(self) -> Option<usize> {
        match self {
            Placement::Depth(depth) => Some(depth),
            Placement::Top | Placement::AfterHistory => None,
        }
    }
}

fn role_order(role: Role) -> u8 {
    match role {
        Role::Assistant => 0,
        Role::User => 1,
        Role::System => 2,
    }
}

pub(super) fn arrange_items<C: Borrow<Candidate>>(items: &[C], continuing: bool) -> Vec<usize> {
    let item = |index: usize| items[index].borrow();
    let (placed, kept): (Vec<usize>, Vec<usize>) = (0..items.len()).partition(|&index| !item(index).placement.is_top());
    if placed.is_empty() {
        return kept;
    }
    let messages: Vec<usize> =
        (0..kept.len()).filter(|&at| item(kept[at]).kind == CandidateKind::ChatMessage).collect();
    let end = match messages.last() {
        Some(&last) if continuing => last,
        Some(&last) => last + 1,
        None => (kept.iter()).position(|&index| item(index).kind == CandidateKind::SysgenPrompt).unwrap_or(kept.len()),
    };
    let gap = |placement: Placement| match placement.depth() {
        Some(depth) if depth > 0 && !messages.is_empty() => messages[messages.len().saturating_sub(depth)],
        _ => end,
    };
    let mut placed: Vec<(usize, usize)> = placed.into_iter().map(|index| (gap(item(index).placement), index)).collect();
    placed.sort_by_key(|&(gap, index)| (gap, Reverse(item(index).placement.depth()), role_order(item(index).role)));
    let mut placed = placed.into_iter().peekable();
    let mut arranged = Vec::with_capacity(items.len());
    for at in 0..=kept.len() {
        while let Some((_, index)) = placed.next_if(|&(gap, _)| gap == at) {
            arranged.push(index);
        }
        arranged.extend(kept.get(at));
    }
    arranged
}
