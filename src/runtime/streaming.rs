use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use log::{Level, debug, info, log, trace, warn};
use serde_json::json;
use uuid::Uuid;

use crate::chat::{self, Chat, HumanMessage, Message, ModelMessage, Role, Text, Timing, Turn};
use crate::config::{Kind, RegexTarget};
use crate::context::{Replan, RequestType, Snapshot, effective_context_size, ensure_chat_context_size};
use crate::prompt::{apply_context_formatting, trim_whitespace};
use crate::report::Chain;
use crate::rules::{self, Rules, chat_macros};
use crate::transport::{self, Request, Stop};
use crate::view::{ChatView, TurnView};

use super::generation::GenerationState;
use super::inspection::{Preview, Previewed};
use super::provider::{counted, stored_count};
use super::{Answer, Connection, Error, Result, Runtime, Shared, changed, typed, view_turn};

#[derive(Debug)]
pub enum StreamEvent {
    Start { chat_id: String, turn: TurnView },
    Append { chat_id: String, turn: TurnView },
    Update { chat_id: String, turn: TurnView },
    Delta { chat_id: String, turn_id: Uuid, content: String, reasoning: String, timing: Timing },
    Finished { chat_id: String, turn: TurnView },
    Stopped { chat_id: String, turn: TurnView },
    Discarded { chat_id: String, turn: Option<TurnView>, stopped: bool },
    Failed { chat_id: String, error: Error },
    Answered { request: u64, answer: Answer },
    Refused { request: u64, error: Error },
    Refreshed { chat_id: String },
    Notice { request: u64, text: String },
    RefreshFailed { chat_id: String, error: Error },
    Saved { chat_id: String },
    WriteFailed { chat_id: String, error: Error },
    Flushed { failures: Vec<String> },
    Rescanned,
    Opened { chat_id: String, view: Box<ChatView> },
    OpenFailed { chat_id: String, error: Error },
    Loaded { chat_id: String },
    LoadFailed { chat_id: String, error: Error },
    BranchesFailed { chat_id: String, error: Error },
}

#[derive(Debug, Clone, Copy)]
enum TurnEvent {
    Start,
    Append,
    Update,
}

impl Shared {
    fn publish_turn(&self, kind: TurnEvent, chat_id: &str, turn: TurnView) {
        trace!("Turn event {kind:?} in chat {chat_id}: turn {}", turn.id);
        let chat_id = chat_id.to_owned();
        self.publish(match kind {
            TurnEvent::Start => StreamEvent::Start { chat_id, turn },
            TurnEvent::Append => StreamEvent::Append { chat_id, turn },
            TurnEvent::Update => StreamEvent::Update { chat_id, turn },
        });
    }

    fn publish_restamped(&mut self, chat_id: &str, except: Uuid, stamped: &HashSet<Uuid>) {
        let Some(chat) = self.open_chat(chat_id).filter(|_| !stamped.is_empty()) else {
            return;
        };
        let mut turns: Vec<TurnView> = (stamped.iter().copied())
            .filter(|&turn| turn != except)
            .filter_map(|turn| chat.placed_turn(turn).map(|(turn, position)| TurnView::new(turn, position)))
            .collect();
        turns.sort_unstable_by_key(|turn| turn.index);
        for turn in turns {
            self.publish_turn(TurnEvent::Update, chat_id, turn);
        }
    }

    fn publish_failure(&mut self, chat_id: String, error: Error) {
        let stopped = (self.generation_stops.get(&chat_id)).is_some_and(|stop| stop.load(Ordering::SeqCst));
        let event = if stopped {
            info!("Generation in chat {chat_id} discarded: stopped before it streamed; {}", Chain(&error));
            StreamEvent::Discarded { chat_id: chat_id.clone(), turn: None, stopped: true }
        } else {
            log_failure(&chat_id, &error);
            StreamEvent::Failed { chat_id: chat_id.clone(), error }
        };
        Runtime::end_generation(self, &chat_id);
        self.publish(event);
    }
}

