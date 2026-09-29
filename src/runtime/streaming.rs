
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use log::{error, info, trace, warn};
use serde::{Serialize, Serializer};
use serde_json::json;

use crate::chat::{self, Chat, HumanMessage, Message, ModelMessage, Role, Timestamp, Turn};
use crate::config::Kind;
use crate::context::{
    RequestType, Snapshot, effective_context_size, ensure_chat_context_size, hash_context_content,
};
use crate::prompt::{apply_context_formatting, trim_whitespace};
use crate::report::Chain;
use crate::transport::{self, Request};
use crate::view::TurnView;

use super::generation::GenerationState;
use super::provider::stored_count;
use super::{Adapter, Answer, Error, Result, Runtime, Shared, view_turn};

/// What a frontend follows a generation by: the turns it touches and the text it adds, so a
/// frontend that read the chat once patches it from these and never reads it again; and what
/// answers the provider requests the runtime ran off their caller's thread. Each is
/// sent once the chat has been updated under the runtime's lock. A send goes `Append`, `Update`
/// once its message is counted, `Start`, an `Update` per earlier turn recounted while its prompt
/// was estimated, the deltas, and the outcome; a swipe and a continue from `Start`. In JSON,
/// `event` names the variant beside its fields, a turn's fields among them, and a failure's
/// error is its `message`.
#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum StreamEvent {
    /// The turn the generation begins: for a sent reply its new turn, not yet in the chat, at
    /// the index it takes when kept; for a swipe the swiped turn with the new alternate active,
    /// a preview the chat holds only once it finishes; for a continue the continued turn, its
    /// message trimmed.
    Start {
        chat_id: String,
        #[serde(flatten)]
        turn: TurnView,
    },
    /// The turn a send registered, holding the sent message.
    Append {
        chat_id: String,
        #[serde(flatten)]
        turn: TurnView,
    },
    /// A turn whose message's content count was stamped: the sent turn once counted, and each
    /// earlier turn recounted while the prompt was estimated.
    Update {
        chat_id: String,
        #[serde(flatten)]
        turn: TurnView,
    },
    /// Text the generation added to its message. A sent reply or a swipe joins its chat only
    /// once it finishes; a continued message holds the text in its chat already, as the shown
    /// message does once the delta is appended to it.
    Delta {
        chat_id: String,
        /// The turn the message goes to: its own new turn for a sent reply.
        turn_id: String,
        content: String,
        reasoning: String,
        /// The message's seconds spent on content so far.
        content_duration: f64,
        /// The message's seconds spent on reasoning so far.
        reasoning_duration: f64,
        reply_received_time: Option<Timestamp>,
    },
    /// The message was kept in the turn, as it now stands.
    Finished {
        chat_id: String,
        #[serde(flatten)]
        turn: TurnView,
    },
    /// The generation was stopped and what it had generated was kept in the turn, as it now
    /// stands, its finish reason `stop`.
    Stopped {
        chat_id: String,
        #[serde(flatten)]
        turn: TurnView,
    },
    /// Nothing was generated, so nothing was kept: the swiped or continued turn as it stands,
    /// none for a sent reply, whose turn never joined the chat.
    Discarded {
        chat_id: String,
        #[serde(flatten)]
        turn: Option<TurnView>,
    },
    /// The generation failed, keeping nothing.
    Failed {
        chat_id: String,
        #[serde(rename = "message", serialize_with = "error_message")]
        error: Error,
    },
    /// The provider request [`Runtime::start_request`] numbered `request` answered.
    Answered { request: u64, answer: Answer },
    /// The provider request [`Runtime::start_request`] numbered `request` failed.
    Refused {
        request: u64,
        #[serde(rename = "message", serialize_with = "error_message")]
        error: Error,
    },
    /// What the connection of the open chat with `chat_id` reports was refreshed, as
    /// [`Runtime::start_connection_metadata_refresh`] refreshes it, for the opening it was
    /// started for.
    Refreshed { chat_id: String },
    /// Refreshing what the connection of the open chat with `chat_id` reports failed.
    RefreshFailed {
        chat_id: String,
        #[serde(rename = "message", serialize_with = "error_message")]
        error: Error,
    },
}

/// A failure's error as the message a frontend shows: `Error: ` and the error.
fn error_message<S: Serializer>(error: &Error, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("Error: {error}"))
}

