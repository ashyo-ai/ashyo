use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoStaticStr;
use uuid::Uuid;

use super::lore::{activate_lore, collect_lore_candidates};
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    #[default]
    Always,
    Constant,
    Matched {
        key: String,
    },
    MatchedWith {
        key: String,
        secondary: String,
    },
}

impl Trigger {
    pub fn label(&self) -> String {
        match self {
            Trigger::Always => "Always included".to_owned(),
            Trigger::Constant => "Constant".to_owned(),
            Trigger::Matched { key } => format!("Matched “{key}”"),
            Trigger::MatchedWith { key, secondary } => format!("Matched “{key}” and “{secondary}”"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Provenance {
    pub collector: Collector,
    pub trigger: Trigger,
}

impl Provenance {
    pub fn new(collector: Collector) -> Provenance {
        Provenance { collector, trigger: Trigger::default() }
    }
}

fn text_setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Result<String> {
    let value = chat.setting(config, kind, key)?.value;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

fn collect_system_candidate(
    candidates: &mut Vec<Candidate>,
    (template, macros): (&ContextTemplate, &Macros),
    kind: CandidateKind,
    priority: i32,
    collector: Collector,
    source_id: &str,
    content: &str,
) {
    let content = apply_context_formatting(template, &macros.expand(content), false);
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

fn collect_context_row_candidates(
    candidates: &mut Vec<Candidate>,
    (chat, config): (&Chat, &Config),
    inputs: &Inputs,
    transcript: &Transcript,
    macros: &Macros,
) -> Result<()> {
    let template = chat.context_template(config)?;
    let lore = activate_lore(&lore_sources(chat, config)?, transcript, macros, &chat.state.lore);
    let mut seen = Vec::new();
    for row in inputs.rows.iter().filter(|row| row.is_on()) {
        if seen.contains(&row.section) {
            continue;
        }
        seen.push(row.section);
        let mut collect = |kind, collector, participant, key| -> Result<()> {
            let content = text_setting(chat, config, participant, key)?;
            let source_id = match participant {
                Kind::Persona => &inputs.persona,
                _ => &inputs.character,
            };
            let formats = (template, macros);
            collect_system_candidate(candidates, formats, kind, CONTEXT_ROW_PRIORITY, collector, source_id, &content);
            Ok(())
        };
        match row.section {
            ContextSection::Persona => {
                collect(CandidateKind::Persona, Collector::Persona, Kind::Persona, "description")?
            }
            ContextSection::Character => {
                collect(
                    CandidateKind::CharacterDescription,
                    Collector::CharacterDescription,
                    Kind::Character,
                    "description",
                )?;
                collect(
                    CandidateKind::CharacterPersonality,
                    Collector::CharacterPersonality,
                    Kind::Character,
                    "personality",
                )?;
                let blocks = chat.setting(config, Kind::Character, "example_messages")?.value;
                let formats = (template, macros);
                collect_example_message_candidates(candidates, formats, &blocks, &inputs.persona, &inputs.character);
            }
            ContextSection::Scenario => {
                collect(CandidateKind::Scenario, Collector::Scenario, Kind::Character, "scenario")?
            }
            ContextSection::LoreEarly | ContextSection::LoreLate => {
                collect_lore_candidates(candidates, (template, macros), &lore, row.section);
            }
            ContextSection::SystemPrompt => {}
        }
    }
    Ok(())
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
    collect_system_candidate(
        candidates,
        (chat.context_template(config)?, macros),
        CandidateKind::SystemPrompt,
        SYSTEM_PROMPT_PRIORITY,
        Collector::SystemPrompt,
        &chat.id,
        &system_prompt,
    );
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
    transcript: &Transcript,
    macros: &Macros,
) -> Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    collect_system_prompt_candidate(&mut candidates, chat, config, macros)?;
    collect_context_row_candidates(&mut candidates, (chat, config), inputs, transcript, macros)?;
    Ok(candidates)
}
