use std::collections::HashMap;

use strum::{EnumProperty, IntoStaticStr};
use uuid::Uuid;

use super::Collector;
use crate::chat::{Chat, Turn};
use crate::prompt::{Candidate, CandidateKind, Placement};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr)]
pub enum Category {
    #[strum(serialize = "System prompt")]
    SystemPrompt,
    Injections,
    #[strum(serialize = "Chat history")]
    ChatHistory,
}

impl Category {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr)]
pub enum Origin {
    #[strum(serialize = "Context Template")]
    ContextTemplate,
    #[strum(serialize = "Chat history")]
    ChatHistory,
    #[strum(serialize = "Lore book")]
    LoreBook,
    #[strum(serialize = "Character card")]
    CharacterCard,
}

impl Origin {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr)]
pub enum Eviction {
    #[strum(serialize = "Eviction: Never")]
    Never,
    #[strum(serialize = "Eviction: On overflow")]
    Overflow,
}

impl Eviction {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy)]
pub enum Numbers<'a> {
    Live(Option<&'a Chat>, Option<&'a Turn>),
    Recorded(&'a HashMap<Uuid, usize>),
}

#[derive(Clone, Copy)]
enum Fact {
    Label,
    Placement,
    Depth,
    Ordinal,
    Participant,
    Entry,
}

impl Fact {
    fn separator(self) -> &'static str {
        match self {
            Fact::Label => "",
            Fact::Depth | Fact::Ordinal => " ",
            Fact::Placement | Fact::Participant | Fact::Entry => " · ",
        }
    }

    fn resolve(self, item: &Candidate, numbers: Numbers) -> Option<String> {
        match self {
            Fact::Label => Some(item.kind.label().to_owned()),
            Fact::Placement => item.placement.label(item.role),
            Fact::Depth => match item.placement {
                Placement::Depth(depth) => Some(format!("{depth} ({})", item.role.label().to_lowercase())),
                Placement::Top | Placement::AfterHistory => None,
            },
            Fact::Ordinal => {
                let parent = Uuid::try_parse(item.parent_id.as_deref()?).ok()?;
                let number = match numbers {
                    Numbers::Recorded(numbers) => *numbers.get(&parent)?,
                    Numbers::Live(chat, draft) => {
                        let chat = chat?;
                        match draft.filter(|draft| draft.id == parent) {
                            Some(draft) => chat.index_under(draft.parent) + 1,
                            None => chat.turn_position(parent).ok()? + 1,
                        }
                    }
                };
                Some(number.to_string())
            }
            Fact::Participant => item.participant.clone(),
            Fact::Entry => item.lore.as_ref().map(|lore| lore.label.clone()).filter(|label| !label.is_empty()),
        }
    }
}

struct KindEntry {
    kind: CandidateKind,
    evictable: bool,
    header: &'static [Fact],
    origin: Option<Origin>,
}

struct CategoryEntry {
    category: Category,
    origin: Origin,
    count: bool,
    children: bool,
    fallback: bool,
    kinds: &'static [KindEntry],
}

const LABEL_HEADER: &[Fact] = &[Fact::Label, Fact::Placement];

const fn kind(kind: CandidateKind) -> KindEntry {
    KindEntry { kind, evictable: false, header: LABEL_HEADER, origin: None }
}

const LORE_HEADER: &[Fact] = &[Fact::Label, Fact::Placement, Fact::Entry];

