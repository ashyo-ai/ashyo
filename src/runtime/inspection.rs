use std::path::PathBuf;

use log::error;
use serde_json::Value;
use uuid::Uuid;

use crate::chat::{self, Chat, HumanMessage, Message, Role, Store, Timestamp, Turn};
use crate::config::Config;
use crate::context::{
    self, ContextMarker, Estimate, Estimator, Itemization, ItemizedPrompt, Overhead, ProviderCounts, RequestType,
    Snapshot, build_prompt_overview, decode_context_record, effective_context_size,
};
use crate::report::Chain;
use crate::view::ContextUsage;

use super::streaming::continuation;
use super::{Connection, Error, Result, Runtime, StreamEvent, typed};

#[derive(Debug, Clone, PartialEq)]
pub enum Previewed {
    Send(Option<Turn>),
    Sysgen(String),
    Swipe(Uuid),
    Continue(Uuid),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub prompt: ItemizedPrompt,
    pub previewed: Previewed,
}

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
        source_turn: Option<Uuid>,
    ) -> Result<ItemizedPrompt> {
        let parity = self.runtime.providers(|state| state.parity.clone());
        let estimator = Estimator { provider: self, vocabularies: &self.runtime.vocabularies };
        let records = self.runtime.chat_records(&chat.id)?;
        let planned = (&chat, draft, prompt);
        let generation = (request_type, source_turn);
        let snapshot =
            estimator.freeze_prompt_snapshot(planned, &self.config, &parity, generation, None, records.as_ref());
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

    pub fn inspect_chat_send(&self, chat_id: &str, content: &str) -> Result<Preview> {
        let (chat, config) = self.streamable_copy(chat_id)?;
        let content = typed(&chat, &config, content, Role::User)?;
        let draft = (!content.is_empty()).then(|| Turn {
            parent: chat.leaf(),
            ..Turn::new(Message::Human(HumanMessage::new(&chat, &config, content)))
        });
        let connection = Connection::new(self, &chat, &config)?;
        let prompt = connection.inspect_prompt((chat, draft.as_ref(), None), RequestType::Completion, None)?;
        Ok(Preview { prompt, previewed: Previewed::Send(draft) })
    }

    pub fn inspect_chat_sysgen(&self, chat_id: &str, prompt: &str) -> Result<Preview> {
        let (chat, config) = self.streamable_copy(chat_id)?;
        let connection = Connection::new(self, &chat, &config)?;
        let inspected = connection.inspect_prompt((chat, None, Some(prompt)), RequestType::Sysgen, None)?;
        Ok(Preview { prompt: inspected, previewed: Previewed::Sysgen(prompt.to_owned()) })
    }

    pub fn inspect_chat_swipe(&self, chat_id: &str, turn_id: Uuid) -> Result<Preview> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, _, _) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            (chat.clone(), config)
        };
        let connection = Connection::new(self, &chat, &config)?;
        let prompt = connection.inspect_prompt((chat, None, None), RequestType::CompletionSwipe, Some(turn_id))?;
        Ok(Preview { prompt, previewed: Previewed::Swipe(turn_id) })
    }

    pub fn inspect_chat_continue(&self, chat_id: &str, turn_id: Uuid) -> Result<Preview> {
        let (chat, config) = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
            chat.check_continuable(&config, turn, message)?;
            let continued = continuation(chat, turn.id, message.id())?;
            let mut chat = chat.clone();
            chat.put_message(turn_id, Message::Model(Box::new(continued)))?;
            (chat, config)
        };
        let connection = Connection::new(self, &chat, &config)?;
        let prompt = connection.inspect_prompt((chat, None, None), RequestType::CompletionContinue, None)?;
        Ok(Preview { prompt, previewed: Previewed::Continue(turn_id) })
    }

    pub fn read_message_itemization(&self, chat_id: &str, message_id: Uuid) -> Result<Itemization> {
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
        let records = path.map(|path| Store::new(path).records()).transpose()?.flatten();
        Ok(context::read_message_itemization(records.as_ref(), &chat, message_id, &estimator)?)
    }

    pub fn context_marker(&self, chat_id: &str) -> Option<Uuid> {
        let mut guard = self.lock();
        let shared = &mut *guard;
        let temporary = shared.is_temporary(chat_id);
        let chat = shared.open_chat(chat_id).filter(|chat| chat.unloaded.is_none())?;
        let reply = chat.latest_reply()?;
        let turn = match chat.context_marker {
            Some(ContextMarker::Read(read, turn)) if read == reply => turn,
            Some(ContextMarker::Reading(read)) if read == reply => None,
            _ => {
                let held = chat.prompt_snapshots.get(&reply).map(|snapshot| snapshot.history_start());
                let Some(turn) = held.or(temporary.then_some(None)) else {
                    chat.context_marker = Some(ContextMarker::Reading(reply));
                    let sources = chat.unsaved.origins(reply).collect();
                    let path = self.chat_path(shared, shared.registered_chats.get(chat_id)?);
                    drop(guard);
                    self.start_context_marker_read(chat_id, reply, path, sources);
                    return None;
                };
                chat.context_marker = Some(ContextMarker::Read(reply, turn));
                turn
            }
        };
        chat.standing_turn(turn?)
    }

    fn start_context_marker_read(&self, chat_id: &str, reply: Uuid, path: PathBuf, sources: Vec<Uuid>) {
        let read = move |_: &Runtime| -> Result<Option<Uuid>> {
            let Some(records) = Store::new(path).records()? else {
                return Ok(None);
            };
            for source in sources {
                if let Some(record) = records.record(source)? {
                    return Ok(context::read_history_start(&records, &record)?);
                }
            }
            Ok(None)
        };
        let chat_id = chat_id.to_owned();
        self.spawn_worker("context-marker", read, move |runtime, read| {
            let turn = match read {
                Some(Ok(turn)) => turn,
                Some(Err(failure)) => {
                    error!("Could not read the context marker of chat {chat_id}: {}", Chain(&failure));
                    None
                }
                None => None,
            };
            let mut shared = runtime.lock();
            let reading = Some(ContextMarker::Reading(reply));
            let Some(chat) = shared.open_chat(&chat_id).filter(|chat| chat.context_marker == reading) else {
                return;
            };
            chat.context_marker = Some(ContextMarker::Read(reply, turn));
            if turn.is_some() {
                shared.publish(StreamEvent::Refreshed { chat_id });
            }
        });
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

    pub(super) fn recorded_prompt_total(&self, chat: &Chat, store: &Store) -> Result<Option<i64>> {
        let Some(stored) = store.records()? else {
            return Ok(None);
        };
        let mut records: Vec<(Option<Timestamp>, i64, Value)> = (stored.records()?.into_iter())
            .map(|(id, record)| {
                (record.get("time_created").and_then(Value::as_str).and_then(Timestamp::parse), id, record)
            })
            .collect();
        records.sort_by_key(|(time, ..)| std::cmp::Reverse(*time));
        for (_, id, record) in records {
            if stored.referenced(id, &record)?
                && let Some(snapshot) = decode_context_record(&stored, chat, &record)?
            {
                return Ok(Some(self.prompt_total(&snapshot)));
            }
        }
        Ok(None)
    }
}
