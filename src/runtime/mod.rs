//! The runtime: the state a session holds, prepared once, and the main loop that runs its tasks
//! until stopped.
//!
//! Besides the registered chats, at most one temporary chat is open: a chat that is never saved
//! and records nothing, discarded when closed.
//!
//! [`Runtime::run`] blocks; to run it in the background, share the runtime with an [`Arc`] and
//! call it from a spawned thread, then call [`Runtime::stop`] from any other. A generation
//! streams on whichever thread calls [`Runtime::stream`], its events reaching the receiver
//! [`Runtime::stream_events`] hands out. A provider request a frontend asks for runs on a worker
//! thread of its own, its answer reaching the same receiver, so the caller never waits on the
//! network.
//!
//! The runtime logs its lifecycle at `info`: prepared and stopped, each chat created, opened,
//! saved, closed, or deleted, each generation and its outcome, each sweep, and each library item
//! created, renamed, or deleted; and at `error` what it swallows or reports on a caller's behalf.

mod catalog;
mod error;
mod generation;
mod history;
mod inspection;
mod provider;
mod streaming;
mod tasks;
mod transport;
mod view;
mod worker;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use log::info;
use serde_json::{Map, Value};

use crate::chat::{self, Chat, SettingsPatch, Turn};
use crate::config::{self, Config, Kind};
use crate::context::{self, CONTEXT_SWEEP_GRACE, Snapshot, Store};
use crate::files::io_error;
use crate::tokenizer::{self, Vocabularies, Vocabulary};
use crate::view::{GreetingChange, MessageDeletion, TurnView};

pub use catalog::{Catalog, CatalogEntry};
pub use error::{Error, Result};
pub use history::{Entry as HistoryEntry, History, LIMIT as HISTORY_LIMIT};
pub use provider::Adapter;
pub use streaming::{Generation, StreamEvent};
pub use transport::{Claim, Gate, Response};
pub use worker::Answer;

use view::view_turn;

/// How long the main loop sleeps after each pass over the tasks.
const PASS_INTERVAL: Duration = Duration::from_millis(100);

/// The way a swipe moves through a turn's alternates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// To the previous alternate, wrapping from the first to the last.
    Left,
    /// To the next alternate, wrapping from the last to the first.
    Right,
}

/// Where the runtime keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The config file; its parent is the config directory.
    pub config_file: PathBuf,
    /// The chats directory; its parent is the data directory.
    pub chats_dir: PathBuf,
    /// The shipped vocabularies.
    pub shipped_tokenizers_dir: PathBuf,
}

impl Paths {
    /// The XDG locations, [`config::default_path`] and [`chat::default_chats_dir`], and
    /// [`tokenizer::shipped_tokenizers_dir`].
    pub fn from_env() -> Result<Paths> {
        Ok(Paths {
            config_file: config::default_path()?,
            chats_dir: chat::default_chats_dir()?,
            shipped_tokenizers_dir: tokenizer::shipped_tokenizers_dir(),
        })
    }

    /// The data directory: the chats directory's parent, else the chats directory itself.
    pub fn data_dir(&self) -> &Path {
        self.chats_dir.parent().unwrap_or(&self.chats_dir)
    }
}

/// The parts of the runtime its lock guards.
struct Shared {
    config: Config,
    catalog: Catalog,
    /// The chats open in memory, keyed by id.
    registered_chats: HashMap<String, Chat>,
    /// The open temporary chat, if any.
    temporary_chat: Option<Chat>,
    /// The number of the latest opening, the registration of a chat, loaded, created, or
    /// temporary; never repeating within the process.
    openings: u64,
    /// The number of the latest provider request run off its caller's thread, never repeating
    /// within the process.
    requests: u64,
    endpoints: transport::Endpoints,
    /// When the context-gc task last swept.
    context_gc_last_run: Option<Instant>,
    providers: provider::ProviderState,
    /// Where stream events go, once a receiver was handed out.
    stream_events: Option<Sender<StreamEvent>>,
}

