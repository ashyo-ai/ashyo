mod sharegpt;
mod sillytavern;

use std::sync::Arc;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::chat::{self, Chat, HumanMessage, Message, ModelMessage, Role, Text, Timestamp, Timing, Turn, participant};
use crate::config::{Config, Ui};
use crate::prompt::apply_context_formatting;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    PlainText,
    Markdown,
    ShareGpt,
    SillyTavern,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::PlainText, Format::Markdown, Format::ShareGpt, Format::SillyTavern];

    pub fn label(self) -> &'static str {
        match self {
            Format::PlainText => "Plain text",
            Format::Markdown => "Markdown",
            Format::ShareGpt => "ShareGPT",
            Format::SillyTavern => "SillyTavern JSONL",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Format::PlainText => &["txt"],
            Format::Markdown => &["md"],
            Format::ShareGpt => &["json"],
            Format::SillyTavern => &["jsonl"],
        }
    }

    pub fn parts(self) -> &'static [Part] {
        match self {
            Format::PlainText | Format::Markdown => &[],
            Format::ShareGpt => &[Part::DisabledMessages],
            Format::SillyTavern => &Part::ALL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    DisabledMessages,
    Reasoning,
    Metadata,
    Swipes,
    Diagnostics,
}

impl Part {
    pub const ALL: [Part; 5] =
        [Part::DisabledMessages, Part::Reasoning, Part::Metadata, Part::Swipes, Part::Diagnostics];