/// A turn event, sent with the turn it names.
#[derive(Debug, Clone, Copy)]
enum TurnEvent {
    Start,
    Append,
    Update,
}

impl Shared {
    /// Send `turn` of the chat with `chat_id` as the turn event `kind`.
    fn publish_turn(&self, kind: TurnEvent, chat_id: &str, turn: TurnView) {
        trace!("Turn event {kind:?} in chat {chat_id}: turn {}", turn.id);
        let chat_id = chat_id.to_owned();
        self.publish(match kind {
            TurnEvent::Start => StreamEvent::Start { chat_id, turn },
            TurnEvent::Append => StreamEvent::Append { chat_id, turn },
            TurnEvent::Update => StreamEvent::Update { chat_id, turn },
        });
    }

    /// Send each turn of the open chat's path holding a message whose id is in `stamped` as
    /// updated, in the path's order, all but the turn with `except`.
    fn publish_restamped(&mut self, chat_id: &str, except: &str, stamped: &HashSet<String>) {
        let Some(chat) = self.open_chat(chat_id) else {
            return;
        };
        let turns: Vec<TurnView> = (chat.path().into_iter().enumerate())
            .filter(|(_, turn)| {
                turn.id != except
                    && (turn.alternates.iter()).any(|message| stamped.contains(message.id()))
            })
            .map(|(index, turn)| TurnView::new(turn, index))
            .collect();
        for turn in turns {
            self.publish_turn(TurnEvent::Update, chat_id, turn);
        }
    }
}

/// The turn a generation of `message` into `target` begins in `chat`, as its start event shows
/// it.
fn start_view(chat: &Chat, target: &Target, message: &ModelMessage) -> Result<TurnView> {
    let generated = Message::Model(message.clone());
    let (mut turn, index) = match target {
        Target::New(turn) => (turn.clone(), chat.index_under(turn.parent.as_deref())),
        Target::Swipe(id) | Target::Continue(id) => {
            (chat.find_turn(id)?.clone(), chat.turn_position(id)?)
        }
    };
    match target {
        Target::Swipe(_) => turn.append_item(generated),
        Target::New(_) | Target::Continue(_) => {
            if let Some(live) = (turn.alternates.iter_mut()).find(|m| m.id() == message.id) {
                *live = generated;
            }
        }
    }
    Ok(TurnView::new(&turn, index))
}

/// What a generation does.
#[derive(Debug)]
enum Intent {
    /// Reply after the message with this id, sent with it, or after the transcript as it is.
    Send { sent: Option<String> },
    /// Generate another alternate of the turn of the message with this id.
    Swipe { message_id: String },
    /// Continue the model message with this id.
    Continue { message_id: String },
}

/// A generation its chat accepted, which [`Runtime::stream`] runs.
#[derive(Debug)]
pub struct Generation {
    chat_id: String,
    intent: Intent,
}

/// Where a generation's message goes once it finishes.
enum Target {
    /// Into a new turn, hanging from the leaf the request was built at, which it names as its
    /// parent.
    New(Turn),
    /// Into the turn with this id, as its new active alternate.
    Swipe(String),
    /// Back into the turn with this id, in place.
    Continue(String),
}

impl Target {
    fn turn_id(&self) -> &str {
        match self {
            Target::New(turn) => &turn.id,
            Target::Swipe(id) | Target::Continue(id) => id,
        }
    }
}

/// A generation's request, built and marked streaming.
struct Prepared<'a> {
    /// An adapter for the chat as the request was built from it.
    adapter: Adapter<'a>,
    request: Arc<Request>,
    snapshot: Snapshot,
    state: GenerationState,
}

/// The message with `id` in `chat`, reached without marking anything modified.
fn find_message_mut<'a>(chat: &'a mut Chat, id: &str) -> Option<&'a mut Message> {
    chat.turns
        .iter_mut()
        .flat_map(|turn| turn.alternates.iter_mut())
        .find(|message| message.id() == id)
}

impl Runtime {
    /// A receiver of every generation's [`StreamEvent`]s from now on. Handing out another
    /// disconnects this one.
    pub fn stream_events(&self) -> Receiver<StreamEvent> {
        let (sender, receiver) = mpsc::channel();
        self.lock().stream_events = Some(sender);
        receiver
    }