const fn lore(kind: CandidateKind, header: &'static [Fact]) -> KindEntry {
    KindEntry { kind, evictable: true, header, origin: Some(Origin::LoreBook) }
}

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
                header: &[Fact::Label, Fact::Placement, Fact::Participant],
                origin: None,
            },
            lore(CandidateKind::LoreBeforeExamples, &[Fact::Label, Fact::Entry, Fact::Participant]),
            lore(CandidateKind::LoreAfterExamples, &[Fact::Label, Fact::Entry, Fact::Participant]),
            kind(CandidateKind::Scenario),
            kind(CandidateKind::Persona),
            lore(CandidateKind::LoreEarly, LORE_HEADER),
            lore(CandidateKind::LoreLate, LORE_HEADER),
            lore(CandidateKind::LoreAtDepth, &[Fact::Label, Fact::Depth, Fact::Entry]),
            kind(CandidateKind::PostHistoryInstructions),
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
            origin: None,
        }],
    },
];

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
                    assert!(CATEGORIES[k].kinds[l].kind as usize != kind, "Duplicate context item kind.");
                    l += 1;
                }
                k += 1;
                l = 0;
            }
            j += 1;
        }
        i += 1;
    }
    assert!(fallbacks == 1, "Exactly one context item category must be the fallback.");
};

fn find_kind(kind: CandidateKind) -> Option<(&'static CategoryEntry, &'static KindEntry)> {
    CATEGORIES
        .iter()
        .find_map(|category| category.kinds.iter().find(|entry| entry.kind == kind).map(|entry| (category, entry)))
}

fn category_entry(kind: CandidateKind) -> &'static CategoryEntry {
    find_kind(kind).map_or_else(
        || CATEGORIES.iter().find(|category| category.fallback).expect("the declaration holds a fallback category"),
        |(category, _)| category,
    )
}

impl CandidateKind {
    pub fn label(self) -> &'static str {
        self.into()
    }

    pub fn overview_label(self) -> &'static str {
        self.get_str("overview").expect("every kind carries an overview label")
    }

    pub fn category(self) -> Category {
        category_entry(self).category
    }

    pub fn is_evictable(self) -> bool {
        find_kind(self).is_some_and(|(_, entry)| entry.evictable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presentation {
    pub category: Category,
    pub origin: Origin,
    pub eviction: Eviction,
    pub header: String,
}

impl Candidate {
    pub fn header(&self, numbers: Numbers) -> String {
        let header = find_kind(self.kind).map_or(LABEL_HEADER, |(_, entry)| entry.header);
        let mut out = String::new();
        for fact in header {
            if let Some(value) = fact.resolve(self, numbers) {
                out.push_str(fact.separator());
                out.push_str(&value);
            }
        }
        out
    }

    pub fn presentation(&self, numbers: Numbers) -> Presentation {
        let category = category_entry(self.kind);
        let card = (self.provenance.collector == Collector::CharacterCard).then_some(Origin::CharacterCard);
        let origin = card.or_else(|| find_kind(self.kind).and_then(|(_, entry)| entry.origin));
        Presentation {
            category: category.category,
            origin: origin.unwrap_or(category.origin),
            eviction: if self.kind.is_evictable() { Eviction::Overflow } else { Eviction::Never },
            header: self.header(numbers),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group<'a> {
    pub category: Category,
    pub items: Vec<&'a Candidate>,
    pub count: Option<usize>,
    pub children: Vec<GroupChild<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupChild<'a> {
    pub kind: CandidateKind,
    pub items: Vec<&'a Candidate>,
}

fn collect_group_children<'a>(category: &CategoryEntry, items: &[&'a Candidate]) -> Vec<GroupChild<'a>> {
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
            let children: Vec<&Candidate> = items.iter().copied().filter(|item| item.kind == kind).collect();
            (!children.is_empty()).then_some(GroupChild { kind, items: children })
        })
        .collect()
}

pub fn collect_context_item_groups<'a>(items: impl IntoIterator<Item = &'a Candidate>) -> Vec<Group<'a>> {
    let items: Vec<&Candidate> = items.into_iter().collect();
    CATEGORIES
        .iter()
        .map(|category| {
            let members: Vec<&Candidate> =
                items.iter().copied().filter(|item| item.kind.category() == category.category).collect();
            Group {
                category: category.category,
                count: category.count.then_some(members.len()),
                children: collect_group_children(category, &members),
                items: members,
            }
        })
        .collect()
}
