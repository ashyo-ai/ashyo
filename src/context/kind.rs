
use serde::Serialize;

use crate::chat::Chat;
use crate::prompt::{Candidate, CandidateKind};

/// The group of items an overview totals together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    SystemPrompt,
    Injections,
    ChatHistory,
}

/// Where an item comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    ContextTemplate,
    ChatHistory,
}

/// When the planner may evict an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Eviction {
    Never,
    /// When the prompt overflows the budget.
    Overflow,
}

/// A fact an item's header shows, after its separator when the item has it.
#[derive(Clone, Copy)]
enum Fact {
    /// The kind's label.
    Label,
    /// The one-based position of the item's turn in the chat.
    Ordinal,
    /// The item's participant.
    Participant,
}

impl Fact {
    fn separator(self) -> &'static str {
        match self {
            Fact::Label => "",
            Fact::Ordinal => " ",
            Fact::Participant => " · ",
        }
    }

    fn resolve(self, item: &Candidate, chat: Option<&Chat>) -> Option<String> {
        match self {
            Fact::Label => Some(item.kind.label().to_owned()),
            Fact::Ordinal => {
                let parent = item.parent_id.as_deref()?;
                let index = chat?.turns.iter().position(|turn| turn.id == parent)?;
                Some((index + 1).to_string())
            }
            Fact::Participant => item.participant.clone(),
        }
    }
}

/// A declared kind.
struct KindEntry {
    kind: CandidateKind,
    evictable: bool,
    header: &'static [Fact],
}

/// A declared category and its kinds, in declaration order.
struct CategoryEntry {
    category: Category,
    origin: Origin,
    /// Whether an overview counts its items.
    count: bool,
    /// Whether an overview breaks it down by kind.
    children: bool,
    /// Whether an undeclared kind belongs to it.
    fallback: bool,
    kinds: &'static [KindEntry],
}

/// The header of a kind declaring none: its label.
const LABEL_HEADER: &[Fact] = &[Fact::Label];

const fn kind(kind: CandidateKind) -> KindEntry {
    KindEntry {
        kind,
        evictable: false,
        header: LABEL_HEADER,
    }
}

/// The categories, in overview order.
const CATEGORIES: &[CategoryEntry] = &[
    CategoryEntry {
        category: Category::SystemPrompt,
        origin: Origin::ContextTemplate,
        count: false,
        children: false,
        fallback: false,
        kinds: &[kind(CandidateKind::SystemPrompt)],
    },
    CategoryEntry {
        category: Category::Injections,
        origin: Origin::ContextTemplate,
        count: true,
        children: true,
        fallback: true,
        kinds: &[
            kind(CandidateKind::CharacterDescription),
            kind(CandidateKind::CharacterPersonality),
            KindEntry {
                kind: CandidateKind::CharacterExampleMessages,
                evictable: true,
                header: &[Fact::Label, Fact::Participant],
            },
            kind(CandidateKind::Scenario),
            kind(CandidateKind::Persona),
        ],
    },
    CategoryEntry {
        category: Category::ChatHistory,
        origin: Origin::ChatHistory,
        count: true,
        children: false,
        fallback: false,
        kinds: &[KindEntry {
            kind: CandidateKind::ChatMessage,
            evictable: true,
            header: &[Fact::Label, Fact::Ordinal, Fact::Participant],
        }],
    },
];

/// The declaration holds exactly one fallback category and declares each kind once.
const _: () = {
    let mut fallbacks = 0;
    let mut i = 0;
    while i < CATEGORIES.len() {
        if CATEGORIES[i].fallback {
            fallbacks += 1;
        }
        let mut j = 0;
        while j < CATEGORIES[i].kinds.len() {
            let kind = CATEGORIES[i].kinds[j].kind as usize;
            let mut k = i;
            let mut l = j + 1;
            while k < CATEGORIES.len() {
                while l < CATEGORIES[k].kinds.len() {
                    assert!(
                        CATEGORIES[k].kinds[l].kind as usize != kind,
                        "Duplicate context item kind."
                    );
                    l += 1;
                }
                k += 1;
                l = 0;
            }
            j += 1;
        }
        i += 1;
    }
    assert!(
        fallbacks == 1,
        "Exactly one context item category must be the fallback."
    );
};

fn find_kind(kind: CandidateKind) -> Option<(&'static CategoryEntry, &'static KindEntry)> {
    CATEGORIES.iter().find_map(|category| {
        category
            .kinds
            .iter()
            .find(|entry| entry.kind == kind)
            .map(|entry| (category, entry))
    })
}

