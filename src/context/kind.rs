use std::collections::HashMap;

use strum::{EnumIter, EnumProperty, IntoEnumIterator, IntoStaticStr};
use uuid::Uuid;

use super::Collector;
use crate::chat::{Chat, Turn};
use crate::prompt::{Candidate, CandidateKind, Placement};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr, EnumIter)]
pub enum Category {
    #[strum(serialize = "System prompt")]
    SystemPrompt,
    Injections,
    #[strum(serialize = "Chat history")]
    ChatHistory,
}

crate::labels!(Category, Origin, Eviction, CandidateKind);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr)]
pub enum Eviction {
    #[strum(serialize = "Eviction: Never")]
    Never,
    #[strum(serialize = "Eviction: On overflow")]
    Overflow,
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

struct Entry {
    category: Category,
    order: u8,
    evictable: bool,
    header: &'static [Fact],
    origin: Origin,
}

const LABEL_HEADER: &[Fact] = &[Fact::Label, Fact::Placement];

const LORE_HEADER: &[Fact] = &[Fact::Label, Fact::Placement, Fact::Entry];

const EXAMPLE_LORE_HEADER: &[Fact] = &[Fact::Label, Fact::Entry, Fact::Participant];

impl CandidateKind {
    fn entry(self) -> Entry {
        use CandidateKind::{
            CharacterDescription, CharacterExampleMessages, CharacterPersonality, ChatMessage, LoreAfterExamples,
            LoreAtDepth, LoreBeforeExamples, LoreEarly, LoreLate, LoreOutlet, Persona, PostHistoryInstructions,
            Scenario, SysgenPrompt, SystemPrompt, UserFillerMessage,
        };
        use Category::Injections;
        use Origin::{ContextTemplate, LoreBook};
        let (category, order, evictable, header, origin): (Category, u8, bool, &'static [Fact], Origin) = match self {
            SystemPrompt => (Category::SystemPrompt, 0, false, LABEL_HEADER, ContextTemplate),
            CharacterDescription => (Injections, 0, false, LABEL_HEADER, ContextTemplate),
            CharacterPersonality => (Injections, 1, false, LABEL_HEADER, ContextTemplate),
            CharacterExampleMessages => {
                (Injections, 2, true, &[Fact::Label, Fact::Placement, Fact::Participant], ContextTemplate)
            }
            LoreBeforeExamples => (Injections, 3, true, EXAMPLE_LORE_HEADER, LoreBook),
            LoreAfterExamples => (Injections, 4, true, EXAMPLE_LORE_HEADER, LoreBook),
            Scenario => (Injections, 5, false, LABEL_HEADER, ContextTemplate),
            Persona => (Injections, 6, false, LABEL_HEADER, ContextTemplate),
            LoreEarly => (Injections, 7, true, LORE_HEADER, LoreBook),
            LoreLate => (Injections, 8, true, LORE_HEADER, LoreBook),
            LoreAtDepth => (Injections, 9, true, &[Fact::Label, Fact::Depth, Fact::Entry], LoreBook),
            PostHistoryInstructions => (Injections, 10, false, LABEL_HEADER, ContextTemplate),
            LoreOutlet | UserFillerMessage | SysgenPrompt => (Injections, 11, false, LABEL_HEADER, ContextTemplate),
            ChatMessage => {
                (Category::ChatHistory, 0, true, &[Fact::Label, Fact::Ordinal, Fact::Participant], Origin::ChatHistory)
            }
        };
        Entry { category, order, evictable, header, origin }
    }

    pub fn overview_label(self) -> &'static str {
        self.get_str("overview").expect("every kind carries an overview label")
    }

    pub fn category(self) -> Category {
        self.entry().category
    }

    pub fn is_evictable(self) -> bool {
        self.entry().evictable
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
        let mut out = String::new();
        for fact in self.kind.entry().header {
            if let Some(value) = fact.resolve(self, numbers) {
                out.push_str(fact.separator());
                out.push_str(&value);
            }
        }
        out
    }

    pub fn presentation(&self, numbers: Numbers) -> Presentation {
        let entry = self.kind.entry();
        let card = (self.provenance.collector == Collector::CharacterCard).then_some(Origin::CharacterCard);
        Presentation {
            category: entry.category,
            origin: card.unwrap_or(entry.origin),
            eviction: if entry.evictable { Eviction::Overflow } else { Eviction::Never },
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

fn collect_group_children<'a>(items: &[&'a Candidate]) -> Vec<GroupChild<'a>> {
    let mut kinds: Vec<CandidateKind> = Vec::new();
    for item in items {
        if !kinds.contains(&item.kind) {
            kinds.push(item.kind);
        }
    }
    kinds.sort_by_key(|kind| kind.entry().order);
    (kinds.into_iter())
        .map(|kind| GroupChild { kind, items: items.iter().copied().filter(|item| item.kind == kind).collect() })
        .collect()
}

pub fn collect_context_item_groups<'a>(items: impl IntoIterator<Item = &'a Candidate>) -> Vec<Group<'a>> {
    let items: Vec<&Candidate> = items.into_iter().collect();
    Category::iter()
        .map(|category| {
            let members: Vec<&Candidate> =
                items.iter().copied().filter(|item| item.kind.category() == category).collect();
            Group {
                category,
                count: (category != Category::SystemPrompt).then_some(members.len()),
                children: if category == Category::Injections { collect_group_children(&members) } else { Vec::new() },
                items: members,
            }
        })
        .collect()
}