    /// The open chat with `chat_id`, which must accept a generation: none may be streaming into
    /// it, and its connection needs a provider.
    pub(super) fn streamable_chat<'a>(
        shared: &'a mut Shared,
        chat_id: &str,
    ) -> Result<&'a mut Chat> {
        let config = &shared.config;
        let chat = match &mut shared.temporary_chat {
            Some(chat) if chat.id == chat_id => chat,
            _ => shared
                .registered_chats
                .get_mut(chat_id)
                .ok_or(Error::ChatNotLoaded)?,
        };
        chat.check_streamable()?;
        chat.provider(config).ok_or(chat::Error::NoProvider)?;
        Ok(chat)
    }

    /// Accept a reply to `content` in the open chat with `chat_id`: `content` is formatted as
    /// the chat's context template sets and, unless that leaves it empty, registered as a new
    /// user turn at once, which is sent as appended; with nothing to send, the reply follows the
    /// transcript as it is.
    pub fn prepare_chat_send(&self, chat_id: &str, content: &str) -> Result<Generation> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = Runtime::streamable_chat(&mut shared, chat_id)?;
        let content = apply_context_formatting(chat.context_template(&config)?, content, false);
        let sent = if content.is_empty() {
            None
        } else {
            let message = HumanMessage::new(chat, content);
            let id = message.id.clone();
            let turn = Turn::new(Message::Human(message));
            let turn_id = turn.id.clone();
            chat.register_turn(turn);
            Some((id, view_turn(chat, &turn_id)?))
        };
        let sent = sent.map(|(id, turn)| {
            shared.publish_turn(TurnEvent::Append, chat_id, turn);
            id
        });
        Ok(Generation {
            chat_id: chat_id.to_owned(),
            intent: Intent::Send { sent },
        })
    }

    /// The active message of the turn with `turn_id` in the open chat with `chat_id`, which
    /// must accept a generation.
    pub(super) fn active_message<'a>(
        shared: &'a mut Shared,
        chat_id: &str,
        turn_id: &str,
    ) -> Result<(&'a Chat, &'a Turn, &'a Message)> {
        let chat = Runtime::streamable_chat(shared, chat_id)?;
        let chat = &*chat;
        let turn = chat.find_turn(turn_id)?;
        let message = turn.active().ok_or(chat::Error::MessageNotFound)?;
        Ok((chat, turn, message))
    }

    /// Accept another alternate of the turn with `turn_id` in the open chat with `chat_id`,
    /// generated in place of its active message. Only the tail turn's active message is swiped
    /// once the generation runs; another finishes at once.
    pub fn prepare_chat_swipe(&self, chat_id: &str, turn_id: &str) -> Result<Generation> {
        let mut shared = self.lock();
        let (_, _, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
        Ok(Generation {
            chat_id: chat_id.to_owned(),
            intent: Intent::Swipe {
                message_id: message.id().to_owned(),
            },
        })
    }

    /// Accept continuing the active message of the turn with `turn_id` in the open chat with
    /// `chat_id`, as [`Chat::check_continuable`] allows.
    pub fn prepare_chat_continue(&self, chat_id: &str, turn_id: &str) -> Result<Generation> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let (chat, turn, message) = Runtime::active_message(&mut shared, chat_id, turn_id)?;
        chat.check_continuable(&config, turn, message)?;
        Ok(Generation {
            chat_id: chat_id.to_owned(),
            intent: Intent::Continue {
                message_id: message.id().to_owned(),
            },
        })
    }

    /// Run `generation` on this thread through the connection of its chat, as
    /// [`Adapter::stream`] does.
    pub fn stream(&self, generation: Generation) {
        match self.adapter(&generation.chat_id) {
            Ok(adapter) => adapter.stream(generation),
            Err(error) => self.publish_failure(generation.chat_id, error),
        }
    }

    /// Log the failure of the generation in the chat with `chat_id`, reported on the caller's
    /// behalf, and send its event.
    fn publish_failure(&self, chat_id: String, error: Error) {
        error!("Generation in chat {chat_id} failed: {}", Chain(&error));
        self.lock().publish(StreamEvent::Failed { chat_id, error });
    }

    /// Stop the generation streaming into the open chat with `chat_id`: cancel its request,
    /// ending the stream within 100 ms with what it generated so far, and ask the provider to
    /// abort on a worker thread, returning without waiting for it. Fails when none is streaming.
    pub fn stop_streaming(&self, chat_id: &str) -> Result<()> {
        {
            let mut shared = self.lock();
            let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
            if !chat.streaming {
                return Err(Error::NotStreaming);
            }
            if let Some(request) = &chat.active_request {
                request.cancel();
            }
        }
        self.start_abort(&self.adapter(chat_id)?);
        Ok(())
    }

    /// Apply the text a generation added to `message`, and send its delta event: a continued
    /// message's text goes into its chat first.
    fn publish_delta(
        &self,
        chat_id: &str,
        target: &Target,
        message: &ModelMessage,
        (content, reasoning): (String, String),
    ) {
        let mut shared = self.lock();
        if let Target::Continue(_) = target
            && let Some(chat) = shared.open_chat(chat_id)
            && let Some(live) = find_message_mut(chat, &message.id)
        {
            *live = Message::Model(message.clone());
        }
        shared.publish(StreamEvent::Delta {
            chat_id: chat_id.to_owned(),
            turn_id: target.turn_id().to_owned(),
            content,
            reasoning,
            content_duration: message.content_duration,
            reasoning_duration: message.reasoning_duration,
            reply_received_time: message.reply_received_time,
        });
    }

    /// Keep the finished `message` in its chat as `target` says, then record the prompt it was
    /// generated from, and hold it in the chat's memory for the session; a failure to record is
    /// logged and kept nothing from failing. Returns the generation's outcome with the turn as it
    /// then stands: stopped or finished, or discarded when `message` holds no text.
    fn keep_message(
        &self,
        shared: &mut Shared,
        chat_id: &str,
        target: Target,
        mut message: ModelMessage,
        request: &Request,
        snapshot: &Snapshot,
    ) -> Result<StreamEvent> {
        let (chat_id, turn_id) = (chat_id.to_owned(), target.turn_id().to_owned());
        if message.content.is_empty() && message.reasoning.is_empty() {
            let turn = match target {
                Target::New(_) => None,
                Target::Swipe(_) | Target::Continue(_) => shared
                    .open_chat(&chat_id)
                    .and_then(|chat| view_turn(chat, &turn_id).ok()),
            };
            return Ok(StreamEvent::Discarded { chat_id, turn });
        }
        let stopped = request.stop_requested();
        if stopped {
            message.finish_reason = Some("stop".to_owned());
        }
        let message_id = message.id.clone();
        let chat = shared.open_chat(&chat_id).ok_or(Error::ChatNotLoaded)?;
        match target {
            Target::New(mut turn) => {
                turn.alternates[0] = Message::Model(message);
                chat.register_reply(turn);
            }
            Target::Swipe(turn_id) => chat.append_message(&turn_id, Message::Model(message))?,
            Target::Continue(_) => chat.change_message(&message_id, |live| {
                message.mark_modified();
                *live = Message::Model(message);
            })?,
        }
        if let Err(failure) = self.persist_record(shared, &chat_id, &message_id, snapshot) {
            error!(
                "Could not write the context record of message {message_id} in chat {chat_id}: {}",
                Chain(&failure)
            );
        }
        let chat = shared.open_chat(&chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.prompt_snapshots.insert(message_id, snapshot.clone());
        let turn = view_turn(chat, &turn_id)?;
        Ok(if stopped {
            StreamEvent::Stopped { chat_id, turn }
        } else {
            StreamEvent::Finished { chat_id, turn }
        })
    }
}

