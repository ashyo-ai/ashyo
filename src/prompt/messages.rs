use log::trace;

use super::placement::arrange_items;
use super::text::RowUnit;
use super::{Candidate, CandidateKind, Inputs, Role};
use crate::config::PromptPostProcessing;

const STRICT_PLACEHOLDER: &str = "[Start a new chat]";

#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

fn message(role: Role, content: impl Into<String>) -> ChatMessage {
    ChatMessage { role, content: content.into() }
}

fn join(previous: &mut ChatMessage, content: &str) {
    previous.content.push_str("\n\n");
    previous.content.push_str(content);
}

fn squash(messages: impl IntoIterator<Item = (bool, ChatMessage)>) -> Vec<ChatMessage> {
    let mut squashed: Vec<ChatMessage> = Vec::new();
    let mut previous_squashable = false;
    for (squash, message) in messages {
        match squashed.last_mut() {
            Some(previous) if squash && previous_squashable => join(previous, &message.content),
            _ => squashed.push(message),
        }
        previous_squashable = squash;
    }
    squashed
}

fn merge_consecutive(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut merged: Vec<ChatMessage> = Vec::new();
    for message in messages {
        match merged.last_mut() {
            Some(previous) if previous.role == message.role => join(previous, &message.content),
            _ => merged.push(message),
        }
    }
    merged
}

fn restrict_system_messages(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let demoted = messages
        .into_iter()
        .enumerate()
        .map(|(index, mut message)| {
            if index > 0 && message.role == Role::System {
                message.role = Role::User;
            }
            message
        })
        .collect();
    merge_consecutive(demoted)
}

fn enforce_leading_user_message(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let position = match messages.first() {
        Some(first) if first.role == Role::System => 1,
        _ => 0,
    };
    if messages.get(position).is_none_or(|next| next.role != Role::User) {
        messages.insert(position, message(Role::User, STRICT_PLACEHOLDER));
    }
    messages
}

fn chat_completions_content(inputs: &Inputs, units: &[RowUnit], items: &[Candidate], index: usize) -> String {
    let item = &items[index];
    match units.iter().find(|unit| unit.index == index) {
        Some(unit) if item.is_context_row() => inputs.render_row_unit(items, unit),
        _ => inputs.message_content(item).into_owned(),
    }
}

impl Inputs {
    pub fn render_speaker_label(&self, item: &Candidate) -> Option<String> {
        if self.prompt_post_processing != PromptPostProcessing::SingleUser || item.role == Role::System {
            return None;
        }
        let name = self.speaker_name(item.role, item.participant.as_deref());
        let label = format!("{name}: ");
        (!name.is_empty() && !self.message_content(item).starts_with(&label)).then_some(label)
    }

    pub fn render_chat_completions_item(&self, items: &[Candidate], index: usize) -> String {
        let item = &items[index];
        if !item.is_context_row() {
            return self.message_content(item).into_owned();
        }
        chat_completions_content(self, &self.row_units(items), items, index)
    }

    fn squashes(&self, role: Role, kind: CandidateKind) -> bool {
        self.squash_system_messages && role == Role::System && kind != CandidateKind::CharacterExampleMessages
    }

    fn post_process(&self, messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
        match self.prompt_post_processing {
            PromptPostProcessing::None => messages,
            PromptPostProcessing::MergeConsecutive => merge_consecutive(messages),
            PromptPostProcessing::SemiStrict => restrict_system_messages(merge_consecutive(messages)),
            PromptPostProcessing::Strict => {
                enforce_leading_user_message(restrict_system_messages(merge_consecutive(messages)))
            }
            PromptPostProcessing::SingleUser if messages.is_empty() => messages,
            PromptPostProcessing::SingleUser => {
                let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
                vec![message(Role::User, contents.join("\n\n"))]
            }
        }
    }

    pub fn build_chat_completions_messages(&self, selected: &[Candidate]) -> Vec<ChatMessage> {
        let units = self.row_units(selected);
        let messages = arrange_items(selected, false).into_iter().map(|index| {
            let item = &selected[index];
            let mut content = self.render_speaker_label(item).unwrap_or_default();
            content.push_str(&chat_completions_content(self, &units, selected, index));
            (self.squashes(item.role, item.kind), message(item.role, content))
        });
        let messages = self.post_process(squash(messages));
        trace!("Rendered the chat-completions messages: {messages:?}");
        messages
    }
}
