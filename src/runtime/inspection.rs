use std::path::PathBuf;

use log::error;
use serde_json::Value;
use uuid::Uuid;

use crate::chat::{self, Chat, Message, Role, Store, Timestamp, Turn};
use crate::context::{
    self, ContextMarker, Estimate, Estimator, Itemization, ItemizedPrompt, Overhead, ProviderCounts, RequestType,
    Snapshot, build_prompt_overview, decode_context_record, effective_context_size,
};
use crate::report::Chain;
use crate::view::ContextUsage;

use super::streaming::continuation;
use super::{Connection, Error, Result, Runtime, StreamEvent, typed};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generate {
    Send(String),
    Sysgen(String),
    Swipe(Uuid),
    Continue(Uuid),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub prompt: ItemizedPrompt,
    pub draft: Option<Turn>,
}

struct Recorded<'a>(&'a Runtime);

impl ProviderCounts for Recorded<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        let adapter = snapshot.inputs.provider.adapter();
        adapter.estimate_overhead(self.0, snapshot)
    }
}

impl Runtime {
    pub fn inspect(&self, chat_id: &str, generate: &Generate) -> Result<Preview> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let (chat, draft, prompt, generation) = match *generate {
            Generate::Send(ref content) => {
                let chat = Runtime::streamable_chat(&mut shared, chat_id)?.clone();
                let content = typed(&chat, &config, content, Role::User)?;
                let draft = (!content.is_empty()).then(|| Turn {
                    parent: chat.leaf(),
                    ..Turn::with_source(Message::human(&chat, &config, content), &chat.source)
                });
                (chat, draft, None, (RequestType::Completion, None))
            }
            Generate::Sysgen(ref prompt) => {
                let chat = Runtime::streamable_chat(&mut shared, chat_id)?.clone();
                (chat, None, Some(prompt.as_str()), (RequestType::Sysgen, None))
            }
            Generate::Swipe(turn_id) => {
                let (chat, _, _) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
                (chat.clone(), None, None, (RequestType::CompletionSwipe, Some(turn_id)))
            }
            Generate::Continue(turn_id) => {
                let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
                chat.check_continuable(&config, turn, message)?;
                let continued = continuation(chat, turn.id, message.id)?;
                let mut chat = chat.clone();
                chat.put_message(turn_id, continued)?;
                (chat, None, None, (RequestType::CompletionContinue, None))
            }
        };
        drop(shared);
        let connection = Connection::new(self, &chat, &config)?;
        let parity = self.providers(|state| state.parity.clone());
        let estimator = Estimator { provider: &connection, vocabularies: &self.vocabularies };
        let records = self.chat_records(&chat.id)?;
        let planned = (&chat, draft.as_ref(), prompt);
        let snapshot = estimator.freeze_prompt_snapshot(planned, &config, &parity, generation, None, records.as_ref());
        let itemized = snapshot.map(|snapshot| ItemizedPrompt::new(&snapshot, &chat, draft.as_ref(), &estimator));
        drop(chat);
        connection.stamp_counted();
        Ok(Preview { prompt: itemized?, draft })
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
                Ok(Ok(turn)) => turn,
                Ok(Err(failure)) => {
                    error!("Could not read the context marker of chat {chat_id}: {}", Chain(&failure));
                    None
                }
                Err(_) => None,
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
