mod accounts;
mod catalog;
mod dialog;
mod error;
mod generation;
mod history;
mod inspection;
mod merge;
mod migration;
mod provider;
mod references;
mod streaming;
mod tasks;
#[cfg(test)]
mod tests;
mod transcript;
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

use log::{error, info};
use serde_json::{Map, Value};

use crate::auth;
use crate::chat::{self, Chat, HumanMessage, Message, Role, SettingsPatch, TreeViewKind, Turn};
use crate::config::{self, Config, Kind};
use crate::context::{self, CONTEXT_SWEEP_GRACE, Snapshot, Store};
use crate::files::{io_error, write_atomic_unique};
use crate::prompt::apply_context_formatting;
use crate::report::Chain;
use crate::tokenizer::{self, Vocabularies, Vocabulary};
use crate::view::{ChatView, GreetingChange, MessageDeletion, TurnView};

pub use catalog::{Catalog, CatalogEntry};
pub use dialog::DialogState;
pub use error::{Error, Result};
pub use history::{Entry as HistoryEntry, History, LIMIT as HISTORY_LIMIT};
pub use provider::{Connection, endpoint_label};
pub use streaming::{Generation, StreamEvent};
pub use transcript::Imported;
pub use transport::{Claim, Gate, Response};
pub use worker::{Answer, Notify, Worked};

pub(crate) use provider::{counted, learned, stored_count};

use references::{Op, Referent};
use view::view_turn;

const PASS_INTERVAL: Duration = Duration::from_millis(100);
const SWEEP_POLL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_file: PathBuf,
    pub chats_dir: PathBuf,
    pub credentials_file: PathBuf,
    pub shipped_tokenizers_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Paths> {
        let chats_dir = chat::default_chats_dir()?;
        Ok(Paths {
            config_file: config::default_path()?,
            credentials_file: Paths::credentials_file(&chats_dir),
            chats_dir,
            shipped_tokenizers_dir: tokenizer::shipped_tokenizers_dir(),
        })
    }

    pub fn credentials_file(chats_dir: &Path) -> PathBuf {
        chats_dir.parent().unwrap_or(chats_dir).join(auth::FILE)
    }

    pub fn data_dir(&self) -> &Path {
        self.chats_dir.parent().unwrap_or(&self.chats_dir)
    }
}

struct Shared {
    config: Config,
    catalog: Catalog,
    registered_chats: HashMap<String, Chat>,
    temporary_chat: Option<Chat>,
    openings: u64,
    requests: u64,
    stops: HashMap<u64, Arc<AtomicBool>>,
    generation_stops: HashMap<String, Arc<AtomicBool>>,
    endpoints: transport::Endpoints,
    context_gc_last_run: Option<Instant>,
    providers: provider::ProviderState,
    stream_events: Option<Sender<StreamEvent>>,
    journals: HashMap<String, Instant>,
    merging: Vec<String>,
    sweeping: Vec<String>,
    migrating: Vec<String>,
}

impl Shared {
    fn new_chat(&self, chat: Chat) -> Chat {
        let config = &self.config;
        let mut chat = Chat { state: config.defaults.clone(), ..chat };
        if chat.turns.is_empty() {
            chat.insert_selected_character_greetings(config)
                .expect("the chat defaults select a character, or its shipped default, that exists");
        }
        chat
    }

    fn opening(&mut self, mut chat: Chat) -> Chat {
        self.openings += 1;
        chat.opening = self.openings;
        chat
    }

    fn open_chat(&mut self, id: &str) -> Option<&mut Chat> {
        match &mut self.temporary_chat {
            Some(chat) if chat.id == id => Some(chat),
            _ => self.registered_chats.get_mut(id),
        }
    }

    fn is_temporary(&self, id: &str) -> bool {
        self.temporary_chat.as_ref().is_some_and(|chat| chat.id == id)
    }

