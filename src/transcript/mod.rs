mod sharegpt;
mod sillytavern;

use std::sync::Arc;

use serde_json::Value;
use strum::{IntoStaticStr, VariantArray};

use crate::chat::{self, Chat, Message, ModelReply, Role, Source, Text, Timestamp, Timing, Turn, participant};
use crate::config::Config;
use crate::prompt::apply_context_formatting;

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr, VariantArray)]
pub enum Format {
    #[strum(serialize = "Plain text")]
    PlainText,
    Markdown,
    #[strum(serialize = "ShareGPT")]
    ShareGpt,
    #[strum(serialize = "SillyTavern JSONL")]
    SillyTavern,
}

impl Format {
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Format::PlainText => &["txt"],
            Format::Markdown => &["md"],
            Format::ShareGpt => &["json"],
            Format::SillyTavern => &["jsonl"],
        }
    }
}

crate::labels!(Format);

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

    fn text(message: &Message) -> Said {
        Said::new(message.role, Some(message.participant.to_string()), message.content.to_string())
    }

    fn of(message: &Message) -> Said {
        let said = Said { created: Some(message.time_created), ..Said::text(message) };
        let Some(model) = &message.reply else {
            return said;
        };
        let replied = model.timing.reply_received_time;
        let tokens = u64::from(model.completion_tokens) + u64::from(model.reasoning_tokens);
        let reasoning_ms = (model.timing.reasoning_duration * 1000.0).round() as u64;
        Said {
            reasoning: Some(model.reasoning.to_string()),
            started: Some(message.time_created),
            finished: replied.and_then(|replied| replied.later_by(message.duration())),
            provider: model.provider.as_deref().map(str::to_owned),
            model: model.model.as_deref().map(str::to_owned),
            tokens: (tokens > 0).then_some(tokens),
            reasoning_ms: (reasoning_ms > 0).then_some(reasoning_ms),
            first_token_ms: replied.map(|replied| replied.milliseconds_since(message.time_created)),
            ..said
        }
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

fn entries(chat: &Chat, format: Format) -> Vec<Entry> {
    (chat.path().into_iter().filter(|turn| turn.enabled))
        .filter_map(|turn| {
            let active = usize::from(turn.active_message?);
            let (shown, said) = if format == Format::SillyTavern {
                (active, turn.alternates.iter().map(Said::of).collect())
            } else {
                (0, vec![Said::text(&turn.alternates[active])])
            };
            Some(Entry { enabled: true, shown, said })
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
    let spoken = messages.into_iter().filter(|message| !message.content.is_empty());
    spoken.map(|message| plain(&message.participant, message.content.as_str())).collect::<Vec<_>>().join("\n\n")
}

fn markdown(title: &str, entries: &[Entry]) -> String {
    let messages = spoken(entries).map(|said| format!("\n### {}\n\n{}\n", said.name(), said.content));
    format!("# {title}\n") + &messages.collect::<String>()
}

pub fn export(chat: &Chat, title: &str, format: Format) -> String {
    let entries = entries(chat, format);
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

pub fn read(text: &str, now: Timestamp) -> Option<Vec<Conversation>> {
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
    let message =
        Message { time_created: created, ..Message::with_participant(said.role, name, content, &chat.source) };
    if said.role != Role::Assistant {
        return message;
    }
    let model = ModelReply {
        provider: said.provider.map(Arc::from),
        model: said.model.map(Arc::from),
        reasoning: said.reasoning.map_or_else(Text::empty, |reasoning| Arc::new(Text::new(reasoning))),
        timing: Timing { reply_received_time: said.replied, ..Timing::default() },
        ..ModelReply::default()
    };
    Message { reply: Some(Box::new(model)), ..message }
}

pub fn chat(
    Conversation(entries): Conversation,
    config: &Config,
    name: Option<String>,
    source: Source,
) -> chat::Result<Chat> {
    let mut chat = Chat { state: config.defaults.clone(), ..Chat::with_source(name, source) };
    let template = chat.state.context_template(config)?;
    let now = chat.source.now();
    for entry in entries {
        let alternates: Vec<Message> = (entry.said.into_iter())
            .map(|said| {
                let content = apply_context_formatting(template, &said.content, false);
                message(said, &chat, config, content, now)
            })
            .collect();
        let time_created = alternates[entry.shown].time_created;
        chat.register_turn(Turn {
            id: chat.source.id(),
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