impl<'a> Adapter<'a> {
    /// Run `generation` on this thread, reaching the backend through this adapter's config, and
    /// send its events. A sent message is counted first. The request is built off the lock
    /// from the chat as it is then: its context size fetched when it has none, and the names of
    /// the providers it routes to when it lists some and none are known. Deltas stream into a
    /// new message, or into the continued one, the reasoning split from the content and both
    /// timed. A refusal the provider may recover from with a smaller prompt, unless stopped, is
    /// retried once, planned again within one margin less. The message is then settled: its
    /// usage, its content formatted as model output, counted and hashed, its reasoning hashed
    /// when counted, then kept and its prompt recorded, or discarded when empty. Whatever the
    /// outcome, the chat stops streaming before its terminal event.
    pub fn stream(&self, generation: Generation) {
        let Generation { chat_id, intent } = generation;
        info!(
            "Generation started in chat {chat_id} through {}: {intent:?}",
            self.provider.label()
        );
        if let Err(error) = self.start(&chat_id, intent) {
            self.runtime.publish_failure(chat_id, error);
        }
    }

    /// Prepare the generation and stream it, sending its events; an error is one before it
    /// streamed.
    fn start(&self, chat_id: &str, intent: Intent) -> Result<()> {
        match intent {
            Intent::Send { sent } => {
                if let Some(message_id) = sent {
                    self.count_sent_message(chat_id, &message_id);
                }
                let prepared =
                    self.prepare_stream_message(chat_id, RequestType::Completion, None)?;
                let message = ModelMessage::new(&prepared.adapter.chat);
                let mut turn = Turn::new(Message::Model(message.clone()));
                turn.parent = prepared.adapter.chat.leaf().map(str::to_owned);
                self.stream_message(chat_id, prepared, message, Target::New(turn), None);
            }
            Intent::Swipe { message_id } => {
                let (turn_id, role, swipeable) = self.swiped(chat_id, &message_id)?;
                if !swipeable {
                    info!(
                        "Generation in chat {chat_id} finished at once: turn {turn_id} is not the tail"
                    );
                    let mut shared = self.runtime.lock();
                    let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
                    let turn = view_turn(chat, &turn_id)?;
                    shared.publish(StreamEvent::Finished {
                        chat_id: chat_id.to_owned(),
                        turn,
                    });
                    return Ok(());
                }
                let request_type = RequestType::CompletionSwipe;
                let prepared =
                    self.prepare_stream_message(chat_id, request_type, Some(&turn_id))?;
                let message = ModelMessage::with_role(&prepared.adapter.chat, role);
                let target = Target::Swipe(turn_id.clone());
                self.stream_message(chat_id, prepared, message, target, Some(&turn_id));
            }
            Intent::Continue { message_id } => {
                let (turn_id, message) = self.trim_continued(chat_id, &message_id)?;
                let request_type = RequestType::CompletionContinue;
                let mut prepared = self.prepare_stream_message(chat_id, request_type, None)?;
                prepared.state.seed(&message);
                self.stream_message(chat_id, prepared, message, Target::Continue(turn_id), None);
            }
        }
        Ok(())
    }

