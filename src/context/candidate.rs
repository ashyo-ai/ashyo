
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{Chat, Result};
use crate::config::{Config, ContextSection, ContextTemplate, Kind};
use crate::prompt::{
    Candidate, CandidateKind, Inputs, Role, apply_context_formatting, expand_participant_names,
    trim_whitespace,
};

/// The priority of the system prompt.
const SYSTEM_PROMPT_PRIORITY: i32 = 1000;

/// The priority of what a context row renders.
const CONTEXT_ROW_PRIORITY: i32 = 900;

/// The priority of an example message.
const EXAMPLE_MESSAGE_PRIORITY: i32 = -100;

/// The priority of a chat message.
const CHAT_MESSAGE_PRIORITY: i32 = 0;

/// What collected a candidate.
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
    /// The connection test's message.
    ConnectionTest,
}

/// What brought a candidate into the prompt, written as an object of its `kind` and the kind's
/// own fields beside it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// Included whenever its collector runs.
    #[default]
    Always,
}

/// Where a candidate came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Provenance {
    pub collector: Collector,
    pub trigger: Trigger,
    /// The name of the tier it was injected at, if any.
    pub tier: Option<String>,
    /// The ids of the candidates it depends on.
    pub dependencies: Vec<String>,
}

impl Provenance {
    /// The provenance of a candidate `collector` collected: always included, with no tier and
    /// no dependencies.
    pub fn new(collector: Collector) -> Provenance {
        Provenance {
            collector,
            trigger: Trigger::default(),
            tier: None,
            dependencies: Vec::new(),
        }
    }
}

/// The text setting `key` of `kind` the chat reads; empty when it is not text.
fn text_setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Result<String> {
    let value = chat.setting(config, kind, key)?.value;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

/// Collect `content`, formatted as `template` sets, as a `system` candidate collected from
/// `source_id` unless that leaves it empty.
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

/// The messages of an example block: from each line opening with the persona's `Name:` or the
/// character's, the lines up to the next such line, as a `user` or `assistant` message with
/// the marker cut, joined by line feeds and whitespace-trimmed; lines before the first marker
/// and messages left empty are dropped.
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

/// Collect the character's example messages: each block, its `{{user}}` and `{{char}}` tokens
/// expanded and formatted as `template` sets, parsed into messages spoken by the persona or the
/// character, or, when it parses into none and is not blank, as one `system` message.
fn collect_example_message_candidates(
    candidates: &mut Vec<Candidate>,
    template: &ContextTemplate,
    blocks: &Value,
    persona: &str,
    character: &str,
) {
    let blocks = blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for (index, block) in blocks.enumerate() {
        let expanded = apply_context_formatting(
            template,
            &expand_participant_names(block, persona, character),
            false,
        );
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

/// Collect what the rows render: for each enabled row of a section no earlier enabled row has,
/// the persona's description; the character's description, personality, and example messages;
/// or its scenario.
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
            collect_system_candidate(
                candidates,
                template,
                kind,
                CONTEXT_ROW_PRIORITY,
                collector,
                source_id,
                &content,
            );
            Ok(())
        };
        match row.section {
            ContextSection::Persona => collect(
                CandidateKind::Persona,
                Collector::Persona,
                Kind::Persona,
                "description",
            )?,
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
                let blocks = chat
                    .setting(config, Kind::Character, "example_messages")?
                    .value;
                collect_example_message_candidates(
                    candidates,
                    template,
                    &blocks,
                    &inputs.persona,
                    &inputs.character,
                );
            }
            ContextSection::Scenario => collect(
                CandidateKind::Scenario,
                Collector::Scenario,
                Kind::Character,
                "scenario",
            )?,
            ContextSection::SystemPrompt | ContextSection::LoreEarly | ContextSection::LoreLate => {
            }
        }
    }
    Ok(())
}

/// Collect the active message of each enabled turn of the path but `skipped_turn`, with its
/// turn as its parent.
fn collect_chat_message_candidates(
    candidates: &mut Vec<Candidate>,
    chat: &Chat,
    skipped_turn: Option<&str>,
) {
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

/// Collect the system prompt, read through the chat's overrides and formatted as its context
/// template sets, as a candidate sourced from the chat, unless that leaves it empty.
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

/// The prompt candidates of `chat` under the frozen `inputs`, in prompt order: the system
/// prompt, sourced from the chat; what the rows render, sourced from the persona or character;
/// then the transcript, each sourced from its message, leaving out `skipped_turn`. The system
/// prompt and what the rows render are read through the chat's overrides, formatted as its
/// context template sets, and left out when that leaves them empty.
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
