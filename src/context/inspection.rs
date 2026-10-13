use serde_json::{Value, json};
use strum::{EnumMessage, IntoStaticStr};

use crate::chat::{Chat, Message, Result, Turn};
use crate::config::Protocol;
use crate::prompt::Candidate;

use super::{
    Estimator, Overview, Presentation, PromptBudget, Snapshot, Store, build_prompt_budget, build_prompt_overview,
    decode_context_record,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr, EnumMessage)]
pub enum ItemizationStatus {
    #[strum(message = "Frozen when this message was generated and read back from disk.")]
    Recorded,
    #[strum(
        serialize = "This session only",
        message = "Held in memory. No record was written, so it is lost when the app restarts."
    )]
    InMemory,
    #[strum(serialize = "Not recorded", message = "No itemization was recorded for this message.")]
    Unavailable,
}

impl ItemizationStatus {
    pub fn label(self) -> &'static str {
        self.into()
    }

    pub fn description(self) -> &'static str {
        self.get_message().expect("every status carries a message")
    }
}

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

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub candidate: Candidate,
    pub presentation: Presentation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemizedPrompt {
    pub snapshot: Snapshot,
    pub artifact: String,
    pub overview: Overview,
    pub budget: Option<PromptBudget>,
    pub items: Vec<Item>,
}

impl ItemizedPrompt {
    pub(crate) fn new(
        snapshot: &Snapshot,
        chat: &Chat,
        draft: Option<&Turn>,
        estimator: &Estimator<'_>,
    ) -> ItemizedPrompt {
        let estimate = estimator.build_prompt_estimate(snapshot);
        let items = (snapshot.plan.selected_items().into_iter())
            .map(|candidate| Item { presentation: candidate.presentation(Some(chat), draft), candidate })
            .collect();
        ItemizedPrompt {
            artifact: build_prompt_artifact(snapshot),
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
    pub prompt: Option<ItemizedPrompt>,
    pub moved: bool,
}

pub fn read_message_itemization(
    store: &Store,
    chat: &Chat,
    message_id: &str,
    estimator: &Estimator<'_>,
) -> Result<Itemization> {
    let itemization = |status, snapshot: Option<&Snapshot>| Itemization {
        status,
        prompt: snapshot.map(|snapshot| ItemizedPrompt::new(snapshot, chat, None, estimator)),
        moved: chat.find_message(message_id).is_ok_and(Message::moved),
    };
    if let Some(record) = store.read_record(message_id)?
        && let Some(snapshot) = decode_context_record(store, chat, &record)?
    {
        return Ok(itemization(ItemizationStatus::Recorded, Some(&snapshot)));
    }
    let held = match chat.find_message(message_id) {
        Ok(Message::Model(_)) => chat.prompt_snapshots.get(message_id),
        _ => None,
    };
    if let Some(snapshot) = held {
        return Ok(itemization(ItemizationStatus::InMemory, Some(snapshot)));
    }
    Ok(itemization(ItemizationStatus::Unavailable, None))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::chat::{HumanMessage, ModelMessage, SettingsPatch};
    use crate::config::{Config, Kind, Protocol, ProviderKey};
    use crate::context::{ParityDeltas, ProviderCounts, RequestType};
    use crate::tokenizer::Vocabularies;

    struct NoCounts;

    impl ProviderCounts for NoCounts {}

    #[test]
    fn itemizing_a_chat_with_a_draft_matches_itemizing_it_with_the_draft_registered() {
        let vocabularies = Vocabularies::new(PathBuf::new());
        let estimator = Estimator { provider: &NoCounts, vocabularies: &vocabularies };
        for protocol in [Protocol::ChatCompletions, Protocol::TextCompletions] {
            let mut config = Config::default();
            let provider = ProviderKey::all().find(|&key| config.provider(key).protocols().contains(&protocol));
            let mut chat = Chat::new(None);
            let patch = SettingsPatch { connection_provider: Some(provider), ..Default::default() };
            chat.update_settings(&mut config, &patch).unwrap();
            chat.set_setting(&config, Kind::Connection, "context_size", &json!(1200)).unwrap();
            chat.set_setting(&config, Kind::Connection, "protocol", &json!(protocol)).unwrap();
            assert_eq!(chat.protocol(&config), Some(protocol));
            for index in 0..40 {
                let text = format!("Message {index} tells a long story about the old lighthouse keeper.");
                let message = match index % 2 {
                    0 => Message::Human(HumanMessage::new(&chat, &config, text)),
                    _ => Message::Model(ModelMessage { content: Arc::new(text), ..ModelMessage::new(&chat, &config) }),
                };
                chat.register_turn(Turn::new(message));
            }
            let draft = Turn {
                parent: chat.leaf().map(str::to_owned),
                ..Turn::new(Message::Human(HumanMessage::new(&chat, &config, "And then?".to_owned())))
            };
            let mut registered = chat.clone();
            registered.register_turn(draft.clone());
            let itemize = |chat: &Chat, draft: Option<&Turn>| {
                let parity = ParityDeltas::default();
                let snapshot = estimator.freeze_prompt_snapshot(
                    (chat, draft, None),
                    &config,
                    &parity,
                    RequestType::Completion,
                    None,
                    false,
                );
                ItemizedPrompt::new(&snapshot.unwrap(), chat, draft, &estimator)
            };
            let expected = itemize(&registered, None);
            let mut planned = itemize(&chat, Some(&draft));
            planned.snapshot.id.clone_from(&expected.snapshot.id);
            planned.snapshot.time_created = expected.snapshot.time_created;
            assert!(!expected.snapshot.plan.rejected.is_empty());
            assert_eq!(planned, expected);
        }
    }
}