    /// The live chat with `chat_id`, copied.
    fn live_chat(&self, chat_id: &str) -> Result<Chat> {
        self.runtime.with_chat(chat_id, |chat| chat.clone())
    }

    /// An adapter under this one's config for the chat with `chat_id` as it is now.
    fn refreshed(&self, chat_id: &str) -> Result<Adapter<'a>> {
        Adapter::new(self.runtime, &self.live_chat(chat_id)?, &self.config)
    }

    /// Count the sent message with `message_id` and cache the count on it, when the provider
    /// counts, sending its turn as updated.
    fn count_sent_message(&self, chat_id: &str, message_id: &str) {
        let content = self.runtime.with_chat(chat_id, |chat| {
            chat.find_message(message_id)
                .map(|message| message.content().to_owned())
                .ok()
        });
        let Ok(Some(content)) = content else {
            return;
        };
        let Some(count) = self.count_content_tokens(&content) else {
            return;
        };
        let hash = hash_context_content(&content);
        let runtime = self.runtime;
        if !runtime.stamp_content_tokens(chat_id, message_id, stored_count(count), hash) {
            return;
        }
        let mut shared = runtime.lock();
        let turn = shared.open_chat(chat_id).and_then(|chat| {
            let turn = (chat.turns.iter()).find(|turn| turn.find_message(message_id).is_some())?;
            view_turn(chat, &turn.id).ok()
        });
        if let Some(turn) = turn {
            shared.publish_turn(TurnEvent::Update, chat_id, turn);
        }
    }

    /// The turn of the message with `message_id`, the message's role, and whether it can be
    /// swiped: it is the active message of the tail turn.
    fn swiped(&self, chat_id: &str, message_id: &str) -> Result<(String, Role, bool)> {
        self.runtime.with_chat(chat_id, |chat| {
            let tail = chat.tail_turn().map(|turn| turn.id.as_str());
            let turn = chat
                .turns
                .iter()
                .find(|turn| turn.find_message(message_id).is_some())
                .ok_or(chat::Error::MessageNotFound)?;
            let active = turn.active().is_some_and(|m| m.id() == message_id);
            let role = chat.find_message(message_id)?.role();
            Ok((
                turn.id.clone(),
                role,
                active && tail == Some(turn.id.as_str()),
            ))
        })?
    }

    /// Trim the whitespace around the content of the model message with `message_id`, in
    /// place, returning its turn's id and a copy of it.
    fn trim_continued(&self, chat_id: &str, message_id: &str) -> Result<(String, ModelMessage)> {
        self.runtime.with_chat(chat_id, |chat| {
            let turn_id = chat
                .turns
                .iter()
                .find(|turn| turn.find_message(message_id).is_some())
                .map(|turn| turn.id.clone());
            match (turn_id, find_message_mut(chat, message_id)) {
                (Some(turn_id), Some(Message::Model(message))) => {
                    message.content = trim_whitespace(&message.content).to_owned();
                    Ok((turn_id, message.clone()))
                }
                _ => Err(chat::Error::MessageNotFound.into()),
            }
        })?
    }

    /// Give the chat with `chat_id` a context size, fetching the one its provider reports when
    /// it has none.
    fn ensure_context_size(&self, chat_id: &str) -> Result<()> {
        let adapter = self.refreshed(chat_id)?;
        let config = &self.config;
        if effective_context_size(&adapter.chat, config)?.is_some() {
            return Ok(());
        }
        let mut chat = adapter.chat.clone();
        ensure_chat_context_size(&mut chat, config, &adapter)?;
        let size = effective_context_size(&chat, config)?;
        let mut shared = self.runtime.lock();
        let live = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        live.set_setting(config, Kind::Connection, "context_size", &json!(size))?;
        Ok(())
    }

    /// Learn the names of the providers the connection routes to, while none are known and it
    /// lists some to route to; a failed fetch learns nothing.
    fn ensure_model_provider_names(&self) {
        let listed = self
            .chat
            .setting(&self.config, Kind::Connection, "model_providers")
            .ok()
            .and_then(|setting| setting.value.as_array().map(|items| !items.is_empty()));
        if listed != Some(true) || !self.runtime.model_provider_names_missing() {
            return;
        }
        let provider = self.config.provider(self.provider);
        let fetched = self.runtime.fetch_model_provider_list(provider);
        if let Some(Some(providers)) =
            super::provider::learned(fetched, "Fetching the model providers")
        {
            self.runtime.record_model_provider_names(&providers);
        }
    }

    /// Build the request of a generation of `request_type`, leaving out `source_turn` for a
    /// swipe, from the chat with `chat_id` as it is then, and mark the chat streaming it.
    fn prepare_stream_message(
        &self,
        chat_id: &str,
        request_type: RequestType,
        source_turn: Option<&str>,
    ) -> Result<Prepared<'a>> {
        self.ensure_context_size(chat_id)?;
        let adapter = self.refreshed(chat_id)?;
        adapter.ensure_model_provider_names();
        let (request, snapshot) =
            adapter.build_provider_request(request_type, source_turn, false)?;
        let state = GenerationState::new(&adapter.chat, &adapter.config)?;
        let request = Arc::new(request);
        let mut shared = self.runtime.lock();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.streaming = true;
        chat.active_request = Some(Arc::clone(&request));
        drop(shared);
        Ok(Prepared {
            adapter,
            request,
            snapshot,
            state,
        })
    }

    /// Stream the prepared generation into `message`, settle it into `target`, and stop the
    /// chat streaming; then send the terminal event.
    fn stream_message(
        &self,
        chat_id: &str,
        prepared: Prepared<'a>,
        mut message: ModelMessage,
        target: Target,
        source_turn: Option<&str>,
    ) {
        let Prepared {
            adapter,
            mut request,
            mut snapshot,
            mut state,
        } = prepared;
        let generated = adapter.generate(
            chat_id,
            &target,
            source_turn,
            (&mut request, &mut snapshot, &mut state),
            &mut message,
        );
        let summary = format!(
            "{} prompt items; {} completion, {} reasoning, and {} content tokens; {:.3} s of \
             content and {:.3} s of reasoning",
            snapshot.plan.selected.len(),
            message.completion_tokens,
            message.reasoning_tokens,
            message
                .content_tokens
                .map_or_else(|| "uncounted".to_owned(), |tokens| tokens.to_string()),
            message.content_duration,
            message.reasoning_duration,
        );
        let runtime = self.runtime;
        let total = generated.is_ok().then(|| runtime.prompt_total(&snapshot));
        let mut shared = runtime.lock();
        let event = generated
            .and_then(|()| {
                runtime.keep_message(&mut shared, chat_id, target, message, &request, &snapshot)
            })
            .unwrap_or_else(|error| StreamEvent::Failed {
                chat_id: chat_id.to_owned(),
                error,
            });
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
            StreamEvent::Failed { error, .. } => {
                error!("Generation in chat {chat_id} failed: {}", Chain(error));
            }
            StreamEvent::Start { .. }
            | StreamEvent::Append { .. }
            | StreamEvent::Update { .. }
            | StreamEvent::Delta { .. }
            | StreamEvent::Answered { .. }
            | StreamEvent::Refused { .. }
            | StreamEvent::Refreshed { .. }
            | StreamEvent::RefreshFailed { .. } => {}
        }
        if let Some(chat) = shared.open_chat(chat_id) {
            chat.active_request = None;
            chat.streaming = false;
            if matches!(
                event,
                StreamEvent::Finished { .. } | StreamEvent::Stopped { .. }
            ) {
                chat.prompt_total = total;
            }
        }
        shared.publish(event);
    }

    /// Stream the request into `message`, retrying a recoverable overflow once, then settle its
    /// usage, times, content, counts, and hashes off the lock.
    fn generate(
        &self,
        chat_id: &str,
        target: &Target,
        source_turn: Option<&str>,
        (request, snapshot, state): (&mut Arc<Request>, &mut Snapshot, &mut GenerationState),
        message: &mut ModelMessage,
    ) -> Result<()> {
        message.provider = Some(self.provider.label().to_owned());
        if let Some(model) = self.provider_model()? {
            message.model = Some(model);
        }
        {
            let mut shared = self.runtime.lock();
            let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
            let turn = start_view(chat, target, message)?;
            shared.publish_turn(TurnEvent::Start, chat_id, turn);
            shared.publish_restamped(chat_id, target.turn_id(), &self.stamped());
        }
        let streamed = self.stream_phase(chat_id, target, request, snapshot, state, message);
        if let Err(error) = streamed {
            if request.stop_requested() {
                return Err(error.into());
            }
            let adapter = self.refreshed(chat_id)?;
            let Some((retry, retry_snapshot)) =
                adapter.recover_overflow(&error, snapshot, source_turn)?
            else {
                return Err(error.into());
            };
            warn!(
                "The prompt of chat {chat_id} overflowed; retrying once within one margin less: {}",
                Chain(&error)
            );
            *state = GenerationState::new(&adapter.chat, &adapter.config)?;
            *request = Arc::new(retry);
            *snapshot = retry_snapshot;
            let mut shared = self.runtime.lock();
            if let Some(chat) = shared.open_chat(chat_id) {
                chat.active_request = Some(Arc::clone(request));
            }
            shared.publish_restamped(chat_id, target.turn_id(), &adapter.stamped());
            drop(shared);
            self.stream_phase(chat_id, target, request, snapshot, state, message)?;
        }
        state.finish(message);
        self.finalize_request(message, state.reasoning_tokens_base, snapshot)?;
        let template = self.chat.context_template(&self.config)?;
        message.content = apply_context_formatting(template, &message.content, true);
        message.content_tokens = self
            .count_content_tokens(&message.content)
            .map(stored_count);
        if message.content_tokens.is_some() || message.completion_tokens > 0 {
            message.content_hash = Some(hash_context_content(&message.content));
        }
        if message.reasoning_tokens > 0 {
            message.reasoning_hash = Some(hash_context_content(&message.reasoning));
        }
        Ok(())
    }

    /// Stream `request`, applying each delta to `message` and `snapshot` and sending it, then
    /// the text the reasoning split held back once the stream ended.
    fn stream_phase(
        &self,
        chat_id: &str,
        target: &Target,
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
        })?;
        if let Some(text) = state.flush(message) {
            runtime.publish_delta(chat_id, target, message, text);
        }
        Ok(())
    }
}