fn stream_into(
    chat: &mut Chat,
    turn: Uuid,
    message: &mut ModelMessage,
    chunk: &(String, String),
) -> Result<Option<TurnView>> {
    let (copy, live) = chat.find_message_mut(turn, message.id)?;
    if live.id() == message.id {
        *live = Message::Model(Box::new(message.clone()));
        return Ok(None);
    }
    message.id = live.id();
    chat.hold(copy)?;
    let mut before = message.clone();
    if let Some(kept) = before.content.strip_suffix(chunk.0.as_str()) {
        before.content = Arc::new(Text::from(kept));
    }
    if let Some(kept) = before.reasoning.strip_suffix(chunk.1.as_str()) {
        before.reasoning = Arc::new(Text::from(kept));
    }
    let shown = start_view(chat, &Target::Continue(copy), &before)?;
    *chat.find_message_mut(copy, message.id)?.1 = Message::Model(Box::new(message.clone()));
    Ok(Some(TurnView { was: Some(turn), ..shown }))
}

fn start_view(chat: &Chat, target: &Target, message: &ModelMessage) -> Result<TurnView> {
    let generated = Message::Model(Box::new(message.clone()));
    let (mut turn, index) = match target {
        Target::New(turn) => (Turn::clone(turn), chat.index_under(turn.parent)),
        Target::Swipe(id) | Target::Continue(id) => (Turn::clone(chat.find_turn(*id)?), chat.turn_position(*id)?),
    };
    match target {
        Target::Swipe(_) => turn.append_item(generated),
        Target::New(_) | Target::Continue(_) => {
            if let Some(live) = (turn.alternates.iter_mut()).find(|m| m.id() == message.id) {
                *live = generated;
            }
        }
    }
    Ok(TurnView::new(&Arc::new(turn), index))
}

struct Prompt(String);

impl fmt::Debug for Prompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

#[derive(Debug)]
enum Intent {
    Send { sent: Option<Uuid> },
    Sysgen { prompt: Prompt },
    Swipe { turn_id: Uuid, message_id: Uuid },
    Continue { turn_id: Uuid, message_id: Uuid },
}

#[derive(Debug)]
pub struct Generation {
    chat_id: String,
    intent: Intent,
    frozen: Option<Box<Snapshot>>,
}

enum Target {
    New(Box<Turn>),
    Swipe(Uuid),
    Continue(Uuid),
}

impl Target {
    fn turn_id(&self) -> Uuid {
        match self {
            Target::New(turn) => turn.id,
            Target::Swipe(id) | Target::Continue(id) => *id,
        }
    }
}

struct Prepared<'a> {
    connection: Connection<'a>,
    request: Arc<Request>,
    snapshot: Snapshot,
    state: GenerationState,
    replan: (Option<Uuid>, Option<String>),
}

pub(super) fn continuation(chat: &Chat, turn_id: Uuid, message_id: Uuid) -> Result<ModelMessage> {
    match chat.turn_message(turn_id, message_id)? {
        Message::Model(message) => {
            let content = Arc::new(Text::from(trim_whitespace(&message.content)));
            Ok(ModelMessage { content, ..ModelMessage::clone(message) })
        }
        Message::Human(_) => Err(chat::Error::MessageNotFound.into()),
    }
}

impl Runtime {
    pub fn stream_events(&self) -> Receiver<StreamEvent> {
        let (sender, receiver) = mpsc::channel();
        self.lock().stream_events = Some(sender);
        receiver
    }

