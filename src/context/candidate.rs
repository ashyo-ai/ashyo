//! Collecting a chat's prompt candidates.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{Chat, Result};
use crate::config::{Config, ContextSection, ContextTemplate, Kind};
use crate::prompt::{
    Candidate, CandidateKind, Inputs, Role, apply_context_formatting, expand_participant_names, trim_whitespace,
};

const SYSTEM_PROMPT_PRIORITY: i32 = 1000;

const CONTEXT_ROW_PRIORITY: i32 = 900;

const EXAMPLE_MESSAGE_PRIORITY: i32 = -100;

const CHAT_MESSAGE_PRIORITY: i32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Collector {
    SystemPrompt,
    Persona,
    CharacterDescription,
    CharacterPersonality,
    CharacterExampleMessages,
    Scenario,
    Transcript,
    ConnectionTest,
}

impl Collector {
    pub fn label(self) -> &'static str {
        match self {
            Collector::SystemPrompt => "System prompt",
            Collector::Persona => "Persona",
            Collector::CharacterDescription => "Character description",
            Collector::CharacterPersonality => "Character personality",
            Collector::CharacterExampleMessages => "Example messages",
            Collector::Scenario => "Scenario",
            Collector::Transcript => "Chat history",
            Collector::ConnectionTest => "Connection test",
        }
    }
}

/// Serialized as an object of its `kind` with the kind's own fields beside it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// Included whenever its collector runs.
    #[default]
    Always,
}

impl Trigger {
    pub fn label(&self) -> &'static str {
        match self {
            Trigger::Always => "Always included",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Provenance {
    pub collector: Collector,
    /// Present, if only as null; an entry without it does not read back.
    #[serde(deserialize_with = "Option::deserialize")]
    pub tier: Option<String>,
    pub trigger: Trigger,
    pub dependencies: Vec<String>,
}

impl Provenance {
    /// Always included, with no tier and no dependencies.
    pub fn new(collector: Collector) -> Provenance {
        Provenance { collector, trigger: Trigger::default(), tier: None, dependencies: Vec::new() }
    }
}

/// Empty when it is not text.
fn text_setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Result<String> {
    let value = chat.setting(config, kind, key)?.value;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

/// Formatted as `template` sets, collected from `source_id`, skipped when that leaves it empty.
fn collect_system_candidate(
    candidates: &mut Vec<Candidate>,
    template: &ContextTemplate,
    kind: CandidateKind,
    priority: i32,
    collector: Collector,
    source_id: &str,
    content: &str,
) {
    let content = apply_context_formatting(template, content, false);
    if !content.is_empty() {
        candidates.push(Candidate {
            source_id: Some(source_id.to_owned()),
            ..Candidate::new(kind, Role::System, content, priority, collector)
        });
    }
}

/// A persona or character `Name:` line opens a message; leading unmarked lines and empties drop.
fn parse_example_message_block(block: &str, persona: &str, character: &str) -> Vec<(Role, String)> {
    let user_marker = format!("{persona}:");
    let assistant_marker = format!("{character}:");
    let mut lines: Vec<&str> = block.split('\n').collect();
    if block.is_empty() || block.ends_with('\n') {
        lines.pop();
    }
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

/// `{{user}}`/`{{char}}` expanded; a non-blank block parsing into no messages is one `system`.
fn collect_example_message_candidates(
    candidates: &mut Vec<Candidate>,
    template: &ContextTemplate,
    blocks: &Value,
    persona: &str,
    character: &str,
) {
    let blocks = blocks.as_array().into_iter().flatten().filter_map(Value::as_str);
    for (index, block) in blocks.enumerate() {
        let expanded = apply_context_formatting(template, &expand_participant_names(block, persona, character), false);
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

/// Per enabled row of a section no earlier row has.
fn collect_context_row_candidates(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    config: &Config,
    inputs: &Inputs,
) -> Result<()> {
    let template = chat.context_template(config)?;
    let mut seen = Vec::new();
    for row in inputs.rows.iter().filter(|row| row.enabled) {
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
            collect_system_candidate(candidates, template, kind, CONTEXT_ROW_PRIORITY, collector, source_id, &content);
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
                collect_example_message_candidates(candidates, template, &blocks, &inputs.persona, &inputs.character);
            }
            ContextSection::Scenario => {
                collect(CandidateKind::Scenario, Collector::Scenario, Kind::Character, "scenario")?
            }
            ContextSection::SystemPrompt | ContextSection::LoreEarly | ContextSection::LoreLate => {}
        }
    }
    Ok(())
}

/// Each enabled turn's active message but `skipped_turn`'s, parented to its turn.
fn collect_chat_message_candidates(candidates: &mut Vec<Candidate>, chat: &Chat, skipped_turn: Option<&str>) {
    for turn in chat.path() {
        if !turn.enabled || skipped_turn == Some(turn.id.as_str()) {
            continue;
        }
        if let Some(message) = turn.active() {
            candidates.push(Candidate {
                source_id: Some(message.id().to_owned()),
                source_message: Some(message.clone()),
                participant: Some(message.participant().to_owned()),
                parent_id: Some(turn.id.clone()),
                ..Candidate::new(
                    CandidateKind::ChatMessage,
                    message.role().into(),
                    message.content().to_owned(),
                    CHAT_MESSAGE_PRIORITY,
                    Collector::Transcript,
                )
            });
        }
    }
}

/// Read through the chat's overrides, formatted by its context template, skipped when empty.
pub(crate) fn collect_system_prompt_candidate(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    config: &Config,
) -> Result<()> {
    let system_prompt = text_setting(chat, config, Kind::SystemPrompt, "content")?;
    collect_system_candidate(
        candidates,
        chat.context_template(config)?,
        CandidateKind::SystemPrompt,
        SYSTEM_PROMPT_PRIORITY,
        Collector::SystemPrompt,
        &chat.id,
        &system_prompt,
    );
    Ok(())
}

/// In prompt order; system prompt and rows skip when their formatted text is empty.
pub fn collect_context_candidates(
    chat: &Chat,
    config: &Config,
    inputs: &Inputs,
    skipped_turn: Option<&str>,
) -> Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    collect_system_prompt_candidate(&mut candidates, chat, config)?;
    collect_context_row_candidates(&mut candidates, chat, config, inputs)?;
    collect_chat_message_candidates(&mut candidates, chat, skipped_turn);
    Ok(candidates)
}
