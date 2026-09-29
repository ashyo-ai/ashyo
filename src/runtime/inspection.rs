//! Prompt inspection; freezes a chat copy, so nothing persists.

use serde_json::Value;

use crate::chat::{Chat, HumanMessage, Message, Timestamp, Turn};
use crate::context::{
    self, Estimate, Estimator, Overhead, ProviderCounts, RequestType, Snapshot,
    build_prompt_overview, decode_context_record, effective_context_size, encode_prompt_inspection,
};
use crate::prompt::{Inputs, apply_context_formatting};
use crate::provider;
use crate::view::ContextUsage;

use super::{Connection, Result, Runtime};

/// Prices a recorded prompt with none of the backend's counts, only what its provider learned.
struct Recorded<'a>(&'a Runtime);

impl ProviderCounts for Recorded<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        let adapter = snapshot.inputs.provider.adapter();
        adapter.estimate_overhead(self.0, snapshot)
    }

    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        provider::select_tokenizer_vocabulary(inputs.provider.adapter(), self.0, inputs)
    }
}

impl Connection<'_> {
    /// Leaves out `source_turn` for a swipe, frozen and planned as the generation freezes it.
    fn inspect_prompt(
        &self,
        request_type: RequestType,
        source_turn: Option<&str>,
    ) -> Result<String> {
        let snapshot = self.freeze_prompt_snapshot(request_type, source_turn, false)?;
        let estimator = Estimator {
            provider: self,
            vocabularies: &self.runtime.vocabularies,
        };
        let estimate = estimator.build_prompt_estimate(&snapshot);
        Ok(encode_prompt_inspection(&snapshot, &estimate))
    }
}

impl Runtime {
    /// As [`Runtime::prepare_chat_send`] accepts it; the chat is left as it was.
    pub fn inspect_chat_send(&self, chat_id: &str, content: &str) -> Result<String> {
        let (mut chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            (
                Runtime::streamable_chat(&mut shared, chat_id)?.clone(),
                config,
            )
        };
        let content = apply_context_formatting(chat.context_template(&config)?, content, false);
        if !content.is_empty() {
            let message = HumanMessage::new(&chat, content);
            chat.register_turn(Turn::new(Message::Human(message)));
        }
        Connection::new(self, &chat, &config)?.inspect_prompt(RequestType::Completion, None)
    }

    pub fn inspect_chat_swipe(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, _, _) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            (chat.clone(), config)
        };
        Connection::new(self, &chat, &config)?
            .inspect_prompt(RequestType::CompletionSwipe, Some(turn_id))
    }

    pub fn inspect_chat_continue(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            chat.check_continuable(&config, turn, message)?;
            (chat.clone(), config)
        };
        Connection::new(self, &chat, &config)?.inspect_prompt(RequestType::CompletionContinue, None)
    }

    /// Its overhead is priced as its provider prices it from what the runtime learned.
    pub fn read_message_itemization(&self, chat_id: &str, message_id: &str) -> Result<String> {
        let chat = self.with_chat(chat_id, |chat| chat.clone())?;
        let estimator = Estimator {
            provider: &Recorded(self),
            vocabularies: &self.vocabularies,
        };
        let store = self.store(chat_id);
        Ok(context::read_message_itemization(
            &store, &chat, message_id, &estimator,
        )?)
    }

    /// The last built prompt's total as the chat holds it; nothing is read from disk.
    pub fn context_usage(&self, chat_id: &str) -> Result<ContextUsage> {
        let config = self.config();
        let (used, size) = self.with_chat(chat_id, |chat| {
            (chat.prompt_total, effective_context_size(chat, &config))
        })?;
        Ok(ContextUsage { used, size: size? })
    }

    pub(super) fn prompt_total(&self, snapshot: &Snapshot) -> i64 {
        let estimator = Estimator {
            provider: &Recorded(self),
            vocabularies: &self.vocabularies,
        };
        build_prompt_overview(snapshot, &estimator.build_prompt_estimate(snapshot)).total
    }

    /// The newest context record that reads back, by prompt build time; none when none does.
    pub(super) fn recorded_prompt_total(&self, chat: &Chat) -> Result<Option<i64>> {
        let store = self.store(&chat.id);
        let mut records = Vec::new();
        for id in store.list_record_ids()? {
            if chat.find_message(&id).is_err() {
                continue;
            }
            if let Some(record) = store.read_record(&id)? {
                let time = record
                    .get("time_created")
                    .and_then(Value::as_str)
                    .and_then(Timestamp::parse);
                records.push((time, record));
            }
        }
        records.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        for (_, record) in records {
            if let Some(snapshot) = decode_context_record(&store, chat, &record)? {
                return Ok(Some(self.prompt_total(&snapshot)));
            }
        }
        Ok(None)
    }
}