    pub(super) fn streamable_chat<'a>(shared: &'a mut Shared, chat_id: &str) -> Result<&'a mut Chat> {
        let config = &shared.config;
        let chat = match &mut shared.temporary_chat {
            Some(chat) if chat.id == chat_id => chat,
            _ => shared.registered_chats.get_mut(chat_id).ok_or(Error::ChatNotLoaded)?,
        };
        chat.check_streamable()?;
        chat.provider(config).ok_or(chat::Error::NoProvider)?;
        Ok(chat)
    }

    pub fn prepare_chat_send(&self, chat_id: &str, content: &str) -> Result<Generation> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = Runtime::streamable_chat(&mut shared, chat_id)?;
        let content = typed(chat, &config, content, Role::User)?;
        let draft = (!content.is_empty()).then(|| Turn::new(Message::Human(HumanMessage::new(chat, &config, content))));
        Runtime::send_draft(&mut shared, chat_id, draft)
    }

    fn send_draft(shared: &mut Shared, chat_id: &str, draft: Option<Turn>) -> Result<Generation> {
        let chat = Runtime::streamable_chat(shared, chat_id)?;
        let sent = match draft {
            Some(turn) => {
                let (id, turn_id) = (turn.alternates[0].id(), turn.id);
                chat.register_turn(turn);
                let turn = view_turn(chat, turn_id)?;
                shared.publish_turn(TurnEvent::Append, chat_id, turn);
                Some(id)
            }
            None => None,
        };
        Runtime::claim_generation(shared, chat_id, Intent::Send { sent })
    }

    pub fn prepare_chat_sysgen(&self, chat_id: &str, prompt: &str) -> Result<Generation> {
        let mut shared = self.lock();
        Runtime::streamable_chat(&mut shared, chat_id)?;
        Runtime::claim_generation(&mut shared, chat_id, Intent::Sysgen { prompt: Prompt(prompt.to_owned()) })
    }

    pub fn prepare_preview(&self, chat_id: &str, preview: Preview) -> Result<Generation> {
        let mut generation = match preview.previewed {
            Previewed::Send(draft) => Runtime::send_draft(&mut self.lock(), chat_id, draft),
            Previewed::Sysgen(prompt) => self.prepare_chat_sysgen(chat_id, &prompt),
            Previewed::Swipe(turn_id) => self.prepare_chat_swipe(chat_id, turn_id),
            Previewed::Continue(turn_id) => self.prepare_chat_continue(chat_id, turn_id),
        }?;
        generation.frozen = Some(Box::new(preview.prompt.snapshot));
        Ok(generation)
    }

    fn claim_generation(shared: &mut Shared, chat_id: &str, intent: Intent) -> Result<Generation> {
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.streaming = true;
        shared.generation_stops.insert(chat_id.to_owned(), Arc::new(AtomicBool::new(false)));
        Ok(Generation { chat_id: chat_id.to_owned(), intent, frozen: None })
    }

    fn end_generation(shared: &mut Shared, chat_id: &str) {
        shared.generation_stops.remove(chat_id);
        if let Some(chat) = shared.open_chat(chat_id) {
            chat.streaming = false;
            chat.active_request = None;
            chat.release();
        }
    }

    pub(super) fn active_message<'a>(
        shared: &'a mut Shared,
        chat_id: &str,
        turn_id: Uuid,
    ) -> Result<(&'a Chat, &'a Turn, &'a Message)> {
        let chat = Runtime::streamable_chat(shared, chat_id)?;
        let chat = &*chat;
        let turn = chat.find_turn(turn_id)?;
        let message = turn.active().ok_or(chat::Error::MessageNotFound)?;
        Ok((chat, turn, message))
    }

    pub fn prepare_chat_swipe(&self, chat_id: &str, turn_id: Uuid) -> Result<Generation> {
        let mut shared = self.lock();
        let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
        chat.check_owning(turn.id)?;
        chat.check_swipe_room(turn.id)?;
        let intent = Intent::Swipe { turn_id: turn.id, message_id: message.id() };
        Runtime::claim_generation(&mut shared, chat_id, intent)
    }

    pub fn prepare_chat_continue(&self, chat_id: &str, turn_id: Uuid) -> Result<Generation> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
        chat.check_continuable(&config, turn, message)?;
        chat.check_owning(turn.id)?;
        let turn_id = turn.id;
        let intent = Intent::Continue { turn_id, message_id: message.id() };
        shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?.hold(turn_id)?;
        Runtime::claim_generation(&mut shared, chat_id, intent)
    }

    pub fn start_stream(&self, generation: Generation) {
        self.spawn_stream(generation, Runtime::stream);
    }

    pub(super) fn spawn_stream(
        &self,
        generation: Generation,
        stream: impl FnOnce(&Runtime, Generation) + Send + 'static,
    ) {
        let chat_id = generation.chat_id.clone();
        let mut shared = self.lock();
        let stop = shared.generation_stops.get(&chat_id).cloned();
        let previous = shared.generation_threads.remove(&chat_id);
        let work = move |runtime: &Runtime| {
            if let Some(previous) = previous {
                let _ = previous.join();
            }
            stream(runtime, generation);
        };
        let ended = chat_id.clone();
        let done = move |runtime: &Runtime, streamed: Option<()>| {
            let mut shared = runtime.lock();
            let this = thread::current().id();
            shared.generation_threads.retain(|_, stream| stream.thread().id() != this);
            let own = |current: &Arc<AtomicBool>| stop.as_ref().is_some_and(|stop| Arc::ptr_eq(current, stop));
            if streamed.is_none() && shared.generation_stops.get(&ended).is_some_and(own) {
                shared.publish_failure(ended, Error::Panicked("stream"));
            }
        };
        let streaming = self.spawn_worker("stream", work, done);
        shared.generation_threads.insert(chat_id, streaming);
    }

    pub fn stream(&self, generation: Generation) {
        match self.connection(&generation.chat_id) {
            Ok(connection) => connection.stream(generation),
            Err(error) => self.lock().publish_failure(generation.chat_id, error),
        }
    }

    pub fn cancel_streaming(&self, chat_id: &str) -> Result<bool> {
        let mut shared = self.lock();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        if !chat.streaming {
            return Err(Error::NotStreaming);
        }
        let requested = chat.active_request.is_some();
        if let Some(stop) = shared.generation_stops.get(chat_id) {
            stop.store(true, Ordering::SeqCst);
        }
        Ok(requested)
    }

    pub fn stop_streaming(&self, chat_id: &str) -> Result<()> {
        if self.cancel_streaming(chat_id)? {
            self.start_abort(&self.connection(chat_id)?);
        }
        Ok(())
    }

    fn publish_delta(&self, chat_id: &str, target: &mut Target, message: &mut ModelMessage, chunk: (String, String)) {
        let mut shared = self.lock();
        if let Target::Continue(turn) = target {
            let copied =
                (shared.open_chat(chat_id)).and_then(|chat| stream_into(chat, *turn, message, &chunk).ok().flatten());
            if let Some(copy) = copied {
                *turn = copy.id;
                shared.publish_turn(TurnEvent::Start, chat_id, copy);
            }
        }
        shared.publish(StreamEvent::Delta {
            chat_id: chat_id.to_owned(),
            turn_id: target.turn_id(),
            content: chunk.0,
            reasoning: chunk.1,
            timing: message.timing,
        });
    }

    fn keep_message(
        &self,
        shared: &mut Shared,
        chat_id: &str,
        target: Target,
        mut message: ModelMessage,
        stopped: bool,
        snapshot: &Snapshot,
    ) -> Result<StreamEvent> {
        let (chat_id, turn_id) = (chat_id.to_owned(), target.turn_id());
        let nothing = match target {
            Target::Continue(_) => shared.open_chat(&chat_id).is_some_and(|chat| chat.untouched(turn_id, message.id)),
            Target::New(_) | Target::Swipe(_) => message.content.is_empty() && message.reasoning.is_empty(),
        };
        if nothing {
            let turn = match target {
                Target::New(_) => None,
                Target::Swipe(_) | Target::Continue(_) => {
                    shared.open_chat(&chat_id).and_then(|chat| view_turn(chat, turn_id).ok())
                }
            };
            return Ok(StreamEvent::Discarded { chat_id, turn, stopped });
        }
        if stopped {
            message.finish_reason = Some("stop".to_owned());
        }
        let message_id = message.id;
        let chat = shared.open_chat(&chat_id).ok_or(Error::ChatNotLoaded)?;
        let owned = match target {
            Target::New(mut turn) => {
                turn.alternates[0] = Message::Model(Box::new(message));
                chat.register_reply(*turn);
                None
            }
            Target::Swipe(_) => {
                let append = |chat: &mut Chat| chat.append_message(turn_id, Message::Model(Box::new(message)));
                Some(changed(chat, turn_id, append)?.1)
            }
            Target::Continue(_) => {
                chat.change_message(turn_id, message_id, |live| {
                    message.mark_modified();
                    message.moved = false;
                    *live = Message::Model(Box::new(message));
                })?;
                None
            }
        };
        let chat = shared.open_chat(&chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.keep_snapshot(message_id, snapshot.clone());
        let turn = match owned {
            Some(owned) => owned,
            None => view_turn(chat, turn_id)?,
        };
        Ok(if stopped { StreamEvent::Stopped { chat_id, turn } } else { StreamEvent::Finished { chat_id, turn } })
    }
}