impl Shared {
    /// `chat`, new, with its state a copy of the chat defaults, seeded with the greetings of the
    /// character they select.
    fn new_chat(&self, chat: Chat) -> Chat {
        let config = &self.config;
        let mut chat = Chat {
            state: config.defaults.clone(),
            ..chat
        };
        chat.insert_selected_character_greetings(config)
            .expect("the chat defaults select a character, or its shipped default, that exists");
        chat
    }

    /// `chat` numbered as a new opening, ready to register.
    fn opening(&mut self, mut chat: Chat) -> Chat {
        self.openings += 1;
        chat.opening = self.openings;
        chat
    }

    /// The open chat with `id`: the temporary chat, else a registered one.
    fn open_chat(&mut self, id: &str) -> Option<&mut Chat> {
        match &mut self.temporary_chat {
            Some(chat) if chat.id == id => Some(chat),
            _ => self.registered_chats.get_mut(id),
        }
    }

    /// Whether the chat with `id` is the temporary chat.
    fn is_temporary(&self, id: &str) -> bool {
        self.temporary_chat
            .as_ref()
            .is_some_and(|chat| chat.id == id)
    }

    /// Send `event` to the receiver handed out, if it is still listening.
    fn publish(&self, event: StreamEvent) {
        if let Some(events) = &self.stream_events {
            let _ = events.send(event);
        }
    }
}

/// The runtime's lock, shared with the endpoint supervisors.
struct State {
    shared: Mutex<Shared>,
    /// Signaled whenever an endpoint changes, waking the gates waiting on it.
    endpoint_changed: Condvar,
}

impl State {
    /// The lock over the shared parts. A task that panicked while holding it left nothing half
    /// done that a later holder must avoid, so poisoning is ignored.
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A prepared runtime.
pub struct Runtime {
    paths: Paths,
    running: Arc<AtomicBool>,
    state: Arc<State>,
    /// The HTTP client every transport call goes through.
    agent: ureq::Agent,
    vocabularies: Arc<Vocabularies>,
}

fn create_dir(dir: &Path) -> Result<()> {
    Ok(fs::create_dir_all(dir).map_err(io_error(dir))?)
}

/// Create `path`'s parent directory, if it has one.
fn create_parent(path: &Path) -> Result<()> {
    match path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => create_dir(dir),
        None => Ok(()),
    }
}

/// A runtime for the unit tests of `module` on a fresh data directory named `name`.
#[cfg(test)]
fn test_runtime(module: &str, name: &str) -> Runtime {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp")
        .join(module)
        .join(name);
    let _ = fs::remove_dir_all(&root);
    Runtime::prepare(Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        shipped_tokenizers_dir: tokenizer::shipped_tokenizers_dir(),
    })
    .unwrap()
}

/// The id of the turn of `chat`, on any branch, holding the message with `message_id`.
fn message_turn(chat: &Chat, message_id: &str) -> chat::Result<String> {
    Ok(chat.message_turn(message_id)?.id.clone())
}

