//! Prompt inspection and the itemization of context records.

use serde_json::{Value, json};

use crate::chat::{Chat, Message, Result};
use crate::config::Protocol;
use crate::prompt::Candidate;

use super::{
    Estimator, Overview, Presentation, PromptBudget, Snapshot, Store, TreeNode, build_prompt_budget,
    build_prompt_overview, build_prompt_tree, decode_context_record,
};

/// Where an itemization's prompt came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemizationStatus {
    Recorded,
    /// No record was written, so it is lost when the app restarts.
    InMemory,
    Unavailable,
}

impl ItemizationStatus {
    pub fn label(self) -> &'static str {
        match self {
            ItemizationStatus::Recorded => "Recorded",
            ItemizationStatus::InMemory => "This session only",
            ItemizationStatus::Unavailable => "Not recorded",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ItemizationStatus::Recorded => "Frozen when this message was generated and read back from disk.",
            ItemizationStatus::InMemory => {
                "Held in memory. No record was written, so it is lost when the app restarts."
            }
            ItemizationStatus::Unavailable => "No itemization was recorded for this message.",
        }
    }
}

/// Text-completions gives the prompt; chat-completions the messages as an indented JSON array.
fn build_prompt_artifact(snapshot: &Snapshot) -> String {
    match snapshot.inputs.protocol {
        Protocol::TextCompletions => crate::provider::render_text_completions_prompt(snapshot),
        Protocol::ChatCompletions => {
            let messages: Vec<Value> = snapshot
                .inputs
                .build_chat_completions_messages(&snapshot.plan.selected_items())
                .into_iter()
                .map(|message| json!({"role": message.role, "content": message.content}))
                .collect();
            serde_json::to_string_pretty(&messages).expect("messages encode as JSON")
        }
    }
}

/// A selected candidate with how the breakdown presents it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub candidate: Candidate,
    pub presentation: Presentation,
}

/// A prompt priced as its provider prices it from what the runtime learned: a message's, or one inspected before it is sent.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemizedPrompt {
    pub snapshot: Snapshot,
    pub artifact: String,
    pub tree: TreeNode,
    pub overview: Overview,
    /// None without a context size.
    pub budget: Option<PromptBudget>,
    /// The plan's selected candidates, in prompt order.
    pub items: Vec<Item>,
}

impl ItemizedPrompt {
    pub(crate) fn new(snapshot: &Snapshot, chat: &Chat, estimator: &Estimator<'_>) -> ItemizedPrompt {
        let estimate = estimator.build_prompt_estimate(snapshot);
        let items = (snapshot.plan.selected_items().into_iter())
            .map(|candidate| Item { presentation: candidate.presentation(Some(chat)), candidate })
            .collect();
        ItemizedPrompt {
            artifact: build_prompt_artifact(snapshot),
            tree: build_prompt_tree(snapshot, &estimate),
            overview: build_prompt_overview(snapshot, &estimate),
            budget: build_prompt_budget(snapshot, &estimate),
            items,
            snapshot: snapshot.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Itemization {
    pub status: ItemizationStatus,
    pub message_id: String,
    pub turn_id: Option<String>,
    /// None when unavailable.
    pub prompt: Option<ItemizedPrompt>,
}

/// Falls back from the record to the in-memory snapshot; a gone content blob gets a placeholder.
pub fn read_message_itemization(
    store: &Store,
    chat: &Chat,
    message_id: &str,
    estimator: &Estimator<'_>,
) -> Result<Itemization> {
    let itemization = |status, turn_id: Option<&str>, snapshot: Option<&Snapshot>| Itemization {
        status,
        message_id: message_id.to_owned(),
        turn_id: turn_id.map(str::to_owned),
        prompt: snapshot.map(|snapshot| ItemizedPrompt::new(snapshot, chat, estimator)),
    };
    if let Some(record) = store.read_record(message_id)?
        && let Some(snapshot) = decode_context_record(store, chat, &record)?
    {
        let turn_id = record.get("turn_id").and_then(Value::as_str);
        return Ok(itemization(ItemizationStatus::Recorded, turn_id, Some(&snapshot)));
    }
    let held = match chat.find_message(message_id) {
        Ok(Message::Model(_)) => chat.prompt_snapshots.get(message_id),
        _ => None,
    };
    if let Some(snapshot) = held {
        let turn_id = chat.message_turn(message_id).ok().map(|turn| turn.id.as_str());
        return Ok(itemization(ItemizationStatus::InMemory, turn_id, Some(snapshot)));
    }
    Ok(itemization(ItemizationStatus::Unavailable, None, None))
}
