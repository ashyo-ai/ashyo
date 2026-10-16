use std::path::Path;

use serde_json::Value;

use crate::chat::{self, Chat, Database, HumanMessage, Message, Timestamp, Turn};
use crate::config::Config;
use crate::context::{
    self, Estimate, Estimator, Itemization, ItemizedPrompt, Overhead, ProviderCounts, RequestType, Snapshot,
    build_prompt_overview, decode_context_record, effective_context_size,
};
use crate::prompt::apply_context_formatting;
use crate::view::ContextUsage;

use super::{Connection, Error, Result, Runtime};

struct Recorded<'a>(&'a Runtime);

impl ProviderCounts for Recorded<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        let adapter = snapshot.inputs.provider.adapter();
        adapter.estimate_overhead(self.0, snapshot)
    }
}

impl Connection<'_> {
    fn inspect_prompt(
        &self,
        (chat, draft, prompt): (Chat, Option<&Turn>, Option<&str>),
        request_type: RequestType,
        source_turn: Option<&str>,
    ) -> Result<ItemizedPrompt> {
        let parity = self.runtime.providers(|state| state.parity.clone());
        let estimator = Estimator { provider: self, vocabularies: &self.runtime.vocabularies };
        let planned = (&chat, draft, prompt);
        let snapshot =
            estimator.freeze_prompt_snapshot(planned, &self.config, &parity, request_type, source_turn, false);
        let itemized = snapshot.map(|snapshot| ItemizedPrompt::new(&snapshot, &chat, draft, &estimator));
        drop(chat);
        self.stamp_counted();
        Ok(itemized?)
    }
}

impl Runtime {
    fn streamable_copy(&self, chat_id: &str) -> Result<(Chat, Config)> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        Ok((Runtime::streamable_chat(&mut shared, chat_id)?.clone(), config))
    }

    pub fn inspect_chat_send(&self, chat_id: &str, content: &str) -> Result<ItemizedPrompt> {
        let (chat, config) = self.streamable_copy(chat_id)?;
        let content = apply_context_formatting(chat.context_template(&config)?, content, false);
        let draft = (!content.is_empty()).then(|| Turn {
            parent: chat.leaf().map(str::to_owned),
            ..Turn::new(Message::Human(HumanMessage::new(&chat, &config, content)))
        });
        let connection = Connection::new(self, &chat, &config)?;
        connection.inspect_prompt((chat, draft.as_ref(), None), RequestType::Completion, None)
    }

    pub fn inspect_chat_sysgen(&self, chat_id: &str, prompt: &str) -> Result<ItemizedPrompt> {
        let (chat, config) = self.streamable_copy(chat_id)?;
        Connection::new(self, &chat, &config)?.inspect_prompt((chat, None, Some(prompt)), RequestType::Sysgen, None)
    }

    pub fn inspect_chat_swipe(&self, chat_id: &str, turn_id: &str) -> Result<ItemizedPrompt> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, _, _) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            (chat.clone(), config)
        };
        let connection = Connection::new(self, &chat, &config)?;
        connection.inspect_prompt((chat, None, None), RequestType::CompletionSwipe, Some(turn_id))
    }

    pub fn inspect_chat_continue(&self, chat_id: &str, turn_id: &str) -> Result<ItemizedPrompt> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            chat.check_continuable(&config, turn, message)?;
            (chat.clone(), config)
        };
        Connection::new(self, &chat, &config)?.inspect_prompt((chat, None, None), RequestType::CompletionContinue, None)
    }

    pub fn read_message_itemization(&self, chat_id: &str, message_id: &str) -> Result<Itemization> {
        let (chat, path) = {
            let mut shared = self.lock();
            let temporary = shared.is_temporary(chat_id);
            let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
            if chat.unloaded.is_some() {
                return Err(chat::Error::StillLoading.into());
            }
            let chat = chat.clone();
            let path = (!temporary).then(|| self.chat_path(&shared, &chat));
            (chat, path)
        };
        let estimator = Estimator { provider: &Recorded(self), vocabularies: &self.vocabularies };
        let database = path.map(|path| Database::open(&path)).transpose()?.flatten();
        Ok(context::read_message_itemization(database.as_ref(), &chat, message_id, &estimator)?)
    }

    pub fn context_usage(&self, chat_id: &str) -> Result<ContextUsage> {
        let config = self.config();
        let (used, size) =
            self.with_chat(chat_id, |chat| (chat.prompt_total, effective_context_size(chat, &config)))?;
        Ok(ContextUsage { used, size: size? })
    }

    pub(super) fn prompt_total(&self, snapshot: &Snapshot) -> i64 {
        let estimator = Estimator { provider: &Recorded(self), vocabularies: &self.vocabularies };
        build_prompt_overview(snapshot, &estimator.build_prompt_estimate(snapshot)).total
    }

    pub(super) fn recorded_prompt_total(&self, chat: &Chat, path: &Path) -> Result<Option<i64>> {
        let Some(database) = Database::open(path)? else {
            return Ok(None);
        };
        let mut records: Vec<(Option<Timestamp>, i64, Value)> = (database.records()?.into_iter())
            .map(|(id, record)| {
                (record.get("time_created").and_then(Value::as_str).and_then(Timestamp::parse), id, record)
            })
            .collect();
        records.sort_by_key(|(time, ..)| std::cmp::Reverse(*time));
        for (_, id, record) in records {
            if database.referenced(id, &record)?
                && let Some(snapshot) = decode_context_record(&database, chat, &record)?
            {
                return Ok(Some(self.prompt_total(&snapshot)));
            }
        }
        Ok(None)
    }
}
