use serde_json::{Value, json};
use strum::{EnumMessage, IntoStaticStr};
use uuid::Uuid;

use crate::chat::{Chat, Message, Records, Result, Turn};
use crate::config::Protocol;
use crate::prompt::Candidate;

use super::{
    Estimator, Numbers, Origin, Overview, Presentation, PromptBudget, Snapshot, build_prompt_budget,
    build_prompt_overview, decode_context_record,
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

impl Item {
    pub fn origin(&self) -> String {
        match (self.presentation.origin, &self.candidate.source_id) {
            (Origin::LoreBook, Some(book)) => format!("{} “{book}”", Origin::LoreBook.label()),
            (origin, _) => origin.label().to_owned(),
        }
    }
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
        ItemizedPrompt::numbered(snapshot, Numbers::Live(Some(chat), draft), estimator)
    }

    fn numbered(snapshot: &Snapshot, numbers: Numbers, estimator: &Estimator<'_>) -> ItemizedPrompt {
        let estimate = estimator.build_prompt_estimate(snapshot);
        let mut selected = snapshot.plan.selected_items();
        for (head, feed) in snapshot.inputs.head_outlets(&selected) {
            if !selected[head].outlets.contains(feed) {
                selected[head].outlets.push(feed.clone());
            }
        }
        let items = (selected.into_iter())
            .map(|candidate| Item { presentation: candidate.presentation(numbers), candidate })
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
    records: Option<&Records>,
    chat: &Chat,
    message_id: Uuid,
    estimator: &Estimator<'_>,
) -> Result<Itemization> {
    let itemization = |status, snapshot: Option<&Snapshot>, made_for: Uuid| {
        let numbered = |snapshot| {
            let numbers = match chat.numbers(made_for) {
                numbers if numbers.is_empty() => chat.numbers(message_id),
                numbers => numbers,
            };
            ItemizedPrompt::numbered(snapshot, Numbers::Recorded(&numbers), estimator)
        };
        Itemization {
            status,
            prompt: snapshot.map(numbered),
            moved: chat.find_message(message_id).is_ok_and(Message::moved),
        }
    };
    let held_for = chat.snapshot_origin(message_id);
    let held = match chat.find_message(message_id) {
        Ok(Message::Model(_)) => chat.prompt_snapshots.get(&message_id).map(|snapshot| &**snapshot),
        _ => None,
    };
    if let Some(snapshot) = held.filter(|_| chat.unsaved.holds_record(message_id)) {
        return Ok(itemization(ItemizationStatus::InMemory, Some(snapshot), held_for));
    }
    if let Some(records) = records
        && let Some(record) = records.record(message_id)?
        && let Some(snapshot) = decode_context_record(records, chat, &record)?
    {
        let made_for = record.get("message_id").and_then(Value::as_str).and_then(|id| Uuid::try_parse(id).ok());
        let made_for = made_for.unwrap_or(message_id);
        return Ok(itemization(ItemizationStatus::Recorded, Some(&snapshot), made_for));
    }
    if let Some(snapshot) = held {
        return Ok(itemization(ItemizationStatus::InMemory, Some(snapshot), held_for));
    }
    Ok(itemization(ItemizationStatus::Unavailable, None, message_id))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::chat::{HumanMessage, ModelMessage, SettingsPatch, Store};
    use crate::config::{Config, Kind, Protocol, ProviderKey};
    use crate::context::{LoreRolls, ParityDeltas, ProviderCounts, RequestType, Transcript};
    use crate::prompt::{Inputs, Macros};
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
                    _ => Message::Model(Box::new(ModelMessage {
                        content: Arc::new(text.into()),
                        ..ModelMessage::new(&chat, &config)
                    })),
                };
                chat.register_turn(Turn::new(message));
            }
            let draft = Turn {
                parent: chat.leaf(),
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
                    (RequestType::Completion, None),
                    None,
                    None,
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

    fn snapshot(chat: &Chat, config: &Config, request_type: RequestType) -> Snapshot {
        let inputs = Inputs::freeze(chat, config).unwrap();
        let transcript = Transcript::new(chat, None, None);
        let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
        let framed = (chat, &transcript, &macros);
        let rolls = LoreRolls::default();
        let (mut snapshot, _) =
            Snapshot::frame(framed, config, inputs, None, (request_type, None), rolls, None).unwrap();
        let vocabularies = Vocabularies::new(PathBuf::new());
        let estimator = Estimator { provider: &NoCounts, vocabularies: &vocabularies };
        estimator.plan_prompt_snapshot(&mut snapshot, &transcript, None, false).unwrap();
        snapshot
    }

    fn replied(name: &str, prompts: &[&str]) -> (Store, Config, Chat, Uuid) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Some(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        for text in prompts {
            chat.register_turn(Turn::new(Message::Human(HumanMessage::new(&chat, &config, (*text).to_owned()))));
        }
        let prompt = snapshot(&chat, &config, RequestType::Completion);
        let message = ModelMessage::new(&chat, &config);
        let reply = message.id;
        chat.register_turn(Turn::new(Message::Model(Box::new(message))));
        chat.keep_snapshot(reply, prompt);
        (Store::new(dir.join("chat.db")), config, chat, reply)
    }

    fn moved(chat: &mut Chat, from: usize, to: usize) -> Uuid {
        let id = chat.path()[from].id;
        chat.move_turns(&[id], to).unwrap();
        chat.path()[to].alternates[0].id()
    }

    #[test]
    fn a_reply_shows_its_held_prompt_until_its_record_is_written() {
        let (store, config, mut chat, id) = replied("record-landing", &["Hello there."]);
        let vocabularies = Vocabularies::new(PathBuf::new());
        let estimator = Estimator { provider: &NoCounts, vocabularies: &vocabularies };
        chat.save(&store).unwrap();
        let continued = snapshot(&chat, &config, RequestType::CompletionContinue);
        chat.keep_snapshot(id, continued);
        let itemize = |chat: &Chat| {
            let records = store.records().unwrap();
            let itemization = read_message_itemization(records.as_ref(), chat, id, &estimator).unwrap();
            (itemization.status, itemization.prompt.unwrap().snapshot.request_type)
        };
        let held = (ItemizationStatus::InMemory, RequestType::CompletionContinue);
        assert_eq!(itemize(&chat), held, "the file holds the earlier prompt's record");
        let commit = chat.take_commit(&store);
        assert_eq!(itemize(&chat), held, "while its write is under way");
        store.commit(&commit).unwrap();
        chat.land_commit(&commit);
        assert_eq!(itemize(&chat), (ItemizationStatus::Recorded, RequestType::CompletionContinue));
    }

    #[test]
    fn a_reply_moved_while_its_failed_write_was_under_way_keeps_its_record_under_its_copy() {
        let (store, _, mut chat, reply) = replied("record-moved-landing", &["Hello there."]);
        let commit = chat.take_commit(&store);
        let reply_turn = chat.message_turn(reply).unwrap().id;
        chat.move_turns(&[reply_turn], 0).unwrap();
        let copy = chat.path()[0].alternates[0].id();
        chat.restore_commit(commit);
        chat.save(&store).unwrap();
        assert!(store.records().unwrap().unwrap().record(copy).unwrap().is_some());
    }

    #[test]
    fn a_copy_of_a_copy_made_while_the_first_copys_write_failed_keeps_the_record() {
        let (store, _, mut chat, _) = replied("record-copy-chain", &["Hello there.", "Go on."]);
        chat.save(&store).unwrap();
        moved(&mut chat, 2, 1);
        let commit = chat.take_commit(&store);
        let second = moved(&mut chat, 1, 0);
        chat.restore_commit(commit);
        chat.save(&store).unwrap();
        assert!(store.records().unwrap().unwrap().record(second).unwrap().is_some());
    }

    #[test]
    fn a_reply_copied_again_while_its_first_copy_s_write_is_under_way_numbers_along_the_path_it_was_made_for() {
        let (store, _, mut chat, _) = replied("record-copied-twice", &["One.", "Two.", "Three."]);
        let vocabularies = Vocabularies::new(PathBuf::new());
        let estimator = Estimator { provider: &NoCounts, vocabularies: &vocabularies };
        moved(&mut chat, 3, 1);
        let commit = chat.take_commit(&store);
        store.commit(&commit).unwrap();
        let second = moved(&mut chat, 1, 0);
        chat.land_commit(&commit);
        let itemize = |chat: &Chat| {
            let records = store.records().unwrap();
            let itemization = read_message_itemization(records.as_ref(), chat, second, &estimator).unwrap();
            let items = itemization.prompt.unwrap().items.into_iter();
            (itemization.status, items.map(|item| item.presentation.header).collect::<Vec<_>>())
        };
        let numbered =
            ["Persona · Description", "Character · Description", "Turn 1 · User", "Turn 2 · User", "Turn 3 · User"]
                .map(str::to_owned)
                .to_vec();
        assert_eq!(itemize(&chat), (ItemizationStatus::InMemory, numbered.clone()));
        chat.save(&store).unwrap();
        assert_eq!(itemize(&chat), (ItemizationStatus::Recorded, numbered));
    }
}