    fn closing(&self, id: &str) -> bool {
        self.sweeping.iter().chain(&self.merging).chain(&self.migrating).any(|closing| closing == id)
    }

    fn publish(&self, event: StreamEvent) {
        if let Some(events) = &self.stream_events {
            let _ = events.send(event);
        }
    }
}

struct State {
    shared: Mutex<Shared>,
    endpoint_changed: Condvar,
}

impl State {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Runtime {
    paths: Paths,
    stopped: Arc<AtomicBool>,
    state: Arc<State>,
    auth: Arc<auth::Store>,
    agent: ureq::Agent,
    vocabularies: Arc<Vocabularies>,
    steps: &'static [chat::Step],
}

fn create_dir(dir: &Path) -> Result<()> {
    Ok(fs::create_dir_all(dir).map_err(io_error(dir))?)
}

fn create_parent(path: &Path) -> Result<()> {
    match path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => create_dir(dir),
        None => Ok(()),
    }
}

#[cfg(test)]
fn test_runtime(module: &str, name: &str) -> Runtime {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(module).join(name);
    let _ = fs::remove_dir_all(&root);
    Runtime::prepare(Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        credentials_file: root.join(auth::FILE),
        shipped_tokenizers_dir: tokenizer::shipped_tokenizers_dir(),
    })
    .unwrap()
}

fn message_turn(chat: &Chat, message_id: &str) -> chat::Result<String> {
    Ok(chat.message_turn(message_id)?.id.clone())
}