fn log_failure(chat_id: &str, error: &Error) {
    let level = if error.is_refusal() { Level::Info } else { Level::Error };
    log!(level, "Generation in chat {chat_id} failed: {}", Chain(error));
}

impl<'a> Connection<'a> {
    pub fn stream(mut self, generation: Generation) {
        let Generation { chat_id, intent, frozen } = generation;
        info!("Generation started in chat {chat_id} through {}: {intent:?}", self.key.label());
        let generation_stop = self.runtime.lock().generation_stops.get(&chat_id).cloned();
        self.stop = Stop::with_runtime(generation_stop, &self.runtime.stopped);
        if let Err(error) = self.start(&chat_id, intent, frozen) {
            self.runtime.lock().publish_failure(chat_id, error);
        }
    }

    fn start(&self, chat_id: &str, intent: Intent, frozen: Option<Box<Snapshot>>) -> Result<()> {
        match intent {
            Intent::Send { sent } => {
                if let Some(message_id) = sent {
                    self.count_sent_message(chat_id, message_id);
                }
                self.stream_reply(chat_id, (RequestType::Completion, None), Role::Assistant, frozen)?;
            }
            Intent::Sysgen { prompt } => {
                self.stream_reply(chat_id, (RequestType::Sysgen, Some(&prompt.0)), Role::System, frozen)?
            }
            Intent::Swipe { turn_id, message_id } => {
                let (role, swipeable) = self.swiped(chat_id, turn_id, message_id)?;
                if !swipeable {
                    info!("Generation in chat {chat_id} finished at once: turn {turn_id} is not the tail");
                    let mut shared = self.runtime.lock();
                    let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
                    let turn = view_turn(chat, turn_id)?;
                    Runtime::end_generation(&mut shared, chat_id);
                    shared.publish(StreamEvent::Finished { chat_id: chat_id.to_owned(), turn });
                    return Ok(());
                }
                let planned = (RequestType::CompletionSwipe, Some(turn_id), None);
                let prepared = self.prepare_stream_message(chat_id, planned, None, frozen)?;
                let message = ModelMessage::with_role(&prepared.connection.chat, &prepared.connection.config, role);
                self.stream_message(chat_id, prepared, message, Target::Swipe(turn_id));
            }
            Intent::Continue { turn_id, message_id } => {
                let message = self.runtime.with_chat(chat_id, |chat| continuation(chat, turn_id, message_id))??;
                let planned = (RequestType::CompletionContinue, None, None);
                let continued = Some((turn_id, &message));
                let mut prepared = self.prepare_stream_message(chat_id, planned, continued, frozen)?;
                prepared.state.seed(&message);
                self.stream_message(chat_id, prepared, message, Target::Continue(turn_id));
            }
        }
        Ok(())
    }