/// Clears the running flag when dropped, so a loop that exits by any path, a panic included,
/// leaves nothing running.
struct Teardown<'a>(&'a AtomicBool);

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Runtime {
    /// Create the config, data, and chats directories, load the config, catalog every
    /// chat, and prepare the transport with no endpoints. The returned runtime is running, though
    /// no loop runs until [`Runtime::run`] is called.
    pub fn prepare(paths: Paths) -> Result<Runtime> {
        create_parent(&paths.config_file)?;
        create_parent(&paths.chats_dir)?;
        create_dir(&paths.chats_dir)?;
        let config = Config::load(&paths.config_file)?;
        let mut catalog = Catalog::new();
        catalog::catalog_chats(&paths.chats_dir, &mut catalog)?;
        let vocabularies = Vocabularies::new(paths.shipped_tokenizers_dir.clone());
        info!(
            "Prepared the runtime: config {}, chats {} ({} cataloged), tokenizers {}",
            paths.config_file.display(),
            paths.chats_dir.display(),
            catalog.len(),
            paths.shipped_tokenizers_dir.display()
        );
        Ok(Runtime {
            paths,
            running: Arc::new(AtomicBool::new(true)),
            state: Arc::new(State {
                shared: Mutex::new(Shared {
                    config,
                    catalog,
                    registered_chats: HashMap::new(),
                    temporary_chat: None,
                    openings: 0,
                    requests: 0,
                    endpoints: transport::Endpoints::default(),
                    context_gc_last_run: None,
                    providers: provider::ProviderState::default(),
                    stream_events: None,
                }),
                endpoint_changed: Condvar::new(),
            }),
            agent: crate::transport::agent(),
            vocabularies: Arc::new(vocabularies),
        })
    }

    /// Run every task in turn, then sleep 100 ms, until stopped. A task that fails or panics
    /// is logged at `error` and the loop continues. On exit the runtime is no longer running.
    pub fn run(&self) {
        let _teardown = Teardown(&self.running);
        while self.running.load(Ordering::SeqCst) {
            for task in tasks::TASKS {
                tasks::run_task(self, task);
            }
            thread::sleep(PASS_INTERVAL);
        }
    }

    /// Stop the loop, which exits at its next check, and tear the transport down: every endpoint
    /// is retired, its supervisor ending after any probe it is running. Returns whether the
    /// runtime was running.
    pub fn stop(&self) -> bool {
        self.lock().endpoints.clear();
        self.state.endpoint_changed.notify_all();
        let was_running = self.running.swap(false, Ordering::SeqCst);
        if was_running {
            info!("Stopped the runtime");
        }
        was_running
    }

    /// A copy of the config.
    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    /// The shipped vocabulary `name`, loaded on first request, and cached, a rejection
    /// included.
    pub fn vocabulary(&self, name: &str) -> tokenizer::Result<Arc<Vocabulary>> {
        self.vocabularies.get(name)
    }

    /// The composer's input history, `history.jsonl` at the root of the data directory.
    pub fn history(&self) -> History {
        History::new(self.paths.data_dir().join(history::FILE))
    }

    /// A copy of the chat catalog.
    pub fn catalog(&self) -> Catalog {
        self.lock().catalog.clone()
    }

    /// The context store of the chat with `id`.
    fn store(&self, id: &str) -> Store {
        Store::new(&self.paths.chats_dir.join(id))
    }

    /// Create an unsaved chat named `name`, its state a copy of the config's chat defaults and
    /// its item index empty, seeded with the greetings of the character they select as a
    /// settings patch picking it seeds them, register it as open, and return its fresh id.
    pub fn create_chat(&self, name: Option<String>) -> String {
        let mut shared = self.lock();
        let chat = shared.new_chat(Chat {
            context_item_index: Some(Default::default()),
            ..Chat::new(name)
        });
        let id = chat.id.clone();
        let chat = shared.opening(chat);
        shared.registered_chats.insert(id.clone(), chat);
        drop(shared);
        info!("Created chat {id}");
        id
    }

    /// Create a temporary chat named `name`, its state a copy of the config's chat defaults and
    /// seeded with the greetings of the character they select, as [`Runtime::create_chat`]
    /// does, open in place of any other, and return its fresh id. It is never saved, and no
    /// record is written for it.
    pub fn create_temporary_chat(&self, name: Option<String>) -> String {
        let mut shared = self.lock();
        let chat = shared.new_chat(Chat::new(name));
        let id = chat.id.clone();
        shared.temporary_chat = Some(shared.opening(chat));
        drop(shared);
        info!("Created temporary chat {id}");
        id
    }

    /// Discard the temporary chat if its id is `id`, stopping any generation streaming into it
    /// first. Fails when no temporary chat is open.
    pub fn discard_temporary_chat(&self, id: &str) -> Result<()> {
        let streaming = (self.lock().temporary_chat.as_ref())
            .is_some_and(|chat| chat.id == id && chat.streaming);
        if streaming {
            self.stop_streaming(id)?;
        }
        let mut shared = self.lock();
        if shared.temporary_chat.is_none() {
            return Err(Error::ChatNotFound);
        }
        if shared.is_temporary(id) {
            shared.temporary_chat = None;
            info!("Discarded temporary chat {id}");
        }
        Ok(())
    }

    /// A copy of the open chat with `id`, opening it first if it is not open: its bundle is
    /// loaded and normalized against the config, re-cataloged, and registered, then what its
    /// connection reports is refreshed on a worker thread, as
    /// [`Runtime::start_connection_metadata_refresh`] does, so the chat returns before the
    /// network is touched.
    /// A chat already open is normalized against the config instead, as
    /// [`Runtime::delete_preset`] normalizes it.
    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        {
            let mut shared = self.lock();
            let shared = &mut *shared;
            if shared.open_chat(id).is_some() {
                self.normalize_open_chat(shared, id)?;
                let chat = shared.open_chat(id).expect("the chat is open");
                return Ok(chat.clone());
            }
            let chats_dir = &self.paths.chats_dir;
            let chat = match Chat::load(&chats_dir.join(id), &shared.config) {
                Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
                result => result?,
            };
            catalog::catalog_chat(chats_dir, &mut shared.catalog, id)?;
            let chat = shared.opening(chat);
            shared.registered_chats.insert(id.to_owned(), chat);
            info!("Opened chat {id}");
        }
        let chat = self.with_chat(id, |chat| chat.clone())?;
        let total = self.recorded_prompt_total(&chat)?;
        self.with_chat(id, |chat| chat.prompt_total = total)?;
        self.start_connection_metadata_refresh(id);
        let mut shared = self.lock();
        shared.open_chat(id).cloned().ok_or(Error::ChatNotLoaded)
    }

    /// Save the open chat with `id`, sweep its context store, and unregister it; the temporary
    /// chat is discarded instead. A chat that is not open is left alone; one a generation is
    /// streaming into refuses.
    pub fn close_chat(&self, id: &str) -> Result<()> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        if shared.open_chat(id).is_some_and(|chat| chat.streaming) {
            return Err(Error::ClosingWhileStreaming);
        }
        if shared.is_temporary(id) {
            shared.temporary_chat = None;
            info!("Discarded temporary chat {id}");
        } else if let Some(chat) = shared.registered_chats.get_mut(id) {
            catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, chat)?;
            context::sweep_chat_context_store(&self.store(id), chat, CONTEXT_SWEEP_GRACE)?;
            shared.registered_chats.remove(id);
            info!("Closed chat {id}");
        }
        Ok(())
    }

    /// Unregister the chat with `id`, drop its catalog entry, and delete its bundle directory,
    /// stopping any generation streaming into it first.
    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let dir = self.paths.chats_dir.join(id);
        if !dir.is_dir() {
            return Err(Error::ChatNotFound);
        }
        let streaming = (self.lock().registered_chats.get(id)).is_some_and(|chat| chat.streaming);
        if streaming {
            self.stop_streaming(id)?;
        }
        let mut shared = self.lock();
        shared.registered_chats.remove(id);
        shared.catalog.remove(id);
        fs::remove_dir_all(&dir).map_err(io_error(&dir))?;
        info!("Deleted chat {id}");
        Ok(())
    }

    /// Run `f` on the open chat with `id`, leaving it for the snapshot task to save unless it is
    /// the temporary chat.
    pub fn with_chat<R>(&self, id: &str, f: impl FnOnce(&mut Chat) -> R) -> Result<R> {
        let mut shared = self.lock();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(f(chat))
    }

    /// Write the record of the message with `message_id`, generated in the open chat with
    /// `chat_id` from `snapshot`, to the chat's context store; nothing for the temporary chat.
    pub fn persist_context_record(
        &self,
        chat_id: &str,
        message_id: &str,
        snapshot: &Snapshot,
    ) -> Result<()> {
        self.persist_record(&mut self.lock(), chat_id, message_id, snapshot)
    }

    /// [`Runtime::persist_context_record`] under the lock already held.
    fn persist_record(
        &self,
        shared: &mut Shared,
        chat_id: &str,
        message_id: &str,
        snapshot: &Snapshot,
    ) -> Result<()> {
        if shared.is_temporary(chat_id) {
            return Ok(());
        }
        let chat = shared
            .registered_chats
            .get_mut(chat_id)
            .ok_or(Error::ChatNotLoaded)?;
        context::persist_context_record(&self.store(chat_id), chat, message_id, snapshot)?;
        Ok(())
    }

    /// Run `change` on the open chat with `id`, then save it if `save` accepts the result and it
    /// is not the temporary chat.
    fn change_chat<R>(
        &self,
        id: &str,
        change: impl FnOnce(&mut Chat) -> chat::Result<R>,
        save: impl FnOnce(&R) -> bool,
    ) -> Result<R> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let temporary = shared.is_temporary(id);
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        let result = change(chat)?;
        if save(&result) && !temporary {
            let chat = shared
                .registered_chats
                .get_mut(id)
                .expect("the chat is registered");
            catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, chat)?;
        }
        Ok(result)
    }

    /// [`Chat::unregister_turn`] on the open chat with `chat_id`, then save it.
    pub fn unregister_turn(&self, chat_id: &str, turn_id: &str) -> Result<Turn> {
        self.change_chat(chat_id, |chat| chat.unregister_turn(turn_id), |_| true)
    }

    /// [`Chat::unregister_turns`] on the open chat with `chat_id`, then save it if any turn was
    /// removed.
    pub fn unregister_turns(&self, chat_id: &str, turn_ids: &[&str]) -> Result<Vec<String>> {
        self.change_chat(
            chat_id,
            |chat| Ok(chat.unregister_turns(turn_ids)),
            |deleted| !deleted.is_empty(),
        )
    }

    /// [`Chat::move_turn`] on the open chat with `chat_id`, then save it. Returns the moved turn
    /// at its new index; a frontend shifts the turns between its old and new index itself.
    pub fn move_turn(&self, chat_id: &str, turn_id: &str, index: usize) -> Result<TurnView> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.move_turn(turn_id, index)?;
                view_turn(chat, turn_id)
            },
            |_| true,
        )
    }

    /// [`Chat::switch_leaf`] on the open chat with `chat_id`, putting the conversation on the
    /// turn with `turn_id`, or with none on the chat itself, then save it. A generation
    /// streaming into the chat is stopped first, once the turn is known; its reply stays on the
    /// branch it was generated for.
    pub fn switch_leaf(&self, chat_id: &str, turn_id: Option<&str>) -> Result<()> {
        let streaming = self.with_chat(chat_id, |chat| {
            turn_id.map(|id| chat.find_turn(id)).transpose()?;
            Ok::<_, chat::Error>(chat.streaming)
        })??;
        if streaming {
            match self.stop_streaming(chat_id) {
                Err(Error::NotStreaming) => {}
                result => result?,
            }
        }
        self.change_chat(chat_id, |chat| chat.switch_leaf(turn_id), |_| true)
    }

    /// [`Chat::label_turn`] on the open chat with `chat_id`, then save it. Returns the label as
    /// the turn now holds it.
    pub fn label_turn(&self, chat_id: &str, turn_id: &str, label: &str) -> Result<String> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.label_turn(turn_id, label)?;
                Ok(label.trim().to_owned())
            },
            |_| true,
        )
    }

    /// Copy the path of the open chat with `chat_id` down to the turn with `turn_id` into a new
    /// chat, as [`Chat::fork`] does, which is registered as open and saved; the original is left
    /// as it was. Refused while a generation streams into the chat. Returns the new chat's id.
    pub fn fork_chat(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        let fork = Chat {
            context_item_index: Some(Default::default()),
            ..chat.fork(turn_id)?
        };
        let id = fork.id.clone();
        let fork = shared.opening(fork);
        let fork = shared.registered_chats.entry(id.clone()).insert_entry(fork);
        catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, fork.into_mut())?;
        info!("Forked chat {chat_id} at turn {turn_id} into chat {id}");
        Ok(id)
    }

    /// [`Chat::edit_message`] on the open chat with `chat_id`, leaving it for the snapshot task
    /// to save. Returns the message's turn.
    pub fn edit_message(&self, chat_id: &str, message_id: &str, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.edit_message(&config, message_id, content)?;
        Ok(view_turn(chat, &message_turn(chat, message_id)?)?)
    }

    /// [`Chat::edit_reasoning`] on the open chat with `chat_id`, leaving it for the snapshot task
    /// to save. Returns the message's turn.
    pub fn edit_reasoning(
        &self,
        chat_id: &str,
        message_id: &str,
        reasoning: &str,
    ) -> Result<TurnView> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.edit_reasoning(message_id, reasoning.to_owned())?;
                view_turn(chat, &message_turn(chat, message_id)?)
            },
            |_| false,
        )
    }

    /// [`Chat::toggle_turn`] on the open chat with `chat_id`, leaving it for the snapshot task to
    /// save. Returns the turn.
    pub fn toggle_turn(&self, chat_id: &str, turn_id: &str) -> Result<TurnView> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.toggle_turn(turn_id)?;
                view_turn(chat, turn_id)
            },
            |_| false,
        )
    }

    /// Make the alternate of the turn with `turn_id` that lies in `direction` active, in the open
    /// chat with `chat_id`, leaving it for the snapshot task to save. Refuses while a generation
    /// streams into the chat. Returns the turn.
    pub fn swipe_turn(
        &self,
        chat_id: &str,
        turn_id: &str,
        direction: Direction,
    ) -> Result<TurnView> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.check_streamable()?;
                match direction {
                    Direction::Left => chat.cycle_turn_left(turn_id)?,
                    Direction::Right => chat.cycle_turn_right(turn_id)?,
                }
                view_turn(chat, turn_id)
            },
            |_| false,
        )
    }

    /// [`Chat::delete_message`] on the open chat with `chat_id`, then save it. Returns the
    /// message's turn: its id, whether it went with the message, and what is left of it if not.
    pub fn delete_message(&self, chat_id: &str, message_id: &str) -> Result<MessageDeletion> {
        self.change_chat(
            chat_id,
            |chat| {
                let turn = message_turn(chat, message_id)?;
                let deleted = chat.delete_message(message_id)?;
                let view = (!deleted).then(|| view_turn(chat, &turn)).transpose()?;
                Ok(MessageDeletion {
                    id: turn,
                    deleted,
                    turn: view,
                })
            },
            |_| true,
        )
    }

    /// [`Chat::rename`] on the open chat with `chat_id`, then save it. Returns the name as the
    /// chat now holds it.
    pub fn rename_chat(&self, chat_id: &str, name: &str) -> Result<String> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.rename(name)?;
                Ok(chat.name.clone().unwrap_or_default())
            },
            |_| true,
        )
    }

    /// Run `change` on a copy of the open chat with `chat_id` and of the config; if it
    /// succeeds, save the config if it changed, keep both copies, and save the chat unless it is
    /// the temporary chat. A failed change leaves both as they were.
    fn change_settings<R>(
        &self,
        chat_id: &str,
        change: impl FnOnce(&mut Chat, &mut Config) -> chat::Result<R>,
    ) -> Result<R> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let temporary = shared.is_temporary(chat_id);
        let mut chat = shared
            .open_chat(chat_id)
            .ok_or(Error::ChatNotLoaded)?
            .clone();
        let mut config = shared.config.clone();
        let result = change(&mut chat, &mut config)?;
        if config != shared.config {
            config.save(&self.paths.config_file)?;
            shared.config = config;
        }
        if temporary {
            shared.temporary_chat = Some(chat);
        } else {
            let open = shared
                .registered_chats
                .get_mut(chat_id)
                .expect("the chat is open");
            *open = chat;
            catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, open)?;
        }
        Ok(result)
    }

    /// [`Chat::update_settings`] on the open chat with `chat_id`, then save it, and the config if
    /// the patch replaced its global banned tokens. Returns the greetings turn the patch took out
    /// and the one it seeded the chat with.
    pub fn update_chat_settings(
        &self,
        chat_id: &str,
        patch: &SettingsPatch,
    ) -> Result<GreetingChange> {
        self.change_settings(chat_id, |chat, config| {
            let only = match chat.turns.as_slice() {
                [turn] => Some(turn.id.clone()),
                _ => None,
            };
            let empty = chat.turns.is_empty();
            chat.update_settings(config, patch)?;
            let removed = only.filter(|id| chat.find_turn(id).is_err());
            let seeded = (chat.turns.first())
                .filter(|_| empty || removed.is_some())
                .map(|turn| TurnView::new(turn, 0));
            Ok(GreetingChange { removed, seeded })
        })
    }

    /// [`Chat::save_preset`] on the open chat with `chat_id`, then save the config and the chat.
    pub fn save_preset(&self, chat_id: &str, kind: Kind) -> Result<()> {
        self.change_settings(chat_id, |chat, config| chat.save_preset(config, kind))?;
        info!("Saved chat {chat_id}'s {kind:?} settings into its preset");
        Ok(())
    }

    /// [`Chat::save_preset_as`] on the open chat with `chat_id`, then save the config and the
    /// chat. Returns the new item's name.
    pub fn save_preset_as(&self, chat_id: &str, kind: Kind, name: &str) -> Result<String> {
        let saved = self.change_settings(chat_id, |chat, config| {
            chat.save_preset_as(config, kind, name)
        })?;
        info!("Created library item {kind:?} {saved:?} from chat {chat_id}");
        Ok(saved)
    }

    /// Rename the item of `kind` named `name` to `new_name` and save the config. The chat
    /// defaults and every chat selecting it keep it selected under its new name: an open chat in
    /// memory, and a saved one in its `state.json`. A built-in item cannot be renamed. Returns
    /// the new name, trimmed.
    pub fn rename_preset(&self, kind: Kind, name: &str, new_name: &str) -> Result<String> {
        self.save_library_object(kind, Some(name), new_name, &Map::new())
    }

    /// Delete the item of `kind` named `name`, normalize the chat defaults against it as a
    /// chat's state is normalized, save the config, and normalize every open chat against it,
    /// writing the state of each that changed from memory to its `state.json`, even one never
    /// saved; the temporary chat only in memory. A closed chat is normalized when it is next
    /// opened.
    pub fn delete_preset(&self, kind: Kind, name: &str) -> Result<()> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let mut config = shared.config.clone();
        config.delete_item(kind, name)?;
        let mut defaults = config.defaults.clone();
        defaults.normalize(&config);
        config.defaults = defaults;
        config.save(&self.paths.config_file)?;
        shared.config = config;
        info!("Deleted library item {kind:?} {name:?}");
        let ids: Vec<String> = (shared.temporary_chat.iter())
            .chain(shared.registered_chats.values())
            .map(|chat| chat.id.clone())
            .collect();
        for id in ids {
            self.normalize_open_chat(shared, &id)?;
        }
        Ok(())
    }

    /// Normalize the state of the open chat with `id` against the config, writing it from memory
    /// to the chat's `state.json` if that changed anything, creating the chat's directory if it
    /// has none yet; the temporary chat's only in memory.
    fn normalize_open_chat(&self, shared: &mut Shared, id: &str) -> Result<()> {
        let config = &shared.config;
        if let Some(chat) = shared.temporary_chat.as_mut().filter(|chat| chat.id == id) {
            chat.state.normalize(config);
        } else if let Some(chat) = shared.registered_chats.get_mut(id)
            && chat.normalize_state(&self.paths.chats_dir.join(id), config)?
        {
            info!("Wrote chat {id}'s normalized state");
        }
        Ok(())
    }

    /// [`Config::import_character_card`], then save the config. Returns the new character's name.
    pub fn import_character_card(&self, body: &[u8]) -> Result<String> {
        let mut shared = self.lock();
        let mut config = shared.config.clone();
        let name = config.import_character_card(body)?;
        config.save(&self.paths.config_file)?;
        shared.config = config;
        info!(
            "Created library item {:?} {name:?} from a character card",
            Kind::Character
        );
        Ok(name)
    }

    /// [`Config::update_ui`], then save the config. On a refusal or a failed save the runtime
    /// keeps the config it had.
    pub fn update_ui(&self, values: &Map<String, Value>) -> Result<()> {
        let mut shared = self.lock();
        let mut config = shared.config.clone();
        config.update_ui(values)?;
        config.save(&self.paths.config_file)?;
        shared.config = config;
        Ok(())
    }

    /// Run `change` on a copy of the config, then save it and keep it. On a refusal or a failed
    /// save the runtime keeps the config it had.
    fn change_config<R>(&self, change: impl FnOnce(&mut Config) -> chat::Result<R>) -> Result<R> {
        let mut shared = self.lock();
        let mut config = shared.config.clone();
        let result = change(&mut config)?;
        config.save(&self.paths.config_file)?;
        shared.config = config;
        Ok(result)
    }

    /// [`Config::update_defaults`], then save the config: the chat defaults change as a chat's
    /// settings do, and no chat, open or saved, sees it. On a refusal or a failed save the
    /// runtime keeps the config it had.
    pub fn update_defaults(&self, patch: &SettingsPatch) -> Result<()> {
        self.change_config(|config| config.update_defaults(patch))
    }

    /// [`Config::save_default_preset`], then save the config.
    pub fn save_default_preset(&self, kind: Kind) -> Result<()> {
        self.change_config(|config| config.save_default_preset(kind))?;
        info!("Saved the chat defaults' {kind:?} settings into its preset");
        Ok(())
    }

    /// [`Config::save_default_preset_as`], then save the config. Returns the new item's name.
    pub fn save_default_preset_as(&self, kind: Kind, name: &str) -> Result<String> {
        let saved = self.change_config(|config| config.save_default_preset_as(kind, name))?;
        info!("Created library item {kind:?} {saved:?} from the chat defaults");
        Ok(saved)
    }

    /// Save an item of `kind` and the config. With no `name`, add an item named `new_name`: the
    /// kind's default with each field in `values` set. Otherwise rename the item named `name` to
    /// `new_name`, as [`Runtime::rename_preset`] does, which a built-in item refuses unless the
    /// name is unchanged, and set each field in `values` on it.
    /// Returns the item's name, trimmed.
    pub fn save_library_object(
        &self,
        kind: Kind,
        name: Option<&str>,
        new_name: &str,
        values: &Map<String, Value>,
    ) -> Result<String> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let mut config = shared.config.clone();
        let saved = match name {
            None => config.create_item(kind, None, new_name, values)?,
            Some(name) => {
                let saved = config.rename_item(kind, name, new_name)?;
                config.update_item(kind, &saved, values)?;
                config.defaults.rename_selection(kind, name, &saved);
                saved
            }
        };
        config.save(&self.paths.config_file)?;
        shared.config = config;
        match name {
            None => info!("Created library item {kind:?} {saved:?}"),
            Some(name) if name != saved => {
                info!("Renamed library item {kind:?} {name:?} to {saved:?}");
            }
            Some(name) => info!("Updated library item {kind:?} {name:?}"),
        }
        if let Some(name) = name {
            self.rename_selections(shared, kind, name, &saved)?;
        }
        Ok(saved)
    }

    /// Point every chat's selection of the item of `kind` named `name` at `new_name`: an open
    /// chat's in memory, rewriting its `state.json` if it has been saved, the temporary chat's
    /// only in memory, and a closed chat's in its `state.json`.
    fn rename_selections(
        &self,
        shared: &mut Shared,
        kind: Kind,
        name: &str,
        new_name: &str,
    ) -> Result<()> {
        let chats_dir = &self.paths.chats_dir;
        if let Some(chat) = &mut shared.temporary_chat {
            chat.state.rename_selection(kind, name, new_name);
        }
        for chat in shared.registered_chats.values_mut() {
            if chat.state.rename_selection(kind, name, new_name) && chat.time_saved.is_some() {
                chat::rewrite_state(&chats_dir.join(&chat.id), |state| {
                    state.rename_selection(kind, name, new_name)
                })?;
            }
        }
        for id in shared.catalog.keys() {
            if !shared.registered_chats.contains_key(id) {
                chat::rewrite_state(&chats_dir.join(id), |state| {
                    state.rename_selection(kind, name, new_name)
                })?;
            }
        }
        Ok(())
    }

    /// The lock over the shared parts; see [`State::lock`].
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.state.lock()
    }

    /// A second handle on this runtime, sharing everything it holds, for a worker thread.
    fn handle(&self) -> Runtime {
        Runtime {
            paths: self.paths.clone(),
            running: Arc::clone(&self.running),
            state: Arc::clone(&self.state),
            agent: self.agent.clone(),
            vocabularies: Arc::clone(&self.vocabularies),
        }
    }

    /// The state, for a thread that must not keep the runtime alive.
    fn weak_state(&self) -> Weak<State> {
        Arc::downgrade(&self.state)
    }
}