struct Teardown<'a>(&'a AtomicBool);

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Runtime {
    pub fn prepare(paths: Paths) -> Result<Runtime> {
        let vocabularies = Arc::new(Vocabularies::new(paths.shipped_tokenizers_dir.clone()));
        Runtime::prepare_sharing(paths, vocabularies)
    }

    pub fn prepare_sharing(paths: Paths, vocabularies: Arc<Vocabularies>) -> Result<Runtime> {
        create_parent(&paths.config_file)?;
        create_parent(&paths.chats_dir)?;
        create_dir(&paths.chats_dir)?;
        let (mut config, held) = Config::load_holding_keys(&paths.config_file)?;
        let auth = Arc::new(auth::Store::new(paths.credentials_file.clone()));
        accounts::adopt_config_keys(&auth, &mut config, held)?;
        let mut catalog = Catalog::new();
        catalog::catalog_chats(&paths.chats_dir, &mut catalog)?;
        info!(
            "Prepared the runtime: config {}, chats {} ({} cataloged), tokenizers {}",
            paths.config_file.display(),
            paths.chats_dir.display(),
            catalog.len(),
            paths.shipped_tokenizers_dir.display()
        );
        Ok(Runtime {
            paths,
            stopped: Arc::new(AtomicBool::new(false)),
            state: Arc::new(State {
                shared: Mutex::new(Shared {
                    config,
                    catalog,
                    registered_chats: HashMap::new(),
                    temporary_chat: None,
                    openings: 0,
                    requests: 0,
                    stops: HashMap::new(),
                    generation_stops: HashMap::new(),
                    endpoints: transport::Endpoints::default(),
                    context_gc_last_run: None,
                    providers: provider::ProviderState::default(),
                    stream_events: None,
                    journals: HashMap::new(),
                    merging: Vec::new(),
                    sweeping: Vec::new(),
                    migrating: Vec::new(),
                }),
                endpoint_changed: Condvar::new(),
            }),
            auth,
            agent: crate::transport::agent(),
            vocabularies,
            steps: chat::STEPS,
        })
    }

    pub fn run(&self) {
        let _teardown = Teardown(&self.stopped);
        while !self.stopped.load(Ordering::SeqCst) {
            for task in tasks::TASKS {
                tasks::run_task(self, task);
            }
            thread::sleep(PASS_INTERVAL);
        }
    }

    pub fn stop(&self) -> bool {
        self.lock().endpoints.close();
        self.state.endpoint_changed.notify_all();
        let was_running = !self.stopped.swap(true, Ordering::SeqCst);
        if was_running {
            info!("Stopped the runtime");
        }
        was_running
    }

    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    pub fn set_provider(&self, provider: config::Provider) {
        let mut shared = self.lock();
        let shipped = (shared.config.providers.iter_mut())
            .find(|shipped| shipped.key == provider.key)
            .expect("every provider key is shipped");
        *shipped = provider;
    }

    pub fn credentials(&self) -> &auth::Store {
        &self.auth
    }

    pub fn vocabulary(&self, name: &str) -> tokenizer::Result<Arc<Vocabulary>> {
        self.vocabularies.get(name)
    }

    pub fn history(&self) -> History {
        History::new(self.paths.data_dir().join(history::FILE))
    }

    pub fn catalog_entry(&self, id: &str) -> Option<CatalogEntry> {
        let mut shared = self.lock();
        let mut entry = shared.catalog.get(id)?.clone();
        if let Some(chat) = shared.open_chat(id) {
            entry.meta = chat.meta();
            entry.display_name = catalog::display_name(&entry.meta);
        }
        Some(entry)
    }

    fn store(&self, id: &str) -> Store {
        Store::new(&self.paths.chats_dir.join(id))
    }

    pub fn create_chat(&self, name: Option<String>) -> String {
        let mut shared = self.lock();
        let chat = shared.new_chat(Chat { context_item_index: Some(Default::default()), ..Chat::new(name) });
        let id = chat.id.clone();
        let chat = shared.opening(chat);
        shared.registered_chats.insert(id.clone(), chat);
        drop(shared);
        info!("Created chat {id}");
        id
    }

    pub fn create_temporary_chat(&self, name: Option<String>) -> String {
        let mut shared = self.lock();
        let chat = shared.new_chat(Chat::new(name));
        let id = chat.id.clone();
        shared.temporary_chat = Some(shared.opening(chat));
        drop(shared);
        info!("Created temporary chat {id}");
        id
    }

    pub fn discard_temporary_chat(&self, id: &str) -> Result<()> {
        let streaming = (self.lock().temporary_chat.as_ref()).is_some_and(|chat| chat.id == id && chat.streaming);
        if streaming {
            self.stop_running(id)?;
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

    pub fn start_open_chat(&self, id: &str) {
        let opening = id.to_owned();
        let opened = id.to_owned();
        self.spawn_worker(
            "open",
            move |runtime| runtime.load_chat(&opening, true),
            move |runtime, done| {
                let event = match done.unwrap_or(Err(Error::Panicked("open"))) {
                    Ok(view) => {
                        let view = Box::new(view.expect("an open asked for a view gets one"));
                        StreamEvent::Opened { chat_id: opened, view }
                    }
                    Err(error) => StreamEvent::OpenFailed { chat_id: opened, error },
                };
                runtime.lock().publish(event);
            },
        );
    }

    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        self.load_chat(id, false)?;
        self.lock().open_chat(id).cloned().ok_or(Error::ChatNotLoaded)
    }

    fn load_chat(&self, id: &str, viewed: bool) -> Result<Option<ChatView>> {
        let reopened = |runtime: &Runtime| viewed.then(|| runtime.chat_view(id)).transpose();
        if self.normalize_if_open(id)? {
            return reopened(self);
        }
        while self.lock().closing(id) {
            thread::sleep(SWEEP_POLL);
        }
        let path = self.migrate_chat(id)?;
        let chats_dir = &self.paths.chats_dir;
        let config = self.lock().config.clone();
        let mut chat = match Chat::load(&path, &config) {
            Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
            result => result?,
        };
        accounts::adopt_chat_key(&self.auth, &mut chat, &config)?;
        let journaled = chat::journal_length(&path)? > 0;
        chat.prompt_total = self.recorded_prompt_total(&chat)?;
        let view = viewed.then(|| ChatView::new(&chat, &config, false));
        {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.open_chat(id).is_some() {
                drop(guard);
                self.normalize_if_open(id)?;
                return reopened(self);
            }
            if !path.exists() {
                return Err(Error::ChatNotFound);
            }
            catalog::catalog_chat(chats_dir, &mut shared.catalog, id)?;
            if journaled {
                shared.journals.entry(id.to_owned()).or_insert_with(Instant::now);
            }
            let chat = shared.opening(chat);
            shared.registered_chats.insert(id.to_owned(), chat);
            info!("Opened chat {id}");
        }
        self.start_connection_metadata_refresh(id);
        Ok(view)
    }

    fn normalize_if_open(&self, id: &str) -> Result<bool> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        if shared.open_chat(id).is_none() {
            return Ok(false);
        }
        self.normalize_open_chat(shared, id)?;
        Ok(true)
    }

    pub fn close_chat(&self, id: &str) -> Result<bool> {
        let mut guard = self.lock();
        let shared = &mut *guard;
        if shared.open_chat(id).is_some_and(|chat| chat.streaming) {
            return Err(Error::ClosingWhileStreaming);
        }
        if shared.is_temporary(id) {
            shared.temporary_chat = None;
            info!("Discarded temporary chat {id}");
            return Ok(false);
        }
        let Some(chat) = shared.registered_chats.get(id) else {
            return Ok(false);
        };
        if chat.unwritten() {
            self.save(shared, id)?;
        }
        let closed = shared.registered_chats.remove(id).expect("the chat is open");
        if shared.journals.remove(id).is_some() {
            self.start_merge(shared, id);
        }
        self.start_sweep(shared, closed);
        let merging = shared.merging.iter().any(|merging| merging == id);
        drop(guard);
        info!("Closed chat {id}");
        Ok(merging)
    }

    fn start_sweep(&self, shared: &mut Shared, closed: Chat) {
        let id = closed.id.clone();
        let swept = id.clone();
        self.spawn_worker(
            "sweep",
            move |runtime| {
                let mut closed = closed;
                let store = runtime.store(&closed.id);
                if let Err(failure) = context::sweep_chat_context_store(&store, &mut closed, CONTEXT_SWEEP_GRACE) {
                    error!("Could not sweep the context store of closed chat {}: {}", closed.id, Chain(&failure));
                }
            },
            move |runtime, _| runtime.lock().sweeping.retain(|sweeping| *sweeping != swept),
        );
        shared.sweeping.push(id);
    }

    pub fn wait_for_sweeps(&self) {
        while !self.lock().sweeping.is_empty() {
            thread::sleep(SWEEP_POLL);
        }
    }

    pub fn saving(&self) -> Vec<String> {
        let shared = self.lock();
        shared.merging.iter().chain(&shared.sweeping).chain(&shared.migrating).cloned().collect()
    }

    fn save(&self, shared: &mut Shared, id: &str) -> Result<()> {
        let chat = shared.registered_chats.get_mut(id).ok_or(Error::ChatNotLoaded)?;
        if catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, chat)? {
            shared.journals.insert(id.to_owned(), Instant::now());
        }
        Ok(())
    }

    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let dir = self.paths.chats_dir.join(id);
        if !dir.is_dir() {
            return Err(Error::ChatNotFound);
        }
        let deletable = |shared: &Shared| if shared.closing(id) { Err(Error::ChatSaving) } else { Ok(()) };
        let streaming = {
            let shared = self.lock();
            deletable(&shared)?;
            shared.registered_chats.get(id).is_some_and(|chat| chat.streaming)
        };
        if streaming {
            self.stop_running(id)?;
        }
        let mut shared = self.lock();
        deletable(&shared)?;
        shared.registered_chats.remove(id);
        shared.catalog.remove(id);
        shared.journals.remove(id);
        fs::remove_dir_all(&dir).map_err(io_error(&dir))?;
        info!("Deleted chat {id}");
        Ok(())
    }

    pub fn with_chat<R>(&self, id: &str, f: impl FnOnce(&mut Chat) -> R) -> Result<R> {
        let mut shared = self.lock();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(f(chat))
    }

    fn persist_record(&self, shared: &mut Shared, chat_id: &str, message_id: &str, snapshot: &Snapshot) -> Result<()> {
        if shared.is_temporary(chat_id) {
            return Ok(());
        }
        let chat = shared.registered_chats.get_mut(chat_id).ok_or(Error::ChatNotLoaded)?;
        context::persist_context_record(&self.store(chat_id), chat, message_id, snapshot)?;
        Ok(())
    }

    fn change_chat<R>(
        &self,
        id: &str,
        change: impl FnOnce(&mut Chat) -> chat::Result<R>,
        save: impl FnOnce(&R) -> bool,
    ) -> Result<R> {
        self.change_chat_locked(&mut self.lock(), id, change, save)
    }

    fn change_chat_locked<R>(
        &self,
        shared: &mut Shared,
        id: &str,
        change: impl FnOnce(&mut Chat) -> chat::Result<R>,
        save: impl FnOnce(&R) -> bool,
    ) -> Result<R> {
        let temporary = shared.is_temporary(id);
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        let result = change(chat)?;
        if save(&result) && !temporary {
            self.save(shared, id)?;
        }
        Ok(result)
    }

    pub fn unregister_turn(&self, chat_id: &str, turn_id: &str) -> Result<Turn> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.check_streamable()?;
                chat.unregister_turn(turn_id)
            },
            |_| true,
        )
    }

    pub fn unregister_turns(&self, chat_id: &str, turn_ids: &[&str]) -> Result<Vec<String>> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.check_streamable()?;
                Ok(chat.unregister_turns(turn_ids))
            },
            |deleted| !deleted.is_empty(),
        )
    }

    pub fn move_turn(&self, chat_id: &str, turn_id: &str, index: usize) -> Result<TurnView> {
        let mut shared = self.lock();
        let (view, copies) = self.change_chat_locked(
            &mut shared,
            chat_id,
            |chat| {
                chat.check_streamable()?;
                let (moved, copies) = chat.move_turn(turn_id, index)?;
                Ok((view_turn(chat, &moved)?, copies))
            },
            |_| true,
        )?;
        if !shared.is_temporary(chat_id) {
            let store = self.store(chat_id);
            for (original, copy) in &copies {
                if let Err(failure) = context::copy_context_record(&store, original, copy) {
                    error!(
                        "Could not copy the context record of message {} to its moved copy {} in chat {chat_id}: {}",
                        original.message_id,
                        copy.message_id,
                        Chain(&failure)
                    );
                }
            }
        }
        Ok(view)
    }

    pub fn switch_leaf(&self, chat_id: &str, turn_id: Option<&str>) -> Result<()> {
        let streaming = self.with_chat(chat_id, |chat| {
            turn_id.map(|id| chat.find_turn(id)).transpose()?;
            Ok::<_, chat::Error>(chat.streaming)
        })??;
        if streaming {
            self.stop_running(chat_id)?;
        }
        self.change_chat(chat_id, |chat| chat.switch_leaf(turn_id), |_| true)
    }

    fn stop_running(&self, chat_id: &str) -> Result<()> {
        match self.stop_streaming(chat_id) {
            Err(Error::NotStreaming) => Ok(()),
            result => result,
        }
    }

    pub fn restart_chat(&self, chat_id: &str) -> Result<()> {
        self.stop_running(chat_id)?;
        let config = self.config();
        self.change_chat(chat_id, |chat| chat.restart(&config), |_| true)
    }

    pub fn set_tree_view(&self, chat_id: &str, kind: TreeViewKind) -> Result<()> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.set_tree_view(kind);
                Ok(())
            },
            |_| true,
        )
    }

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

    pub fn clear_label(&self, chat_id: &str, turn_id: &str) -> Result<()> {
        self.change_chat(chat_id, |chat| chat.clear_label(turn_id), |_| true)
    }

    pub fn fork_chat(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        let fork = Chat { context_item_index: Some(Default::default()), ..chat.fork(turn_id)? };
        let id = fork.id.clone();
        let fork = shared.opening(fork);
        shared.registered_chats.insert(id.clone(), fork);
        self.save(shared, &id)?;
        info!("Forked chat {chat_id} at turn {turn_id} into chat {id}");
        Ok(id)
    }

    pub fn add_message(&self, chat_id: &str, role: Role, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.check_streamable()?;
        let content = apply_context_formatting(chat.context_template(&config)?, content, false);
        let message = HumanMessage::with_participant(role, chat::participant(chat, &config, role), content);
        let turn = Turn::new(Message::Human(message));
        let turn_id = turn.id.clone();
        chat.register_turn(turn);
        Ok(view_turn(chat, &turn_id)?)
    }

    pub fn edit_message(&self, chat_id: &str, message_id: &str, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.edit_message(&config, message_id, content)?;
        Ok(view_turn(chat, &message_turn(chat, message_id)?)?)
    }

    pub fn edit_reasoning(&self, chat_id: &str, message_id: &str, reasoning: &str) -> Result<TurnView> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.edit_reasoning(message_id, reasoning.to_owned())?;
                view_turn(chat, &message_turn(chat, message_id)?)
            },
            |_| false,
        )
    }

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

    pub fn swipe_turn(&self, chat_id: &str, turn_id: &str, direction: Direction) -> Result<TurnView> {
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

    pub fn delete_message(&self, chat_id: &str, message_id: &str) -> Result<MessageDeletion> {
        self.change_chat(
            chat_id,
            |chat| {
                chat.check_streamable()?;
                let turn = message_turn(chat, message_id)?;
                let deleted = chat.delete_message(message_id)?;
                let view = (!deleted).then(|| view_turn(chat, &turn)).transpose()?;
                Ok(MessageDeletion { id: turn, deleted, turn: view })
            },
            |_| true,
        )
    }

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

    fn change_settings<R>(
        &self,
        chat_id: &str,
        change: impl FnOnce(&mut Chat, &mut Config) -> chat::Result<R>,
    ) -> Result<R> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let temporary = shared.is_temporary(chat_id);
        let mut chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?.clone();
        let mut config = shared.config.clone();
        let result = change(&mut chat, &mut config)?;
        if config != shared.config {
            config.save(&self.paths.config_file)?;
            shared.config = config;
        }
        if temporary {
            shared.temporary_chat = Some(chat);
        } else {
            let open = shared.registered_chats.get_mut(chat_id).expect("the chat is open");
            *open = chat;
            self.save(shared, chat_id)?;
        }
        Ok(result)
    }

    pub fn update_chat_settings(&self, chat_id: &str, patch: &SettingsPatch) -> Result<GreetingChange> {
        self.change_settings(chat_id, |chat, config| {
            let only = match chat.turns.as_slice() {
                [turn] => Some(turn.id.clone()),
                _ => None,
            };
            let empty = chat.turns.is_empty();
            chat.update_settings(config, patch)?;
            let removed = only.filter(|id| chat.find_turn(id).is_err());
            let seeded = (chat.turns.first()).filter(|_| empty || removed.is_some()).map(|turn| TurnView::new(turn, 0));
            Ok(GreetingChange { removed, seeded })
        })
    }

    pub fn save_preset(&self, chat_id: &str, kind: Kind) -> Result<()> {
        self.change_settings(chat_id, |chat, config| chat.save_preset(config, kind))?;
        info!("Saved chat {chat_id}'s {kind:?} settings into its preset");
        Ok(())
    }

    pub fn save_preset_as(&self, chat_id: &str, kind: Kind, name: &str) -> Result<String> {
        let saved = self.change_settings(chat_id, |chat, config| chat.save_preset_as(config, kind, name))?;
        info!("Created library item {kind:?} {saved:?} from chat {chat_id}");
        Ok(saved)
    }

    pub fn rename_preset(&self, kind: Kind, name: &str, new_name: &str) -> Result<String> {
        self.save_library_object(kind, Some(name), new_name, &Map::new())
    }

    pub fn delete_preset(&self, kind: Kind, name: &str) -> Result<()> {
        let referent = Referent::Preset(kind, name.to_owned());
        self.propagate(referent, Op::Delete, |_, _| Ok(())).map(drop)
    }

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

    pub fn update_lore_entry(&self, book: &str, index: usize, values: &Map<String, Value>) -> Result<()> {
        self.change_config(|config| config.update_lore_entry(book, index, values))?;
        info!("Updated entry {index} of lore book {book:?}");
        Ok(())
    }

    pub fn import_item(&self, body: &[u8]) -> Result<(Kind, String)> {
        let (kind, name) = self.change_config(|config| config.import_item(body))?;
        info!("Imported library item {kind:?} {name:?}");
        Ok((kind, name))
    }

    pub fn export_item(&self, kind: Kind, name: &str, path: &Path) -> Result<()> {
        let text = self.lock().config.export_item(kind, name)?;
        write_atomic_unique(path, &text)?;
        info!("Exported library item {kind:?} {name:?} to {}", path.display());
        Ok(())
    }

    pub fn update_ui(&self, values: &Map<String, Value>) -> Result<()> {
        self.change_config(|config| config.update_ui(values))
    }

    fn change_config<R, E: Into<Error>>(
        &self,
        change: impl FnOnce(&mut Config) -> std::result::Result<R, E>,
    ) -> Result<R> {
        self.commit_config(&mut self.lock(), change)
    }

    fn commit_config<R, E: Into<Error>>(
        &self,
        shared: &mut Shared,
        change: impl FnOnce(&mut Config) -> std::result::Result<R, E>,
    ) -> Result<R> {
        let mut config = shared.config.clone();
        let result = change(&mut config).map_err(Into::into)?;
        config.save(&self.paths.config_file)?;
        shared.config = config;
        Ok(result)
    }

    pub fn update_defaults(&self, patch: &SettingsPatch) -> Result<()> {
        self.change_config(|config| config.update_defaults(patch))
    }

    pub fn save_default_preset(&self, kind: Kind) -> Result<()> {
        self.change_config(|config| config.save_default_preset(kind))?;
        info!("Saved the chat defaults' {kind:?} settings into its preset");
        Ok(())
    }

    pub fn save_default_preset_as(&self, kind: Kind, name: &str) -> Result<String> {
        let saved = self.change_config(|config| config.save_default_preset_as(kind, name))?;
        info!("Created library item {kind:?} {saved:?} from the chat defaults");
        Ok(saved)
    }

    pub fn save_library_object(
        &self,
        kind: Kind,
        name: Option<&str>,
        new_name: &str,
        values: &Map<String, Value>,
    ) -> Result<String> {
        let Some(name) = name else {
            let saved = self.change_config(|config| config.create_item(kind, None, new_name, values))?;
            info!("Created library item {kind:?} {saved:?}");
            return Ok(saved);
        };
        let referent = Referent::Preset(kind, name.to_owned());
        self.propagate(referent, Op::Rename(new_name.to_owned()), |config, saved| {
            config.update_item(kind, saved, values)
        })
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.state.lock()
    }

    fn handle(&self) -> Runtime {
        Runtime {
            paths: self.paths.clone(),
            stopped: Arc::clone(&self.stopped),
            state: Arc::clone(&self.state),
            auth: Arc::clone(&self.auth),
            agent: self.agent.clone(),
            vocabularies: Arc::clone(&self.vocabularies),
            steps: self.steps,
        }
    }

    fn weak_state(&self) -> Weak<State> {
        Arc::downgrade(&self.state)
    }
}
