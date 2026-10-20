use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoStaticStr;
use uuid::Uuid;

use super::lore::{
    Activated, LoreReport, LoreRolls, Outlets, Scene, activate_lore, collect_depth_lore_candidates,
    collect_lore_candidates, kind,
};
use super::{Budget, RequestType};
use crate::chat::{self, Chat, Message, Result, Turn};
use crate::config::{Config, ContextSection, ContextTemplate, Kind, LoreBook, LoreInsertionStrategy, LorePosition};
use crate::prompt::{
    Candidate, CandidateKind, Inputs, Macros, OutletFeed, Placement, Role, apply_context_formatting, fill_outlets,
    trim_whitespace,
};
use crate::rules::{self, Rules, Stage};
use crate::text::example_blocks;

const SYSTEM_PROMPT_PRIORITY: i32 = 1000;

const CONTEXT_ROW_PRIORITY: i32 = 900;

const EXAMPLE_MESSAGE_PRIORITY: i32 = -100;

const CHAT_MESSAGE_PRIORITY: i32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum Collector {
    #[strum(serialize = "System prompt")]
    SystemPrompt,
    #[strum(serialize = "Persona")]
    Persona,
    #[strum(serialize = "Character description")]
    CharacterDescription,
    #[strum(serialize = "Character personality")]
    CharacterPersonality,
    #[strum(serialize = "Example messages")]
    CharacterExampleMessages,
    #[strum(serialize = "Scenario")]
    Scenario,
    #[strum(serialize = "Chat history")]
    Transcript,
    #[strum(serialize = "Connection test")]
    ConnectionTest,
    #[strum(serialize = "/sysgen prompt")]
    Sysgen,
    #[strum(serialize = "Lore book")]
    LoreBook,
    #[strum(serialize = "Character card")]
    CharacterCard,
}