/// The category of `kind`: its declared one, else the fallback.
fn category_entry(kind: CandidateKind) -> &'static CategoryEntry {
    find_kind(kind).map_or_else(
        || {
            CATEGORIES
                .iter()
                .find(|category| category.fallback)
                .expect("the declaration holds a fallback category")
        },
        |(category, _)| category,
    )
}

impl CandidateKind {
    /// The kind's label.
    pub fn label(self) -> &'static str {
        match self {
            CandidateKind::SystemPrompt => "System prompt",
            CandidateKind::Persona => "Persona · Description",
            CandidateKind::CharacterDescription => "Character · Description",
            CandidateKind::CharacterPersonality => "Character · Personality",
            CandidateKind::CharacterExampleMessages => "Character · Example Messages",
            CandidateKind::Scenario => "Character · Scenario",
            CandidateKind::ChatMessage => "Turn",
            CandidateKind::UserFillerMessage => "User Filler Message",
        }
    }

    /// The kind's category: its declared one, else the fallback.
    pub fn category(self) -> Category {
        category_entry(self).category
    }

    /// Whether the planner may evict an item of the kind; an undeclared kind never.
    pub fn is_evictable(self) -> bool {
        find_kind(self).is_some_and(|(_, entry)| entry.evictable)
    }
}

/// How an item presents: its category, origin, eviction, and header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presentation {
    pub category: Category,
    pub origin: Origin,
    pub eviction: Eviction,
    pub header: String,
}

impl Candidate {
    /// The item's header: the facts its kind declares, or its label, each after its separator
    /// when the item has it. The turn ordinal is read from `chat`, and left out without one.
    pub fn header(&self, chat: Option<&Chat>) -> String {
        let header = find_kind(self.kind).map_or(LABEL_HEADER, |(_, entry)| entry.header);
        let mut out = String::new();
        for fact in header {
            if let Some(value) = fact.resolve(self, chat) {
                out.push_str(fact.separator());
                out.push_str(&value);
            }
        }
        out
    }

    /// How the item presents, its turn ordinal read from `chat`.
    pub fn presentation(&self, chat: Option<&Chat>) -> Presentation {
        let category = category_entry(self.kind);
        Presentation {
            category: category.category,
            origin: category.origin,
            eviction: if self.kind.is_evictable() {
                Eviction::Overflow
            } else {
                Eviction::Never
            },
            header: self.header(chat),
        }
    }
}

/// The items of one category.
#[derive(Debug, Clone, PartialEq)]
pub struct Group<'a> {
    pub category: Category,
    /// In item order.
    pub items: Vec<&'a Candidate>,
    /// How many items there are, for a category that counts them.
    pub count: Option<usize>,
    /// For a category broken down by kind, the items of each kind that has any: the declared
    /// kinds in declaration order, then undeclared ones in item order.
    pub children: Vec<GroupChild<'a>>,
}

/// The items of one kind in a group.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupChild<'a> {
    pub kind: CandidateKind,
    pub items: Vec<&'a Candidate>,
}

fn collect_group_children<'a>(
    category: &CategoryEntry,
    items: &[&'a Candidate],
) -> Vec<GroupChild<'a>> {
    if !category.children {
        return Vec::new();
    }
    let mut kinds: Vec<CandidateKind> = category.kinds.iter().map(|entry| entry.kind).collect();
    for item in items {
        if !kinds.contains(&item.kind) {
            kinds.push(item.kind);
        }
    }
    kinds
        .into_iter()
        .filter_map(|kind| {
            let children: Vec<&Candidate> = items
                .iter()
                .copied()
                .filter(|item| item.kind == kind)
                .collect();
            (!children.is_empty()).then_some(GroupChild {
                kind,
                items: children,
            })
        })
        .collect()
}

/// `items` partitioned by category, one group per category in declaration order, each empty
/// one included.
pub fn collect_context_item_groups<'a>(
    items: impl IntoIterator<Item = &'a Candidate>,
) -> Vec<Group<'a>> {
    let items: Vec<&Candidate> = items.into_iter().collect();
    CATEGORIES
        .iter()
        .map(|category| {
            let members: Vec<&Candidate> = items
                .iter()
                .copied()
                .filter(|item| item.kind.category() == category.category)
                .collect();
            Group {
                category: category.category,
                count: category.count.then_some(members.len()),
                children: collect_group_children(category, &members),
                items: members,
            }
        })
        .collect()
}