    fn stream_reply(
        &self,
        chat_id: &str,
        (request_type, prompt): (RequestType, Option<&str>),
        role: Role,
        frozen: Option<Box<Snapshot>>,
    ) -> Result<()> {
        let prepared = self.prepare_stream_message(chat_id, (request_type, None, prompt), None, frozen)?;
        let message = ModelMessage::with_role(&prepared.connection.chat, &prepared.connection.config, role);
        let mut turn = Turn::new(Message::Model(Box::new(message.clone())));
        turn.parent = prepared.connection.chat.leaf();
        self.stream_message(chat_id, prepared, message, Target::New(Box::new(turn)));
        Ok(())
    }

    fn live_chat(&self, chat_id: &str) -> Result<Chat> {
        self.runtime.with_chat(chat_id, |chat| chat.clone())
    }

    fn reconnected(&self, chat: &Chat) -> Result<Connection<'a>> {
        let mut connection = Connection::new(self.runtime, chat, &self.config)?;
        connection.stop = self.stop.clone();
        Ok(connection)
    }

    fn refreshed(&self, chat_id: &str) -> Result<(Chat, Connection<'a>)> {
        let chat = self.live_chat(chat_id)?;
        let connection = self.reconnected(&chat)?;
        Ok((chat, connection))
    }

    fn count_sent_message(&self, chat_id: &str, message_id: Uuid) {
        let content = self
            .runtime
            .with_chat(chat_id, |chat| chat.find_message(message_id).map(|message| Arc::clone(message.text())).ok());
        let Ok(Some(content)) = content else {
            return;
        };
        let Some(count) = self.adapter().count_content_tokens(self, &content) else {
            return;
        };
        let hash = content.hash();
        let runtime = self.runtime;
        if !runtime.stamp_content_tokens(chat_id, message_id, stored_count(count), hash) {
            return;
        }
        let mut shared = runtime.lock();
        let turn = shared.open_chat(chat_id).and_then(|chat| {
            let turn = chat.message_turn(message_id).ok()?;
            view_turn(chat, turn.id).ok()
        });
        if let Some(turn) = turn {
            shared.publish_turn(TurnEvent::Update, chat_id, turn);
        }
    }

    fn swiped(&self, chat_id: &str, turn_id: Uuid, message_id: Uuid) -> Result<(Role, bool)> {
        self.runtime.with_chat(chat_id, |chat| {
            let tail = chat.tail_turn().map(|turn| turn.id);
            let role = chat.turn_message(turn_id, message_id)?.role();
            let active = chat.find_turn(turn_id)?.active().is_some_and(|m| m.id() == message_id);
            Ok((role, active && tail == Some(turn_id)))
        })?
    }

    fn ensure_context_size(&self, chat_id: &str) -> Result<()> {
        let connection = self.reconnected(&self.live_chat(chat_id)?)?;
        let config = &self.config;
        if effective_context_size(&connection.chat, config)?.is_some() {
            return Ok(());
        }
        let mut chat = connection.chat.clone();
        ensure_chat_context_size(&mut chat, config, &connection)?;
        let size = effective_context_size(&chat, config)?;
        let mut shared = self.runtime.lock();
        let live = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        live.set_setting(config, Kind::Connection, "context_size", &json!(size))?;
        shared.revise();
        Ok(())
    }

    fn ensure_model_provider_names(&self) {
        let listed = self
            .chat
            .setting(&self.config, Kind::Connection, "model_providers")
            .ok()
            .and_then(|setting| setting.value.as_array().map(|items| !items.is_empty()));
        if listed != Some(true) || !self.runtime.model_provider_names_missing() {
            return;
        }
        let provider = self.config.provider(self.key);
        let fetched = self.runtime.fetch_model_provider_list(provider, &self.stop);
        if let Some(Some(providers)) = super::provider::learned(fetched, "Fetching the model providers") {
            self.runtime.record_model_provider_names(&providers);
        }
    }

    fn prepare_stream_message(
        &self,
        chat_id: &str,
        (request_type, source_turn, prompt): (RequestType, Option<Uuid>, Option<&str>),
        continued: Option<(Uuid, &ModelMessage)>,
        frozen: Option<Box<Snapshot>>,
    ) -> Result<Prepared<'a>> {
        self.adapter().headers(self)?;
        self.request_url()?;
        self.ensure_context_size(chat_id)?;
        let (mut chat, connection) = self.refreshed(chat_id)?;
        if let Some((turn, message)) = continued {
            chat.put_message(turn, Message::Model(Box::new(message.clone())))?;
        }
        connection.ensure_model_provider_names();
        let built = match frozen {
            Some(snapshot) if snapshot.budget.is_some() => connection.encode_snapshot(*snapshot),
            frozen => {
                if frozen.is_some() {
                    debug!("The preview of chat {chat_id} was frozen without a context size; planning it again");
                }
                let replan = frozen.as_deref().map(Replan::Unbudgeted);
                connection.build_provider_request(&chat, request_type, source_turn, prompt, replan)
            }
        };
        drop(chat);
        connection.stamp_counted();
        let (request, snapshot) = built?;
        let state = GenerationState::new(&connection.chat, &connection.config)?;
        let request = Arc::new(Request { stop: connection.stop.clone(), ..request });
        let mut shared = self.runtime.lock();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.active_request = Some(Arc::clone(&request));
        drop(shared);
        let replan = (source_turn, prompt.map(str::to_owned));
        Ok(Prepared { connection, request, snapshot, state, replan })
    }

    fn stream_message(&self, chat_id: &str, prepared: Prepared<'a>, mut message: ModelMessage, mut target: Target) {
        let Prepared { connection, mut request, mut snapshot, mut state, replan } = prepared;
        let generated = connection.generate(
            chat_id,
            &mut target,
            (replan.0, replan.1.as_deref()),
            (&mut request, &mut snapshot, &mut state),
            &mut message,
        );
        let summary = format!(
            "{} prompt items; {} completion, {} reasoning, and {} content tokens; {:.3} s of \
             content and {:.3} s of reasoning",
            snapshot.plan.selected.len(),
            message.completion_tokens,
            message.reasoning_tokens,
            message.content_tokens.map_or_else(|| "uncounted".to_owned(), |tokens| tokens.to_string()),
            message.timing.content_duration,
            message.timing.reasoning_duration,
        );
        let generated = generated.or_else(|error| {
            if !request.stop_requested() {
                return Err(error);
            }
            debug!("Generation in chat {chat_id} was stopped before its call answered: {}", Chain(&error));
            Ok(())
        });
        let runtime = self.runtime;
        let total = generated.is_ok().then(|| runtime.prompt_total(&snapshot));
        let mut shared = runtime.lock();
        if request.stop_requested() && shared.open_chat(chat_id).is_none() {
            info!("Generation in chat {chat_id} stopped: the chat was deleted; {summary}");
            shared.publish(StreamEvent::Discarded { chat_id: chat_id.to_owned(), turn: None, stopped: true });
            return;
        }
        let stopped = request.stop_requested() && !state.ended();
        let event = generated
            .and_then(|()| runtime.keep_message(&mut shared, chat_id, target, message, stopped, &snapshot))
            .unwrap_or_else(|error| StreamEvent::Failed { chat_id: chat_id.to_owned(), error });
        match &event {
            StreamEvent::Finished { turn, .. } => {
                let turn_id = &turn.id;
                info!("Generation in chat {chat_id} finished into turn {turn_id}: {summary}");
            }
            StreamEvent::Stopped { turn, .. } => {
                let turn_id = &turn.id;
                info!("Generation in chat {chat_id} stopped into turn {turn_id}: {summary}");
            }
            StreamEvent::Discarded { .. } => {
                info!("Generation in chat {chat_id} discarded: nothing came back; {summary}");
            }
            StreamEvent::Failed { error, .. } => log_failure(chat_id, error),
            StreamEvent::Start { .. }
            | StreamEvent::Append { .. }
            | StreamEvent::Update { .. }
            | StreamEvent::Delta { .. }
            | StreamEvent::Answered { .. }
            | StreamEvent::Refused { .. }
            | StreamEvent::Refreshed { .. }
            | StreamEvent::Notice { .. }
            | StreamEvent::RefreshFailed { .. }
            | StreamEvent::Saved { .. }
            | StreamEvent::WriteFailed { .. }
            | StreamEvent::Flushed { .. }
            | StreamEvent::Rescanned
            | StreamEvent::Opened { .. }
            | StreamEvent::OpenFailed { .. }
            | StreamEvent::Loaded { .. }
            | StreamEvent::LoadFailed { .. }
            | StreamEvent::BranchesFailed { .. } => {}
        }
        Runtime::end_generation(&mut shared, chat_id);
        if let Some(chat) = shared.open_chat(chat_id)
            && matches!(event, StreamEvent::Finished { .. } | StreamEvent::Stopped { .. })
        {
            chat.prompt_total = total;
        }
        shared.publish(event);
    }

    fn generate(
        mut self,
        chat_id: &str,
        target: &mut Target,
        replan: (Option<Uuid>, Option<&str>),
        (request, snapshot, state): (&mut Arc<Request>, &mut Snapshot, &mut GenerationState),
        message: &mut ModelMessage,
    ) -> Result<()> {
        let kept = match target {
            Target::Continue(_) => (message.content.len(), message.reasoning.len()),
            Target::New(_) | Target::Swipe(_) => (0, 0),
        };
        message.provider = Some(self.key.label().into());
        if let Some(model) = self.adapter().provider_model(&self)? {
            message.model = Some(model.into());
        }
        self.stop = Stop::with_runtime(None, &self.runtime.stopped);
        {
            let mut shared = self.runtime.lock();
            let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
            let turn = start_view(chat, target, message)?;
            shared.publish_turn(TurnEvent::Start, chat_id, turn);
            shared.publish_restamped(chat_id, target.turn_id(), &self.stamped());
        }
        let mut streamed = self.stream_phase(chat_id, target, request, snapshot, state, message);
        while let Err(error) = streamed {
            if request.stop_requested() {
                debug!("The stopped stream of chat {chat_id} ended in an error: {}", Chain(&error));
                break;
            }
            let (mut chat, connection) = self.refreshed(chat_id)?;
            if let Target::Continue(turn) = target {
                chat.put_message(*turn, Message::Model(Box::new(message.clone())))?;
            }
            let recovered = connection.recover(&chat, &error, snapshot, replan);
            drop(chat);
            connection.stamp_counted();
            let Some((retry, retry_snapshot)) = recovered? else {
                return Err(error.into());
            };
            if retry_snapshot.overflow_retry.is_some() {
                warn!(
                    "The prompt of chat {chat_id} overflowed; retrying once within one margin \
                     less: {}",
                    Chain(&error)
                );
            } else {
                warn!(
                    "The request of chat {chat_id} was refused; sending it once more with fresh \
                     headers: {}",
                    Chain(&error)
                );
            }
            *state = GenerationState::new(&connection.chat, &connection.config)?;
            if let Target::Continue(_) = target {
                state.seed(message);
            }
            *request = Arc::new(Request { stop: request.stop.clone(), ..retry });
            *snapshot = retry_snapshot;
            let mut shared = self.runtime.lock();
            if let Some(chat) = shared.open_chat(chat_id) {
                chat.active_request = Some(Arc::clone(request));
            }
            shared.publish_restamped(chat_id, target.turn_id(), &connection.stamped());
            drop(shared);
            streamed = self.stream_phase(chat_id, target, request, snapshot, state, message);
        }
        state.finish(message);
        let finalized = (self.adapter()).finalize(&self, message, state.reasoning_tokens_base, snapshot);
        if request.stop_requested() {
            counted(finalized, "Counting the stopped reply");
        } else {
            finalized?;
        }
        let template = self.chat.context_template(&self.config)?;
        let rules = Rules::of(&self.chat.state, &self.config)?;
        let content = match rules::target(message.role).filter(|_| !rules.is_empty()) {
            Some(said) => {
                let macros = chat_macros(&self.chat, &self.config);
                if let Cow::Owned(reasoning) = rules.added(&message.reasoning, kept.1, RegexTarget::Reasoning, &macros)
                {
                    message.reasoning = Arc::new(Text::new(reasoning));
                }
                rules.added(&message.content, kept.0, said, &macros)
            }
            None => Cow::Borrowed(message.content.as_str()),
        };
        let content = apply_context_formatting(template, &content, true);
        message.content = Arc::new(Text::new(content));
        message.content_tokens = (self.adapter()).count_content_tokens(&self, &message.content).map(stored_count);
        if message.content_tokens.is_some() || message.completion_tokens > 0 {
            message.content_hash = Some(message.content.hash());
        }
        if message.reasoning_tokens > 0 {
            message.reasoning_hash = Some(message.reasoning.hash());
        }
        Ok(())
    }

    fn stream_phase(
        &self,
        chat_id: &str,
        target: &mut Target,
        request: &Request,
        snapshot: &mut Snapshot,
        state: &mut GenerationState,
        message: &mut ModelMessage,
    ) -> transport::Result<()> {
        let runtime = self.runtime;
        runtime.run_request_stream(request, |delta| {
            if let Some(text) = state.apply_delta(message, snapshot, delta) {
                runtime.publish_delta(chat_id, target, message, text);
            }
            if state.ended() && !request.stop_requested() {
                info!("Generation in chat {chat_id} reached a line where the persona speaks; the reply ends there");
                request.cancel();
                runtime.start_abort(self);
            }
        })?;
        if let Some(text) = state.flush(message, snapshot) {
            runtime.publish_delta(chat_id, target, message, text);
        }
        Ok(())
    }
}