crate::labels!(Collector, ScanSource);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum ScanSource {
    #[strum(serialize = "the persona description")]
    PersonaDescription,
    #[strum(serialize = "the character description")]
    CharacterDescription,
    #[strum(serialize = "the character personality")]
    CharacterPersonality,
    #[strum(serialize = "the scenario")]
    Scenario,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FoundIn {
    Field(ScanSource),
    Entry { entry: String },
    Widened { depth: usize },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    #[default]
    Always,
    Constant,
    Decorator,
    Matched {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found_in: Option<FoundIn>,
    },
    MatchedWith {
        key: String,
        secondary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found_in: Option<FoundIn>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secondary_found_in: Option<FoundIn>,
    },
    MatchedEvery {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found_in: Option<FoundIn>,
    },
    MatchedNone {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found_in: Option<FoundIn>,
    },
    MatchedWithout {
        key: String,
        secondary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found_in: Option<FoundIn>,
    },
    Sticky {
        remaining: i64,
    },
}

fn found(key: &str, found_in: Option<&FoundIn>) -> String {
    match found_in {
        Some(FoundIn::Field(source)) => format!("“{key}” in {}", source.label()),
        Some(FoundIn::Entry { entry }) => format!("“{key}” in “{entry}”"),
        Some(FoundIn::Widened { depth }) => format!("“{key}” at depth {depth} (minimum activations)"),
        None => format!("“{key}”"),
    }
}

impl Trigger {
    pub fn label(&self) -> String {
        match self {
            Trigger::Always => "Always included".to_owned(),
            Trigger::Constant => "Constant".to_owned(),
            Trigger::Decorator => "Decorator @@activate".to_owned(),
            Trigger::Matched { key, found_in } => format!("Matched {}", found(key, found_in.as_ref())),
            Trigger::MatchedWith { key, secondary, found_in, secondary_found_in } => {
                format!(
                    "Matched {} and {}",
                    found(key, found_in.as_ref()),
                    found(secondary, secondary_found_in.as_ref())
                )
            }
            Trigger::MatchedEvery { key, found_in } => {
                format!("Matched {} and every secondary key", found(key, found_in.as_ref()))
            }
            Trigger::MatchedNone { key, found_in } => {
                format!("Matched {} and no secondary key", found(key, found_in.as_ref()))
            }
            Trigger::MatchedWithout { key, secondary, found_in } => {
                format!("Matched {} without “{secondary}”", found(key, found_in.as_ref()))
            }
            Trigger::Sticky { remaining: 1 } => "Sticky, 1 more message".to_owned(),
            Trigger::Sticky { remaining } => format!("Sticky, {remaining} more messages"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Roll {
    pub roll: i64,
    pub probability: i64,
}

impl Roll {
    pub fn label(self) -> String {
        format!("{} of {}%", self.roll, self.probability)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupWin {
    MostKeys(String),
    Prioritized(String),
    WeightedPick(String),
    Kept { group: String, by: String },
    Sticky(String),
}

impl GroupWin {
    pub fn label(&self) -> String {
        match self {
            GroupWin::MostKeys(group) => format!("won group “{group}” by most keys"),
            GroupWin::Prioritized(group) => format!("won group “{group}” as prioritized"),
            GroupWin::WeightedPick(group) => format!("won group “{group}” by weighted pick"),
            GroupWin::Kept { group, by } => format!("won group “{group}” as kept by group “{by}”"),
            GroupWin::Sticky(group) => format!("won group “{group}” as sticky"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Provenance {
    pub collector: Collector,
    pub trigger: Trigger,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<GroupWin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll: Option<Roll>,
}

impl Provenance {
    pub fn new(collector: Collector) -> Provenance {
        Provenance { collector, trigger: Trigger::default(), groups: Vec::new(), roll: None }
    }

    pub fn trigger_label(&self) -> String {
        let clauses =
            self.groups.iter().map(GroupWin::label).chain(self.roll.map(|roll| format!("rolled {}", roll.label())));
        clauses.fold(self.trigger.label(), |label, clause| format!("{label}, {clause}"))
    }
}

fn text_setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Result<String> {
    let value = chat.state.setting(config, kind, key)?.value;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

fn without_outlets(raw: &str) -> String {
    fill_outlets(raw, |_| String::new())
}

struct Filling<'a> {
    template: &'a ContextTemplate,
    macros: &'a Macros,
    outlets: Outlets,
}

impl Filling<'_> {
    fn fill(&mut self, raw: &str) -> (String, Vec<OutletFeed>) {
        let (filled, feeds) = self.outlets.fill(raw);
        (apply_context_formatting(self.template, &filled, false), feeds)
    }

    fn expand(&mut self, text: &str) -> (String, Vec<OutletFeed>) {
        self.fill(&self.macros.expand_deferring_outlets(text))
    }
}

fn push_system_candidate(
    candidates: &mut Vec<Candidate>,
    (kind, collector): (CandidateKind, Collector),
    priority: i32,
    source_id: &str,
    (content, outlets): (String, Vec<OutletFeed>),
) {
    if !content.is_empty() {
        candidates.push(Candidate {
            source_id: Some(source_id.to_owned()),
            outlets,
            ..Candidate::new(kind, Role::System, content, priority, collector)
        });
    }
}

fn parse_example_message_block(block: &str, persona: &str, character: &str) -> Vec<(Role, String)> {
    let user_marker = format!("{persona}:");
    let assistant_marker = format!("{character}:");
    let lines: Vec<&str> = block.split('\n').collect();
    let mut messages = Vec::new();
    let mut role = None;
    let mut buffer: Vec<&str> = Vec::new();
    let mut flush = |role: Option<Role>, buffer: &mut Vec<&str>| {
        if let Some(role) = role {
            let content = trim_whitespace(&buffer.join("\n")).to_owned();
            if !content.is_empty() {
                messages.push((role, content));
            }
        }
        buffer.clear();
    };
    for line in lines {
        if let Some(rest) = line.strip_prefix(&user_marker) {
            flush(role, &mut buffer);
            role = Some(Role::User);
            buffer.push(rest);
        } else if let Some(rest) = line.strip_prefix(&assistant_marker) {
            flush(role, &mut buffer);
            role = Some(Role::Assistant);
            buffer.push(rest);
        } else if role.is_some() {
            buffer.push(line);
        }
    }
    flush(role, &mut buffer);
    messages
}

fn example_messages(block: &str, persona: &str, character: &str) -> Vec<(Role, String, Option<String>)> {
    let messages = parse_example_message_block(block, persona, character);
    if messages.is_empty() {
        return match trim_whitespace(block) {
            "" => Vec::new(),
            _ => vec![(Role::System, block.to_owned(), None)],
        };
    }
    let speaker = |role| match role {
        Role::User => persona.to_owned(),
        _ => character.to_owned(),
    };
    messages.into_iter().map(|(role, content)| (role, content, Some(speaker(role)))).collect()
}

fn collect_example_message_candidates(
    candidates: &mut Vec<Candidate>,
    filling: &mut Filling,
    blocks: &Value,
    persona: &str,
    character: &str,
) {
    let blocks = blocks.as_array().into_iter().flatten().filter_map(Value::as_str);
    for (index, block) in blocks.enumerate() {
        let raw = filling.macros.expand_deferring_outlets(block);
        let expanded = apply_context_formatting(filling.template, &raw, false);
        for (role, content, participant) in example_messages(&expanded, persona, character) {
            let (filled, outlets) = filling.fill(&content);
            let content = match participant {
                Some(_) => trim_whitespace(&filled).to_owned(),
                None => filled,
            };
            if trim_whitespace(&content).is_empty() {
                continue;
            }
            candidates.push(Candidate {
                source_id: Some(character.to_owned()),
                participant,
                parent_id: Some(format!("example-block-{index}")),
                outlets,
                ..Candidate::new(
                    CandidateKind::CharacterExampleMessages,
                    role,
                    content,
                    EXAMPLE_MESSAGE_PRIORITY,
                    Collector::CharacterExampleMessages,
                )
            });
        }
    }
}

fn collect_example_lore_candidates(
    candidates: &mut Vec<Candidate>,
    activated: &Activated,
    position: LorePosition,
    (persona, character): (&str, &str),
) {
    for fired in activated.examples(position) {
        for block in example_blocks(&fired.content) {
            let parent_id = format!("lore-example-block-{}", candidates.len());
            for (role, content, participant) in example_messages(block, persona, character) {
                candidates.push(Candidate {
                    participant,
                    parent_id: Some(parent_id.clone()),
                    ..fired.candidate(kind(position), role, content, EXAMPLE_MESSAGE_PRIORITY)
                });
            }
        }
    }
}

fn lore_sources<'a>(chat: &'a Chat, config: &'a Config) -> Result<Vec<Vec<&'a LoreBook>>> {
    let persona = &chat.state.persona(config)?.lore_books;
    let character = &chat.state.character(config)?.lore_books;
    let own = &chat.state.lore.books;
    let lists = match chat.state.lore.lore_insertion_strategy {
        LoreInsertionStrategy::CharacterFirst => vec![vec![persona], vec![character], vec![own]],
        LoreInsertionStrategy::ChatFirst => vec![vec![persona], vec![own], vec![character]],
        LoreInsertionStrategy::Evenly => vec![vec![persona], vec![own, character]],
    };
    let mut seen: Vec<&str> = Vec::new();
    let mut sources = Vec::new();
    for names in lists {
        let mut books = Vec::new();
        for name in names.into_iter().flatten().map(String::as_str) {
            if !seen.contains(&name) {
                seen.push(name);
                books.extend(config.lore_book(name));
            }
        }
        sources.push(books);
    }
    Ok(sources)
}

const SCANNED_FIELDS: [(ScanSource, Kind, &str); 4] = [
    (ScanSource::PersonaDescription, Kind::Persona, "description"),
    (ScanSource::CharacterDescription, Kind::Character, "description"),
    (ScanSource::CharacterPersonality, Kind::Character, "personality"),
    (ScanSource::Scenario, Kind::Character, "scenario"),
];

fn scanned_fields((chat, config): (&Chat, &Config), macros: &Macros) -> Result<Vec<(ScanSource, String)>> {
    (SCANNED_FIELDS.iter())
        .map(|&(source, kind, key)| {
            let text = text_setting(chat, config, kind, key)?;
            Ok((source, macros.expand_deferring_outlets(&text)))
        })
        .collect()
}

fn collect_context_row_candidates(
    candidates: &mut Vec<Candidate>,
    (chat, config): (&Chat, &Config),
    inputs: &Inputs,
    (filling, activated): (&mut Filling, &Activated),
    fields: &[(ScanSource, String)],
) -> Result<bool> {
    let field =
        |source: ScanSource| fields.iter().find(|(scanned, _)| *scanned == source).map_or("", |(_, raw)| raw.as_str());
    let names = (inputs.persona.as_str(), inputs.character.as_str());
    let mut seen = Vec::new();
    for row in inputs.rows.iter().filter(|row| row.is_on()) {
        if seen.contains(&row.section) {
            continue;
        }
        seen.push(row.section);
        let mut collect = |candidates: &mut Vec<Candidate>, sorts, source| {
            let source_id = match source {
                ScanSource::PersonaDescription => &inputs.persona,
                _ => &inputs.character,
            };
            let content = filling.fill(field(source));
            push_system_candidate(candidates, sorts, CONTEXT_ROW_PRIORITY, source_id, content);
        };
        match row.section {
            ContextSection::Persona => {
                collect(candidates, (CandidateKind::Persona, Collector::Persona), ScanSource::PersonaDescription);
            }
            ContextSection::Character => {
                let description = (CandidateKind::CharacterDescription, Collector::CharacterDescription);
                collect(candidates, description, ScanSource::CharacterDescription);
                let personality = (CandidateKind::CharacterPersonality, Collector::CharacterPersonality);
                collect(candidates, personality, ScanSource::CharacterPersonality);
                let blocks = chat.state.setting(config, Kind::Character, "example_messages")?.value;
                collect_example_lore_candidates(candidates, activated, LorePosition::BeforeExamples, names);
                collect_example_message_candidates(candidates, filling, &blocks, names.0, names.1);
                collect_example_lore_candidates(candidates, activated, LorePosition::AfterExamples, names);
            }
            ContextSection::Scenario => {
                collect(candidates, (CandidateKind::Scenario, Collector::Scenario), ScanSource::Scenario);
            }
            ContextSection::LoreEarly | ContextSection::LoreLate => {
                collect_lore_candidates(candidates, activated, row.section);
            }
            ContextSection::SystemPrompt => {}
        }
    }
    collect_depth_lore_candidates(candidates, activated);
    Ok(seen.contains(&ContextSection::Character))
}

fn fill_row_prefixes(inputs: &mut Inputs, candidates: &[Candidate], filling: &mut Filling) {
    let heads = inputs.row_heads(candidates);
    for (at, row) in inputs.rows.iter_mut().enumerate() {
        let raw = filling.macros.expand_deferring_outlets(&row.prefix);
        if !heads.iter().any(|&(head, _)| head == at) {
            row.prefix = without_outlets(&raw);
            continue;
        }
        let (filled, feeds) = filling.outlets.fill(&raw);
        row.prefix = filled;
        if !feeds.is_empty() {
            inputs.prefix_outlets.push((at, feeds));
        }
    }
}

pub struct Transcript<'a> {
    entries: Vec<(&'a Turn, &'a Message)>,
    rules: Option<(&'a Rules, &'a Macros)>,
    continued: bool,
    rewritten: RefCell<HashMap<usize, Option<String>>>,
}

impl<'a> Transcript<'a> {
    pub fn new(chat: &'a Chat, skipped_turn: Option<Uuid>, draft: Option<&'a Turn>) -> Transcript<'a> {
        let entries = (chat.path().into_iter().map(|turn| &**turn).chain(draft))
            .filter(|turn| turn.enabled && skipped_turn != Some(turn.id))
            .filter_map(|turn| Some((turn, turn.active()?)))
            .collect();
        Transcript { entries, rules: None, continued: false, rewritten: RefCell::default() }
    }

    #[must_use]
    pub fn with_rules(self, rules: &'a Rules, macros: &'a Macros, continued: bool) -> Transcript<'a> {
        Transcript { rules: (!rules.is_empty()).then_some((rules, macros)), continued, ..self }
    }

    pub(crate) fn rules(&self) -> Option<(&'a Rules, &'a Macros)> {
        self.rules
    }

    pub fn content(&self, index: usize) -> Cow<'a, str> {
        let message = self.entries[index].1;
        let (Some((rules, macros)), Some(target)) = (self.rules, rules::target(message.role)) else {
            return Cow::Borrowed(message.content.as_str());
        };
        if let Some(kept) = self.rewritten.borrow().get(&index) {
            return kept.clone().map_or(Cow::Borrowed(message.content.as_str()), Cow::Owned);
        }
        let after = i64::try_from(self.entries.len() - 1 - index).unwrap_or(i64::MAX);
        let depth = after - i64::from(self.continued);
        let content = rules.apply(message.content.as_str(), (target, Stage::Sent), Some(depth), macros);
        let kept = match &content {
            Cow::Owned(text) => Some(text.clone()),
            Cow::Borrowed(_) => None,
        };
        self.rewritten.borrow_mut().insert(index, kept);
        content
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn message(&self, index: usize) -> &'a Message {
        self.entries[index].1
    }

    pub fn messages(&self) -> impl DoubleEndedIterator<Item = &'a Message> + '_ {
        self.entries.iter().map(|&(_, message)| message)
    }

    pub fn last_with_role(&self, role: chat::Role) -> Option<usize> {
        self.entries.iter().rposition(|(_, message)| message.role == role)
    }

    pub fn candidate(&self, index: usize) -> Candidate {
        let (turn, message) = self.entries[index];
        Candidate {
            source_id: Some(message.id.to_string()),
            source_message: Some(message.clone()),
            participant: Some(message.participant.to_string()),
            parent_id: Some(turn.id.to_string()),
            ..Candidate::new(
                CandidateKind::ChatMessage,
                message.role,
                self.content(index).into_owned(),
                CHAT_MESSAGE_PRIORITY,
                Collector::Transcript,
            )
        }
    }
}

fn push_system_prompt(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    config: &Config,
    filling: &mut Filling,
) -> Result<()> {
    let own = text_setting(chat, config, Kind::SystemPrompt, "content")?;
    let (raw, collector) = match chat.state.preferred_card_text(config, "system_prompt")? {
        Some(card) => (filling.macros.expand_with_original(&card, &own), Collector::CharacterCard),
        None => (filling.macros.expand_deferring_outlets(&own), Collector::SystemPrompt),
    };
    let sorts = (CandidateKind::SystemPrompt, collector);
    push_system_candidate(candidates, sorts, SYSTEM_PROMPT_PRIORITY, &chat.id, filling.fill(&raw));
    Ok(())
}

fn push_post_history_instructions(
    candidates: &mut Vec<Candidate>,
    (chat, config): (&Chat, &Config),
    filling: &mut Filling,
    character: &str,
) -> Result<()> {
    let Some(text) = chat.state.preferred_card_text(config, "post_history_instructions")? else {
        return Ok(());
    };
    let mut placed = Vec::new();
    let sorts = (CandidateKind::PostHistoryInstructions, Collector::CharacterCard);
    push_system_candidate(&mut placed, sorts, SYSTEM_PROMPT_PRIORITY, character, filling.expand(&text));
    candidates.extend(placed.into_iter().map(|item| Candidate { placement: Placement::AfterHistory, ..item }));
    Ok(())
}

pub(crate) fn collect_system_prompt_candidate(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    config: &Config,
    macros: &Macros,
) -> Result<()> {
    let template = chat.state.context_template(config)?;
    push_system_prompt(candidates, chat, config, &mut Filling { template, macros, outlets: Outlets::default() })
}

pub(crate) struct Collected {
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) lore: LoreReport,
    pub(crate) prompt: Option<Candidate>,
}

pub(crate) fn collect_fixed_candidates(
    (chat, config): (&Chat, &Config),
    inputs: &mut Inputs,
    (transcript, request_type, prompt): (&Transcript, RequestType, Option<&str>),
    (macros, budget): (&Macros, Option<Budget>),
    rolls: LoreRolls,
) -> Result<Collected> {
    let template = chat.state.context_template(config)?;
    let fields = scanned_fields((chat, config), macros)?;
    let scanned: Vec<(ScanSource, String)> = (fields.iter())
        .map(|(source, raw)| (*source, apply_context_formatting(template, &without_outlets(raw), false)))
        .collect();
    let scene = Scene {
        transcript,
        template,
        macros,
        settings: &chat.state.lore,
        budget,
        character: &chat.state.character(config)?.name,
        generation: request_type.generation_type(),
        sources: &scanned,
    };
    let activated = activate_lore(&lore_sources(chat, config)?, &scene, rolls);
    let mut filling = Filling { template, macros, outlets: Outlets::new(&activated) };
    let mut candidates = Vec::new();
    push_system_prompt(&mut candidates, chat, config, &mut filling)?;
    let collecting = (&mut filling, &activated);
    let examples = collect_context_row_candidates(&mut candidates, (chat, config), inputs, collecting, &fields)?;
    push_post_history_instructions(&mut candidates, (chat, config), &mut filling, &inputs.character)?;
    let unplaced = if examples { Vec::new() } else { activated.unplaced_examples() };
    fill_row_prefixes(inputs, &candidates, &mut filling);
    let prompt = prompt.map(|prompt| {
        let (content, outlets) = filling.expand(prompt);
        let candidate = Candidate::new(
            CandidateKind::SysgenPrompt,
            Role::System,
            content,
            CHAT_MESSAGE_PRIORITY,
            Collector::Sysgen,
        );
        Candidate { outlets, ..candidate }
    });
    let mut lore = activated.report;
    lore.skipped.extend(unplaced);
    lore.skipped.extend(filling.outlets.unused());
    Ok(Collected { candidates, lore, prompt })
}