    pub fn label(self) -> &'static str {
        match self {
            Part::DisabledMessages => "Disabled messages",
            Part::Reasoning => "Reasoning",
            Part::Metadata => "Metadata",
            Part::Swipes => "Swipes",
            Part::Diagnostics => "Diagnostics",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Part::DisabledMessages => "export_disabled_messages",
            Part::Reasoning => "export_reasoning",
            Part::Metadata => "export_metadata",
            Part::Swipes => "export_swipes",
            Part::Diagnostics => "export_diagnostics",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Include([bool; 5]);

impl Include {
    pub fn from_ui(ui: &Ui) -> Include {
        Include([
            ui.export_disabled_messages,
            ui.export_reasoning,
            ui.export_metadata,
            ui.export_swipes,
            ui.export_diagnostics,
        ])
    }

    pub fn has(self, part: Part) -> bool {
        self.0[part as usize]
    }

    pub fn set(&mut self, part: Part, on: bool) {
        self.0[part as usize] = on;
    }

    pub fn ui_values(self, parts: &[Part]) -> Map<String, Value> {
        parts.iter().map(|&part| (part.key().to_owned(), Value::Bool(self.has(part)))).collect()
    }

    fn within(self, format: Format) -> Include {
        let mut include = Include::default();
        for &part in format.parts() {
            include.set(part, self.has(part));
        }
        include
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Said {
    role: Role,
    name: Option<String>,
    content: String,
    reasoning: Option<String>,
    created: Option<Timestamp>,
    started: Option<Timestamp>,
    finished: Option<Timestamp>,
    replied: Option<Timestamp>,
    provider: Option<String>,
    model: Option<String>,
    tokens: Option<u64>,
    reasoning_ms: Option<u64>,
    first_token_ms: Option<u64>,
}

impl Said {
    fn new(role: Role, name: Option<String>, content: String) -> Said {
        Said {
            role,
            name,
            content,
            reasoning: None,
            created: None,
            started: None,
            finished: None,
            replied: None,
            provider: None,
            model: None,
            tokens: None,
            reasoning_ms: None,
            first_token_ms: None,
        }
    }

    fn of(message: &Message, include: Include) -> Said {
        let mut said = Said::new(message.role(), Some(message.participant().to_owned()), message.content().to_owned());
        let metadata = include.has(Part::Metadata);
        match message {
            Message::Human(human) => said.created = metadata.then_some(human.time_created),
            Message::Model(model) => {
                said.reasoning = include.has(Part::Reasoning).then(|| model.reasoning.to_string());
                let replied = model.timing.reply_received_time;
                if metadata {
                    (said.created, said.started) = (Some(model.time_created), Some(model.time_created));
                    said.finished = replied.and_then(|replied| replied.later_by(model.duration()));
                    (said.provider, said.model) =
                        (model.provider.as_deref().map(str::to_owned), model.model.as_deref().map(str::to_owned));
                }
                let diagnostics = include.has(Part::Diagnostics);
                if diagnostics {
                    let tokens = u64::from(model.completion_tokens) + u64::from(model.reasoning_tokens);
                    said.tokens = (tokens > 0).then_some(tokens);
                    let reasoning_ms = (model.timing.reasoning_duration * 1000.0).round() as u64;
                    said.reasoning_ms = (reasoning_ms > 0).then_some(reasoning_ms);
                }
                if metadata || diagnostics {
                    said.first_token_ms = replied.map(|replied| replied.milliseconds_since(model.time_created));
                }
            }
        }
        said
    }

    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    enabled: bool,
    shown: usize,
    said: Vec<Said>,
}

impl Entry {
    fn one(said: Said) -> Entry {
        Entry { enabled: true, shown: 0, said: vec![said] }
    }

    fn shown(&self) -> &Said {
        &self.said[self.shown]
    }
}

fn entries(chat: &Chat, include: Include) -> Vec<Entry> {
    let kept = |turn: &&Arc<Turn>| turn.enabled || include.has(Part::DisabledMessages);
    (chat.path().into_iter().filter(kept))
        .filter_map(|turn| {
            let active = usize::from(turn.active_message?);
            let said = |message| Said::of(message, include);
            let (shown, said) = if include.has(Part::Swipes) {
                (active, turn.alternates.iter().map(said).collect())
            } else {
                (0, vec![said(&turn.alternates[active])])
            };
            Some(Entry { enabled: turn.enabled, shown, said })
        })
        .collect()
}

fn spoken(entries: &[Entry]) -> impl Iterator<Item = &Said> {
    entries.iter().map(Entry::shown).filter(|said| !said.content.is_empty())
}

fn plain(name: &str, content: &str) -> String {
    format!("{name}: {}", content.replace("\r\n", "\n"))
}

fn plain_text(entries: &[Entry]) -> String {
    spoken(entries).map(|said| plain(said.name(), &said.content) + "\n\n").collect()
}

pub fn plain_messages<'a>(messages: impl IntoIterator<Item = &'a Message>) -> String {
    let spoken = messages.into_iter().filter(|message| !message.content().is_empty());
    spoken.map(|message| plain(message.participant(), message.content())).collect::<Vec<_>>().join("\n\n")
}

fn markdown(title: &str, entries: &[Entry]) -> String {
    let messages = spoken(entries).map(|said| format!("\n### {}\n\n{}\n", said.name(), said.content));
    format!("# {title}\n") + &messages.collect::<String>()
}

pub fn export(chat: &Chat, title: &str, format: Format, include: Include) -> String {
    let entries = entries(chat, include.within(format));
    match format {
        Format::PlainText => plain_text(&entries),
        Format::Markdown => markdown(title, &entries),
        Format::ShareGpt => sharegpt::write(&entries),
        Format::SillyTavern => sillytavern::write(&entries),
    }
}

pub struct Conversation(Vec<Entry>);

impl Conversation {
    pub fn messages(&self) -> usize {
        self.0.len()
    }
}

pub fn read(text: &str) -> Option<Vec<Conversation>> {
    let now = Timestamp::now();
    if let Some(conversations) = serde_json::from_str(text).ok().and_then(|value| sharegpt::read(&value)) {
        return Some(conversations);
    }
    let lines = (text.lines().filter(|line| !line.trim().is_empty()))
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()
        .ok()?;
    match lines.split_first()? {
        (header, messages) if sillytavern::is_header(header) => Some(vec![sillytavern::read(messages, now)?]),
        _ => lines.iter().map(sharegpt::conversation).collect(),
    }
}

fn message(said: Said, chat: &Chat, config: &Config, content: String, now: Timestamp) -> Message {
    let name = said.name.unwrap_or_else(|| participant(chat, config, said.role));
    let created = said.created.unwrap_or(now);
    if said.role != Role::Assistant {
        let message = HumanMessage::with_participant(said.role, name, content);
        return Message::Human(HumanMessage { time_created: created, ..message });
    }
    Message::Model(Box::new(ModelMessage {
        participant: name.into(),
        time_created: created,
        content: Arc::new(Text::new(content)),
        provider: said.provider.map(Arc::from),
        model: said.model.map(Arc::from),
        reasoning: said.reasoning.map_or_else(Text::empty, |reasoning| Arc::new(Text::new(reasoning))),
        timing: Timing { reply_received_time: said.replied, ..Timing::default() },
        ..ModelMessage::new(chat, config)
    }))
}

pub fn chat(Conversation(entries): Conversation, config: &Config, name: Option<String>) -> chat::Result<Chat> {
    let mut chat = Chat { state: config.defaults.clone(), ..Chat::new(name) };
    let template = chat.context_template(config)?;
    let now = Timestamp::now();
    for entry in entries {
        let alternates: Vec<Message> = (entry.said.into_iter())
            .map(|said| {
                let content = apply_context_formatting(template, &said.content, false);
                message(said, &chat, config, content, now)
            })
            .collect();
        let time_created = chat::authored!(&alternates[entry.shown], message => message.time_created);
        chat.register_turn(Turn {
            id: Uuid::new_v4(),
            parent: None,
            label: None,
            enabled: entry.enabled,
            time_created,
            time_modified: None,
            active_message: Some(u16::try_from(entry.shown).expect("a read entry holds at most SWIPE_LIMIT swipes")),
            alternates,
            shares: None,
            copy_of: None,
        });
    }
    Ok(chat)
}
