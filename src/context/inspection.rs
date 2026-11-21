use std::collections::HashMap;

use strum::{EnumMessage, IntoStaticStr};
use uuid::Uuid;

use crate::chat::{Chat, Records, Result, Turn};
use crate::config::Protocol;
use crate::prompt::Candidate;

use super::{
    Origin, Overview, Presentation, PromptBudget, Snapshot, build_prompt_budget, build_prompt_estimate,
    build_prompt_overview, decode_context_record, share_prompt_total,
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
    pub fn description(self) -> &'static str {
        self.get_message().expect("every status carries a message")
    }
}

crate::labels!(ItemizationStatus);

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
    pub(crate) fn new(snapshot: &Snapshot, chat: &Chat, draft: Option<&Turn>) -> ItemizedPrompt {
        let mut numbers = chat.numbers();
        numbers.extend(draft.map(|draft| (draft.id, chat.item_count() + 1)));
        ItemizedPrompt::numbered(snapshot, &numbers)
    }

    fn numbered(snapshot: &Snapshot, numbers: &HashMap<Uuid, usize>) -> ItemizedPrompt {
        let estimate = build_prompt_estimate(snapshot);
        let (selected, total) = share_prompt_total(snapshot, &estimate);
        let overview = build_prompt_overview(&selected, total);
        let items = (selected.into_iter())
            .map(|candidate| Item { presentation: candidate.presentation(Some(numbers)), candidate })
            .collect();
        let artifact = match snapshot.inputs.protocol {
            Protocol::TextCompletions => crate::provider::render_text_completions_prompt(snapshot),
            Protocol::ChatCompletions => serde_json::to_string_pretty(&crate::provider::chat_messages(snapshot))
                .expect("messages encode as JSON"),
        };
        ItemizedPrompt {
            artifact,
            overview,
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

pub fn read_message_itemization(records: Option<&Records>, chat: &Chat, message_id: Uuid) -> Result<Itemization> {
    let itemization = |status, snapshot: Option<&Snapshot>| Itemization {
        status,
        prompt: snapshot.map(|snapshot| ItemizedPrompt::numbered(snapshot, &chat.numbers())),
        moved: chat.find_message(message_id).is_ok_and(|message| message.moved),
    };
    let held = match chat.find_message(message_id) {
        Ok(message) if message.reply.is_some() => chat.prompt_snapshots.get(&message_id).map(|snapshot| &**snapshot),
        _ => None,
    };
    if let Some(snapshot) = held.filter(|_| chat.unsaved.holds_record(message_id)) {
        return Ok(itemization(ItemizationStatus::InMemory, Some(snapshot)));
    }
    if let Some(records) = records
        && let Some(record) = records.record(message_id)?
        && let Some(snapshot) = decode_context_record(records, chat, &record)?
    {
        return Ok(itemization(ItemizationStatus::Recorded, Some(&snapshot)));
    }
    if let Some(snapshot) = held {
        return Ok(itemization(ItemizationStatus::InMemory, Some(snapshot)));
    }
    Ok(itemization(ItemizationStatus::Unavailable, None))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::chat::tests::{NoCounts, committed, replied, snapshot};
    use crate::chat::{Message, Patch, SettingsPatch};
    use crate::config::{Config, GenerationType, Kind, Protocol, ProviderKey};
    use crate::context::{Estimate, Estimator, Method};

    #[test]
    fn itemizing_a_chat_with_a_draft_matches_itemizing_it_with_the_draft_registered() {
        let estimator = Estimator { provider: &NoCounts };
        for protocol in [Protocol::ChatCompletions, Protocol::TextCompletions] {
            let mut config = Config::default();
            let provider = ProviderKey::all().find(|&key| config.provider(key).protocols().contains(&protocol));
            let mut chat = Chat::new(None);
            let patch = SettingsPatch { connection_provider: Patch::from(provider), ..Default::default() };
            chat.update_settings(&mut config, &patch).unwrap();
            chat.set_setting(&config, Kind::Connection, "context_size", &json!(1200)).unwrap();
            chat.set_setting(&config, Kind::Connection, "protocol", &json!(protocol)).unwrap();
            assert_eq!(chat.state.protocol(&config), Some(protocol));
            for index in 0..40 {
                let text = format!("Message {index} tells a long story about the old lighthouse keeper.");
                let message = match index % 2 {
                    0 => Message::human(&chat, &config, text),
                    _ => Message { content: Arc::new(text.into()), ..Message::model(&chat, &config) },
                };
                chat.register_turn(Turn::new(message));
            }
            let draft = Turn::new(Message::human(&chat, &config, "And then?".to_owned()));
            let mut registered = chat.clone();
            registered.register_turn(draft.clone());
            let itemize = |chat: &Chat, draft: Option<&Turn>| {
                let generation = (GenerationType::Send, None);
                let snapshot = estimator.freeze_prompt_snapshot((chat, draft), &config, generation, None, None);
                ItemizedPrompt::new(&snapshot.unwrap(), chat, draft)
            };
            let expected = itemize(&registered, None);
            let mut planned = itemize(&chat, Some(&draft));
            planned.snapshot.id.clone_from(&expected.snapshot.id);
            planned.snapshot.time_created = expected.snapshot.time_created;
            assert!(!expected.snapshot.plan.rejected.is_empty());
            assert_eq!(planned, expected);
        }
    }

    #[test]
    fn a_measured_prompt_s_rows_carry_the_figures_its_overview_shares_out() {
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Patch::from(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        chat.register_turn(Turn::new(Message::human(&chat, &config, "Hello there.".to_owned())));
        let mut snapshot = snapshot(&chat, &config, GenerationType::Send);
        let doubled = 2 * build_prompt_estimate(&snapshot).total;
        snapshot.measured_count = Some(Estimate::measured(doubled, Method::TokenCount));
        let prompt = ItemizedPrompt::new(&snapshot, &chat, None);
        let rows: i64 = prompt.items.iter().map(|item| item.candidate.estimate.value.unwrap()).sum();
        let categories: i64 = prompt.overview.categories[1..].iter().map(|category| category.total).sum();
        assert_eq!(rows, categories);
    }

    #[test]
    fn a_reply_shows_its_held_prompt_until_its_record_is_written() {
        let (store, config, mut chat, id) = replied(&["Hello there."]);
        committed(&mut chat, &store);
        let swiped = snapshot(&chat, &config, GenerationType::Swipe);
        chat.keep_snapshot(id, swiped);
        let itemize = |chat: &Chat| {
            let records = store.records().unwrap();
            let itemization = read_message_itemization(records.as_ref(), chat, id).unwrap();
            (itemization.status, itemization.prompt.unwrap().snapshot.request_type)
        };
        let held = (ItemizationStatus::InMemory, GenerationType::Swipe);
        assert_eq!(itemize(&chat), held, "the file holds the earlier prompt's record");
        let commit = chat.take_commit(&store);
        assert_eq!(itemize(&chat), held, "while its write is under way");
        store.commit(&commit).unwrap();
        chat.land_commit(&commit);
        assert_eq!(itemize(&chat), (ItemizationStatus::Recorded, GenerationType::Swipe));
    }

    #[test]
    fn a_recorded_prompt_numbers_its_history_by_the_turns_current_positions_and_a_deleted_one_not_at_all() {
        let (store, _, mut chat, reply) = replied(&["One.", "Two.", "Three."]);
        committed(&mut chat, &store);
        let ids: Vec<Uuid> = chat.turns.iter().map(|turn| turn.id).collect();
        chat.move_turns(&[ids[2]], 0).unwrap();
        chat.delete_turns(&[ids[1]]).unwrap();
        let records = store.records().unwrap();
        let itemization = read_message_itemization(records.as_ref(), &chat, reply).unwrap();
        let headers: Vec<String> =
            itemization.prompt.unwrap().items.into_iter().map(|item| item.presentation.header).collect();
        assert_eq!(
            headers,
            ["Persona · Description", "Character · Description", "Turn 2 · User", "Turn · User", "Turn 1 · User"]
        );
    }
}
