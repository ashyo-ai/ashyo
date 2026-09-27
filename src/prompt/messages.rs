//! The chat-completions message list: one message per candidate, the rows' candidates with
//! their row prefixes, consecutive system messages squashed as the context template sets, then
//! post-processed as it sets. Each list rendered is logged at `trace`.

use log::trace;

use super::text::RowUnit;
use super::{Candidate, CandidateKind, Inputs, Role};
use crate::config::PromptPostProcessing;

/// The user message strict post-processing inserts where the list does not open with one.
const STRICT_PLACEHOLDER: &str = "[Start a new chat]";

/// A chat-completions message.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

fn message(role: Role, content: impl Into<String>) -> ChatMessage {
    ChatMessage {
        role,
        content: content.into(),
    }
}

/// Append `content` to `previous`'s content after a blank line.
fn join(previous: &mut ChatMessage, content: &str) {
    previous.content.push_str("\n\n");
    previous.content.push_str(content);
}

/// `messages` with each run of messages of one role merged into one.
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

/// `messages` with every system message after the first message made a user message, then
/// merged.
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

/// `messages` with the placeholder user message inserted after a leading system message, or at
/// the start, unless a user message is already there.
fn enforce_leading_user_message(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let position = match messages.first() {
        Some(first) if first.role == Role::System => 1,
        _ => 0,
    };
    if messages
        .get(position)
        .is_none_or(|next| next.role != Role::User)
    {
        messages.insert(position, message(Role::User, STRICT_PLACEHOLDER));
    }
    messages
}

/// The content of the candidate at `index` as a chat-completions message: a candidate a row
/// renders as the row renders it, with its row prefix; any other its content.
fn chat_completions_content(units: &[RowUnit], index: usize, item: &Candidate) -> String {
    match units.iter().find(|unit| unit.index == index) {
        Some(unit) if item.kind.is_context_row() => format!("{}{}", unit.prefix, unit.content),
        _ => item.content.clone(),
    }
}

impl Inputs {
    /// The content of the candidate at `index` in `items` as a chat-completions message, before
    /// squashing and post-processing.
    pub fn render_chat_completions_item(&self, items: &[Candidate], index: usize) -> String {
        chat_completions_content(&self.row_units(items), index, &items[index])
    }

    /// `messages` post-processed as the frozen context template sets.
    fn post_process(&self, messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
        match self.prompt_post_processing {
            PromptPostProcessing::None => messages,
            PromptPostProcessing::MergeConsecutive => merge_consecutive(messages),
            PromptPostProcessing::SemiStrict => {
                restrict_system_messages(merge_consecutive(messages))
            }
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

    /// The chat-completions messages for the `selected` candidates: one per candidate, a
    /// candidate a row renders as the row renders it, and, when the context template squashes
    /// system messages, each run of system candidates other than example messages as one
    /// message; then post-processed.
    pub fn build_chat_completions_messages(&self, selected: &[Candidate]) -> Vec<ChatMessage> {
        let units = self.row_units(selected);
        let mut messages: Vec<ChatMessage> = Vec::new();
        let mut previous_squashable = false;
        for (index, item) in selected.iter().enumerate() {
            let content = chat_completions_content(&units, index, item);
            let squash = self.squash_system_messages
                && item.role == Role::System
                && item.kind != CandidateKind::CharacterExampleMessages;
            match messages.last_mut() {
                Some(previous) if squash && previous_squashable => join(previous, &content),
                _ => messages.push(message(item.role, content)),
            }
            previous_squashable = squash;
        }
        let messages = self.post_process(messages);
        trace!("Rendered the chat-completions messages: {messages:?}");
        messages
    }
}
