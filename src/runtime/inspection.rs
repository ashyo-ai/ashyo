
use serde_json::Value;

use crate::chat::{Chat, HumanMessage, Message, Timestamp, Turn};
use crate::context::{
    self, Estimate, Estimator, Overhead, ProviderCounts, RequestType, Snapshot,
    build_prompt_overview, decode_context_record, effective_context_size, encode_prompt_inspection,
};
use crate::prompt::apply_context_formatting;
use crate::view::ContextUsage;

use super::{Adapter, Result, Runtime};

/// The counts a recorded prompt is priced with: none of the backend's, only the overhead the
/// runtime's calibration predicts for it.
struct Recorded<'a>(&'a Runtime);

impl ProviderCounts for Recorded<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        self.0.calibrated_overhead(snapshot)
    }
}

impl Adapter<'_> {
    /// The inspection of the prompt a generation of `request_type` would send, leaving out
    /// `source_turn` for a swipe, frozen and planned as the generation freezes it.
    fn inspect_prompt(
        &self,
        request_type: RequestType,
        source_turn: Option<&str>,
    ) -> Result<String> {
        let snapshot = self.freeze_prompt_snapshot(request_type, source_turn, false)?;
        let slugs = self.runtime.model_slugs();
        let estimator = Estimator {
            provider: self,
            vocabularies: &self.runtime.vocabularies,
            slugs: &slugs,
        };
        let estimate = estimator.build_prompt_estimate(&snapshot);
        Ok(encode_prompt_inspection(&snapshot, &estimate))
    }
}

impl Runtime {
    /// The inspection of the prompt a send of `content` in the open chat with `chat_id` would
    /// put on the wire, as [`Runtime::prepare_chat_send`] accepts it: `content` formatted as the
    /// chat's context template sets and, unless that leaves it empty, a new user turn. The chat
    /// is left as it was.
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
        Adapter::new(self, &chat, &config)?.inspect_prompt(RequestType::Completion, None)
    }

    /// The inspection of the prompt another alternate of the turn with `turn_id` in the open
    /// chat with `chat_id` would put on the wire, as [`Runtime::prepare_chat_swipe`] accepts it.
    pub fn inspect_chat_swipe(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, _, _) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            (chat.clone(), config)
        };
        Adapter::new(self, &chat, &config)?
            .inspect_prompt(RequestType::CompletionSwipe, Some(turn_id))
    }

    /// The inspection of the prompt continuing the active message of the turn with `turn_id`
    /// in the open chat with `chat_id` would put on the wire, as
    /// [`Runtime::prepare_chat_continue`] accepts it.
    pub fn inspect_chat_continue(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            chat.check_continuable(&config, turn, message)?;
            (chat.clone(), config)
        };
        Adapter::new(self, &chat, &config)?.inspect_prompt(RequestType::CompletionContinue, None)
    }

    /// The itemization of the message with `message_id` in the open chat with `chat_id`, as
    /// [`context::read_message_itemization`] reads it from the chat's context store, its
    /// OpenRouter overhead priced by the runtime's calibration.
    pub fn read_message_itemization(&self, chat_id: &str, message_id: &str) -> Result<String> {
        let chat = self.with_chat(chat_id, |chat| chat.clone())?;
        let slugs = self.model_slugs();
        let estimator = Estimator {
            provider: &Recorded(self),
            vocabularies: &self.vocabularies,
            slugs: &slugs,
        };
        let store = self.store(chat_id);
        Ok(context::read_message_itemization(
            &store, &chat, message_id, &estimator,
        )?)
    }

    /// How much of its context the open chat with `chat_id` uses: the total tokens of the last
    /// prompt built for it, as the chat holds it, and its connection's context size. Nothing is
    /// read from disk.
    pub fn context_usage(&self, chat_id: &str) -> Result<ContextUsage> {
        let config = self.config();
        let (used, size) = self.with_chat(chat_id, |chat| {
            (chat.prompt_total, effective_context_size(chat, &config))
        })?;
        Ok(ContextUsage { used, size: size? })
    }

    /// The total tokens of the prompt `snapshot` froze, as its itemization totals it.
    pub(super) fn prompt_total(&self, snapshot: &Snapshot) -> i64 {
        let slugs = self.model_slugs();
        let estimator = Estimator {
            provider: &Recorded(self),
            vocabularies: &self.vocabularies,
            slugs: &slugs,
        };
        build_prompt_overview(snapshot, &estimator.build_prompt_estimate(snapshot)).total
    }

    /// The total of the prompt of the newest context record of a message of `chat` that reads
    /// back, by the time its prompt was built; none when none does.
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
