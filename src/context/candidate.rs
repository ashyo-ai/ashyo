use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoStaticStr;
use uuid::Uuid;

use super::lore::{LoreReport, LoreRolls, Scene, activate_lore, collect_lore_candidates};
use super::{Budget, RequestType};
use crate::chat::{self, Chat, Message, Result, Turn};
use crate::config::{Config, ContextSection, ContextTemplate, Kind, LoreBook, LoreInsertionStrategy};
use crate::prompt::{Candidate, CandidateKind, Inputs, Macros, Role, apply_context_formatting, trim_whitespace};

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
}

impl Collector {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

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

impl ScanSource {
    pub fn label(self) -> &'static str {
        self.into()
    }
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

fn found(key: &str, found_in: &Option<FoundIn>) -> String {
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
            Trigger::Matched { key, found_in } => format!("Matched {}", found(key, found_in)),
            Trigger::MatchedWith { key, secondary, found_in, secondary_found_in } => {
                format!("Matched {} and {}", found(key, found_in), found(secondary, secondary_found_in))
            }
            Trigger::MatchedEvery { key, found_in } => {
                format!("Matched {} and every secondary key", found(key, found_in))
            }
            Trigger::MatchedNone { key, found_in } => format!("Matched {} and no secondary key", found(key, found_in)),
            Trigger::MatchedWithout { key, secondary, found_in } => {
                format!("Matched {} without “{secondary}”", found(key, found_in))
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
    let value = chat.setting(config, kind, key)?.value;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

fn push_system_candidate(
    candidates: &mut Vec<Candidate>,
    (kind, collector): (CandidateKind, Collector),
    priority: i32,
    source_id: &str,
    content: String,
) {
    if !content.is_empty() {
        candidates.push(Candidate {
            source_id: Some(source_id.to_owned()),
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

fn collect_example_message_candidates(
    candidates: &mut Vec<Candidate>,
    (template, macros): (&ContextTemplate, &Macros),
    blocks: &Value,
    persona: &str,
    character: &str,
) {
    let blocks = blocks.as_array().into_iter().flatten().filter_map(Value::as_str);
    for (index, block) in blocks.enumerate() {
        let expanded = apply_context_formatting(template, &macros.expand(block), false);
        let example = |role, content, participant: Option<&str>| Candidate {
            source_id: Some(character.to_owned()),
            participant: participant.map(str::to_owned),
            parent_id: Some(format!("example-block-{index}")),
            ..Candidate::new(
                CandidateKind::CharacterExampleMessages,
                role,
                content,
                EXAMPLE_MESSAGE_PRIORITY,
                Collector::CharacterExampleMessages,
            )
        };
        let messages = parse_example_message_block(&expanded, persona, character);
        if messages.is_empty() {
            if !trim_whitespace(&expanded).is_empty() {
                candidates.push(example(Role::System, expanded, None));
            }
        } else {
            for (role, content) in messages {
                let participant = match role {
                    Role::User => persona,
                    _ => character,
                };
                candidates.push(example(role, content, Some(participant)));
            }
        }
    }
}

fn lore_sources<'a>(chat: &'a Chat, config: &'a Config) -> Result<Vec<Vec<&'a LoreBook>>> {
    let persona = &chat.persona(config)?.lore_books;
    let character = &chat.character(config)?.lore_books;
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

fn scanned_fields(
    (chat, config): (&Chat, &Config),
    (template, macros): (&ContextTemplate, &Macros),
) -> Result<Vec<(ScanSource, String)>> {
    (SCANNED_FIELDS.iter())
        .map(|&(source, kind, key)| {
            let text = text_setting(chat, config, kind, key)?;
            Ok((source, apply_context_formatting(template, &macros.expand(&text), false)))
        })
        .collect()
}

fn collect_context_row_candidates(
    candidates: &mut Vec<Candidate>,
    (chat, config): (&Chat, &Config),
    inputs: &Inputs,
    (transcript, request_type): (&Transcript, RequestType),
    (macros, budget): (&Macros, Option<Budget>),
    rolls: LoreRolls,
) -> Result<LoreReport> {
    let template = chat.context_template(config)?;
    let fields = scanned_fields((chat, config), (template, macros))?;
    let field = |source: ScanSource| {
        fields.iter().find(|(scanned, _)| *scanned == source).map(|(_, text)| text.clone()).unwrap_or_default()
    };
    let scene = Scene {
        transcript,
        template,
        macros,
        settings: &chat.state.lore,
        budget,
        character: &chat.character(config)?.name,
        generation: request_type.generation_type(),
        sources: &fields,
    };
    let lore = activate_lore(&lore_sources(chat, config)?, &scene, rolls);
    let mut seen = Vec::new();
    for row in inputs.rows.iter().filter(|row| row.is_on()) {
        if seen.contains(&row.section) {
            continue;
        }
        seen.push(row.section);
        let mut collect = |sorts, source| {
            let source_id = match source {
                ScanSource::PersonaDescription => &inputs.persona,
                _ => &inputs.character,
            };
            push_system_candidate(candidates, sorts, CONTEXT_ROW_PRIORITY, source_id, field(source));
        };
        match row.section {
            ContextSection::Persona => {
                collect((CandidateKind::Persona, Collector::Persona), ScanSource::PersonaDescription);
            }
            ContextSection::Character => {
                let description = (CandidateKind::CharacterDescription, Collector::CharacterDescription);
                collect(description, ScanSource::CharacterDescription);
                let personality = (CandidateKind::CharacterPersonality, Collector::CharacterPersonality);
                collect(personality, ScanSource::CharacterPersonality);
                let blocks = chat.setting(config, Kind::Character, "example_messages")?.value;
                let formats = (template, macros);
                collect_example_message_candidates(candidates, formats, &blocks, &inputs.persona, &inputs.character);
            }
            ContextSection::Scenario => collect((CandidateKind::Scenario, Collector::Scenario), ScanSource::Scenario),
            ContextSection::LoreEarly | ContextSection::LoreLate => {
                collect_lore_candidates(candidates, &lore, row.section);
            }
            ContextSection::SystemPrompt => {}
        }
    }
    Ok(lore.report)
}

pub struct Transcript<'a> {
    entries: Vec<(&'a Turn, &'a Message)>,
}

impl<'a> Transcript<'a> {
    pub fn new(chat: &'a Chat, skipped_turn: Option<Uuid>, draft: Option<&'a Turn>) -> Transcript<'a> {
        let entries = (chat.path().into_iter().map(|turn| &**turn).chain(draft))
            .filter(|turn| turn.enabled && skipped_turn != Some(turn.id))
            .filter_map(|turn| Some((turn, turn.active()?)))
            .collect();
        Transcript { entries }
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
        self.entries.iter().rposition(|(_, message)| message.role() == role)
    }

    pub fn candidate(&self, index: usize) -> Candidate {
        let (turn, message) = self.entries[index];
        Candidate {
            source_id: Some(message.id().to_string()),
            source_message: Some(message.clone()),
            participant: Some(message.participant().to_owned()),
            parent_id: Some(turn.id.to_string()),
            ..Candidate::new(
                CandidateKind::ChatMessage,
                message.role().into(),
                message.content().to_owned(),
                CHAT_MESSAGE_PRIORITY,
                Collector::Transcript,
            )
        }
    }
}

pub(crate) fn collect_system_prompt_candidate(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    config: &Config,
    macros: &Macros,
) -> Result<()> {
    let system_prompt = text_setting(chat, config, Kind::SystemPrompt, "content")?;
    let content = apply_context_formatting(chat.context_template(config)?, &macros.expand(&system_prompt), false);
    let sorts = (CandidateKind::SystemPrompt, Collector::SystemPrompt);
    push_system_candidate(candidates, sorts, SYSTEM_PROMPT_PRIORITY, &chat.id, content);
    Ok(())
}

pub(crate) fn collect_sysgen_candidate(
    chat: &Chat,
    config: &Config,
    macros: &Macros,
    prompt: &str,
) -> Result<Candidate> {
    let content = apply_context_formatting(chat.context_template(config)?, &macros.expand(prompt), false);
    Ok(Candidate::new(CandidateKind::SysgenPrompt, Role::System, content, CHAT_MESSAGE_PRIORITY, Collector::Sysgen))
}

pub(crate) fn collect_fixed_candidates(
    (chat, config): (&Chat, &Config),
    inputs: &Inputs,
    scanned: (&Transcript, RequestType),
    (macros, budget): (&Macros, Option<Budget>),
    rolls: LoreRolls,
) -> Result<(Vec<Candidate>, LoreReport)> {
    let mut candidates = Vec::new();
    collect_system_prompt_candidate(&mut candidates, chat, config, macros)?;
    let lore =
        collect_context_row_candidates(&mut candidates, (chat, config), inputs, scanned, (macros, budget), rolls)?;
    Ok((candidates, lore))
}
