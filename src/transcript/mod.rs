mod sharegpt;

use serde_json::Value;
use strum::{IntoStaticStr, VariantArray};

use crate::chat::{self, Chat, Message, ModelReply, Role, Source, Text, Turn, participant};
use crate::config::Config;
use crate::prompt::apply_context_formatting;

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr, VariantArray)]
pub enum Format {
    Markdown,
    #[strum(serialize = "ShareGPT")]
    ShareGpt,
}

impl Format {
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Format::Markdown => &["md"],
            Format::ShareGpt => &["json"],
        }
    }
}

crate::labels!(Format);

struct Said {
    role: Role,
    content: String,
}

pub fn plain_messages<'a>(messages: impl IntoIterator<Item = &'a Message>) -> String {
    let spoken = messages.into_iter().filter(|message| !message.content.is_empty());
    let content = |message: &Message| message.content.as_str().replace("\r\n", "\n");
    spoken.map(|message| format!("{}: {}", message.participant, content(message))).collect::<Vec<_>>().join("\n\n")
}

fn markdown(title: &str, messages: &[&Message]) -> String {
    let spoken = messages.iter().filter(|message| !message.content.is_empty());
    let messages = spoken.map(|message| format!("\n### {}\n\n{}\n", message.participant, message.content));
    format!("# {title}\n") + &messages.collect::<String>()
}

pub fn export(chat: &Chat, title: &str, format: Format) -> String {
    let messages: Vec<&Message> =
        (chat.path().into_iter().filter(|turn| !turn.hidden)).filter_map(|turn| turn.active()).collect();
    match format {
        Format::Markdown => markdown(title, &messages),
        Format::ShareGpt => sharegpt::write(&messages),
    }
}

pub struct Conversation(Vec<Said>);

impl Conversation {
    pub fn messages(&self) -> usize {
        self.0.len()
    }
}

pub fn read(text: &str) -> Option<Vec<Conversation>> {
    if let Some(conversations) = serde_json::from_str(text).ok().and_then(|value| sharegpt::read(&value)) {
        return Some(conversations);
    }
    let lines = (text.lines().filter(|line| !line.trim().is_empty()))
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()
        .ok()?;
    sharegpt::read(&Value::Array(lines))
}

pub fn chat(
    Conversation(messages): Conversation,
    config: &Config,
    name: Option<String>,
    source: Source,
) -> chat::Result<Chat> {
    let mut chat = Chat { state: config.defaults.clone(), ..Chat::with_source(name, source) };
    let template = chat.state.context_template(config)?;
    let now = chat.source.now();
    for said in messages {
        let content = apply_context_formatting(template, &said.content, false);
        let message =
            Message::with_participant(said.role, participant(&chat, config, said.role), content, &chat.source);
        let model = || Box::new(ModelReply { reasoning: Text::empty(), ..ModelReply::default() });
        let alternates =
            vec![Message { time_created: now, reply: (said.role == Role::Assistant).then(model), ..message }];
        chat.register_turn(Turn {
            id: chat.source.id(),
            parent: None,
            label: None,
            hidden: false,
            time_created: now,
            time_modified: None,
            active_message: Some(0),
            alternates,
            shares: None,
            copy_of: None,
        });
    }
    Ok(chat)
}
