use log::trace;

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
        Some(unit) if item.kind.is_context_row() => inputs.render_row_unit(items, unit),
        _ => item.content.clone(),
    }
}

impl Inputs {
    pub fn render_chat_completions_item(&self, items: &[Candidate], index: usize) -> String {
        let item = &items[index];
        if !item.kind.is_context_row() {
            return item.content.clone();
        }
        chat_completions_content(self, &self.row_units(items), items, index)
    }

    fn squashes(&self, role: Role, kind: CandidateKind) -> bool {
        self.squash_system_messages && role == Role::System && kind != CandidateKind::CharacterExampleMessages
    }

    fn count_messages(&self, lead: &[Candidate], roles: impl Iterator<Item = Role>) -> usize {
        let lead = lead.iter().map(|item| (item.role, item.kind));
        let items = lead.chain(roles.map(|role| (role, CandidateKind::ChatMessage)));
        let messages = squash(items.map(|(role, kind)| (self.squashes(role, kind), message(role, ""))));
        self.post_process(messages).len()
    }

    pub fn count_elided_messages(&self, lead: &[Candidate], bounded: impl IntoIterator<Item = Role>) -> usize {
        let roles: Vec<Role> = bounded.into_iter().collect();
        let ends = roles.first().into_iter().chain(roles.last()).copied();
        self.count_messages(lead, roles.iter().copied()).saturating_sub(self.count_messages(lead, ends))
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
        let messages = selected.iter().enumerate().map(|(index, item)| {
            (
                self.squashes(item.role, item.kind),
                message(item.role, chat_completions_content(self, &units, selected, index)),
            )
        });
        let messages = self.post_process(squash(messages));
        trace!("Rendered the chat-completions messages: {messages:?}");
        messages
    }
}
