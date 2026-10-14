mod accounts;
mod catalog;
mod dialog;
mod error;
mod generation;
mod history;
mod inspection;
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
mod writer;

use std::collections::{HashMap, HashSet};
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
use crate::files::{io_error, write_atomic_unique};
use crate::prompt::apply_context_formatting;
use crate::report::Chain;
use crate::tokenizer::{self, Vocabularies, Vocabulary};
use crate::view::{BranchView, ChatView, GreetingChange, TurnView};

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
use writer::Rewrite;

const PASS_INTERVAL: Duration = Duration::from_millis(100);
const SAVING_POLL: Duration = Duration::from_millis(5);
const BATCH: (usize, usize) = (256, 8192);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branching {
    Delete(Vec<String>),
    DeleteSwipe(String),
    Move(Vec<String>, usize),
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
    closed: HashMap<String, Chat>,
    rewrites: Vec<Rewrite>,
    cleanups: Vec<String>,
    writing: Vec<String>,
    sweeping: Vec<String>,
    migrating: Vec<String>,
    loading: Vec<String>,
    failing: HashSet<String>,
    unswept: HashSet<String>,
    aliases: HashMap<String, String>,
    next_write: Instant,
    openings: u64,
    requests: u64,
    stops: HashMap<u64, Arc<AtomicBool>>,
    generation_stops: HashMap<String, Arc<AtomicBool>>,
    endpoints: transport::Endpoints,
    context_gc_last_run: Option<Instant>,
    providers: provider::ProviderState,
    stream_events: Option<Sender<StreamEvent>>,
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
        self.busy(id)
            || self.rewrites.iter().any(|rewrite| rewrite.failed && self.resolve(&rewrite.id) == self.resolve(id))
    }

    fn busy(&self, id: &str) -> bool {
        let id = self.resolve(id);
        self.closed.contains_key(&id)
            || (self.writing.iter().chain(&self.sweeping).chain(&self.migrating)).any(|other| self.resolve(other) == id)
    }

    fn streams(&self) -> bool {
        self.registered_chats.values().chain(&self.temporary_chat).any(|chat| chat.streaming)
    }

    fn resolve(&self, id: &str) -> String {
        self.aliases.get(id).map_or(id, String::as_str).to_owned()
    }

    fn queued_rewrites(&self, id: &str) -> Vec<Rewrite> {
        (self.rewrites.iter()).filter(|rewrite| self.resolve(&rewrite.id) == id).cloned().collect()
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
    writer: Mutex<()>,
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

fn normalize_open_chat(shared: &mut Shared, id: &str) {
    let config = &shared.config;
    if let Some(chat) = shared.temporary_chat.as_mut().filter(|chat| chat.id == id) {
        chat.state.normalize(config);
    } else if let Some(chat) = shared.registered_chats.get_mut(id) {
        chat.normalize_state(config);
    }
}

fn ids(ids: &[String]) -> Vec<&str> {
    ids.iter().map(String::as_str).collect()
}

type Opened = (Option<ChatView>, String, Option<(u64, chat::Reader)>);

fn message_turn(chat: &Chat, message_id: &str) -> chat::Result<String> {
    Ok(chat.message_turn(message_id)?.id.clone())
}

struct Loading<'a> {
    runtime: &'a Runtime,
    id: String,
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.runtime.lock().loading.retain(|loading| *loading != self.id);
    }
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
        let catalog = catalog::scan(&paths.chats_dir, |_| None)?;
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
                    closed: HashMap::new(),
                    rewrites: Vec::new(),
                    cleanups: Vec::new(),
                    writing: Vec::new(),
                    sweeping: Vec::new(),
                    migrating: Vec::new(),
                    loading: Vec::new(),
                    failing: HashSet::new(),
                    unswept: HashSet::new(),
                    aliases: HashMap::new(),
                    next_write: Instant::now() + writer::WRITE_INTERVAL,
                    openings: 0,
                    requests: 0,
                    stops: HashMap::new(),
                    generation_stops: HashMap::new(),
                    endpoints: transport::Endpoints::default(),
                    context_gc_last_run: None,
                    providers: provider::ProviderState::default(),
                    stream_events: None,
                }),
                endpoint_changed: Condvar::new(),
                writer: Mutex::new(()),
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

    fn chat_path(&self, shared: &Shared, chat: &Chat) -> PathBuf {
        let listed = shared.catalog.get(&chat.id).map(|entry| entry.path.clone());
        let file = listed.filter(|path| path.extension().is_some_and(|extension| extension == "db"));
        file.unwrap_or_else(|| self.paths.chats_dir.join(chat::file_name(chat.time_created, &chat.id)))
    }

    pub fn create_chat(&self, name: Option<String>) -> String {
        let mut shared = self.lock();
        let chat = shared.new_chat(Chat::new(name));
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

    pub fn start_open_chat(&self, id: &str, rows: usize) {
        let opening = id.to_owned();
        let requested = id.to_owned();
        self.spawn_worker(
            "open",
            move |runtime| runtime.load_chat(&opening, true, rows),
            move |runtime, done| {
                let (event, rest) = match done.unwrap_or(Err(Error::Panicked("open"))) {
                    Ok((view, id, rest)) => {
                        let view = Box::new(view.expect("an open asked for a view gets one"));
                        let rest = rest.map(|rest| (id.clone(), rest));
                        (StreamEvent::Opened { chat_id: requested, id, view }, rest)
                    }
                    Err(error) => (StreamEvent::OpenFailed { chat_id: requested, error }, None),
                };
                runtime.lock().publish(event);
                if let Some((id, (opening, reader))) = rest {
                    runtime.start_load(id, opening, reader);
                }
            },
        );
    }

    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        let (_, id, rest) = self.load_chat(id, false, usize::MAX)?;
        if let Some((opening, reader)) = rest
            && let Err(error) = self.load_rest(&id, opening, reader)
        {
            return Err(self.fail_load(&id, opening, error).unwrap_or(Error::ChatNotLoaded));
        }
        while self.lock().open_chat(&id).is_some_and(|chat| chat.unloaded.is_some()) {
            thread::sleep(SAVING_POLL);
        }
        self.lock().open_chat(&id).cloned().ok_or(Error::ChatNotLoaded)
    }

    fn start_load(&self, id: String, opening: u64, reader: chat::Reader) {
        let loading = id.clone();
        self.spawn_worker(
            "load",
            move |runtime| runtime.load_rest(&loading, opening, reader),
            move |runtime, loaded| {
                let error = match loaded {
                    Some(Ok(())) => return,
                    Some(Err(error)) => error,
                    None => Error::Panicked("load"),
                };
                if let Some(error) = runtime.fail_load(&id, opening, error) {
                    runtime.lock().publish(StreamEvent::LoadFailed { chat_id: id, error });
                }
            },
        );
    }

    fn load_rest(&self, id: &str, opening: u64, mut reader: chat::Reader) -> Result<()> {
        let loading = |chat: &&mut Chat| chat.opening == opening && chat.unloaded.is_some();
        while let Some(batch) = reader.next(reader.read().clamp(BATCH.0, BATCH.1))? {
            let mut shared = self.lock();
            let Some(chat) = shared.registered_chats.get_mut(id).filter(loading) else {
                return Ok(());
            };
            chat.merge(batch);
            shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
        }
        loop {
            let mut shared = self.lock();
            let snapshot = |chat: &mut Chat| (chat.revision(), Arc::clone(&chat.turns), chat.state.leaf.clone());
            let Some((revision, read, leaf)) = shared.registered_chats.get_mut(id).filter(loading).map(snapshot) else {
                return Ok(());
            };
            drop(shared);
            let finished = chat::Finished::new(&reader, read, leaf.as_deref())?;
            let mut shared = self.lock();
            let Some(chat) = shared.registered_chats.get_mut(id).filter(loading) else {
                return Ok(());
            };
            if chat.revision() == revision {
                let read = chat.land_load(finished);
                shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
                drop(shared);
                drop(read);
                info!("Loaded chat {id}: {} turns", reader.read());
                return Ok(());
            }
        }
    }

    fn fail_load(&self, id: &str, opening: u64, error: Error) -> Option<Error> {
        let mut guard = self.lock();
        let shared = &mut *guard;
        if !shared.registered_chats.get(id).is_some_and(|chat| chat.opening == opening) {
            return None;
        }
        let chat = shared.registered_chats.remove(id).expect("the chat is open");
        error!("Could not load chat {id}: {}", Chain(&error));
        let name = catalog::display_name(&chat.meta());
        self.put_away(shared, chat);
        Some(Error::NotLoaded { chat: name, source: Box::new(error) })
    }

    fn load_chat(&self, id: &str, viewed: bool, rows: usize) -> Result<Opened> {
        let reopened =
            |runtime: &Runtime, id: String| Ok((viewed.then(|| runtime.chat_view(&id)).transpose()?, id, None));
        let id = self.lock().resolve(id);
        if self.normalize_if_open(&id) {
            return reopened(self, id);
        }
        loop {
            let mut shared = self.lock();
            if !shared.closing(&id) {
                shared.loading.push(id.clone());
                break;
            }
            drop(shared);
            thread::sleep(SAVING_POLL);
        }
        let _loading = Loading { runtime: self, id: id.clone() };
        let (path, id) = self.migrate_chat(&id)?;
        let (config, queued) = {
            let shared = self.lock();
            (shared.config.clone(), shared.queued_rewrites(&id))
        };
        let amend =
            |state: &mut chat::State| queued.iter().fold(false, |changed, rewrite| (rewrite.apply)(state) | changed);
        let (mut chat, reader) = match Chat::open(&path, &config, rows, amend) {
            Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
            result => result?,
        };
        accounts::adopt_chat_key(&self.auth, &mut chat, &config)?;
        chat.prompt_total = self.recorded_prompt_total(&chat, &path)?;
        let view = viewed.then(|| ChatView::new(&chat, &config, false));
        let opening;
        {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.open_chat(&id).is_some() {
                drop(guard);
                self.normalize_if_open(&id);
                return reopened(self, id);
            }
            if !path.exists() {
                return Err(Error::ChatNotFound);
            }
            let rewrites = shared.queued_rewrites(&id);
            let later = rewrites.iter().filter(|rewrite| !queued.iter().any(|applied| applied.same(rewrite)));
            if later.fold(false, |changed, rewrite| (rewrite.apply)(&mut chat.state) | changed) {
                chat.normalize_state(&shared.config);
                chat.unsaved.change_state();
            }
            shared.rewrites.retain(|pending| !rewrites.iter().any(|rewrite| rewrite.same(pending)));
            let chat = shared.opening(chat);
            opening = chat.opening;
            shared.registered_chats.insert(id.clone(), chat);
            info!("Opened chat {id}");
        }
        self.start_connection_metadata_refresh(&id);
        Ok((view, id, reader.map(|reader| (opening, reader))))
    }

    fn normalize_if_open(&self, id: &str) -> bool {
        let mut shared = self.lock();
        let shared = &mut *shared;
        if shared.open_chat(id).is_none() {
            return false;
        }
        normalize_open_chat(shared, id);
        true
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
        let Some(chat) = shared.registered_chats.remove(id) else {
            return Ok(false);
        };
        let pending = self.put_away(shared, chat);
        drop(guard);
        info!("Closed chat {id}");
        Ok(pending)
    }

    fn put_away(&self, shared: &mut Shared, mut chat: Chat) -> bool {
        let id = chat.id.clone();
        let pending = chat.unwritten() || shared.writing.contains(&id);
        if pending {
            chat.prompt_total = None;
            let entry = catalog::entry(chat.meta(), self.chat_path(shared, &chat), shared.catalog.get(&id));
            shared.catalog.insert(id.clone(), entry);
            shared.closed.insert(id, chat);
        } else {
            shared.cleanups.push(id);
        }
        pending
    }

    pub fn saving(&self) -> Vec<String> {
        self.pending(|rewrite| rewrite.failed)
    }

    pub fn unwritten(&self) -> Vec<String> {
        self.pending(|_| true)
    }

    fn pending(&self, counted: impl Fn(&Rewrite) -> bool) -> Vec<String> {
        let shared = self.lock();
        let rewrites = shared.rewrites.iter().filter(|rewrite| counted(rewrite)).map(|rewrite| &rewrite.id);
        let mut pending: Vec<String> = shared.closed.keys().chain(rewrites).chain(&shared.migrating).cloned().collect();
        pending.sort_unstable();
        pending.dedup();
        pending
    }

    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let id = self.lock().resolve(id);
        let (path, file) = {
            let shared = self.lock();
            let entry = shared.catalog.get(&id);
            let file = entry.map(|entry| {
                self.paths.chats_dir.join(chat::file_name(entry.meta.time_created, &chat::migrated_id(&id)))
            });
            (entry.map_or_else(|| self.paths.chats_dir.join(&id), |entry| entry.path.clone()), file)
        };
        let deletable = |shared: &Shared| if shared.closing(&id) { Err(Error::ChatSaving) } else { Ok(()) };
        deletable(&self.lock())?;
        if !path.exists() {
            return Err(Error::ChatNotFound);
        }
        let streaming = {
            let shared = self.lock();
            deletable(&shared)?;
            shared.registered_chats.get(&id).is_some_and(|chat| chat.streaming)
        };
        if streaming {
            self.stop_running(&id)?;
        }
        let mut guard = self.lock();
        let shared = &mut *guard;
        deletable(shared)?;
        shared.registered_chats.remove(&id);
        shared.catalog.remove(&id);
        shared.cleanups.retain(|cleanup| *cleanup != id);
        shared.unswept.remove(&id);
        shared.failing.remove(&id);
        let aliases = &shared.aliases;
        shared.rewrites.retain(|rewrite| aliases.get(&rewrite.id).unwrap_or(&rewrite.id) != &id);
        if path.is_dir() {
            fs::remove_dir_all(&path).map_err(io_error(&path))?;
        }
        for file in std::iter::once(&path).chain(&file).filter(|file| !file.is_dir()) {
            chat::remove_files(file).map_err(io_error(file))?;
        }
        info!("Deleted chat {id}");
        Ok(())
    }

    pub fn with_chat<R>(&self, id: &str, f: impl FnOnce(&mut Chat) -> R) -> Result<R> {
        let mut shared = self.lock();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(f(chat))
    }

    fn change_chat<R>(&self, id: &str, change: impl FnOnce(&mut Chat) -> chat::Result<R>) -> Result<R> {
        let mut shared = self.lock();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(change(chat)?)
    }

    pub fn branch(&self, chat_id: &str, branching: &Branching) -> Result<BranchView> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            let branched = match branching {
                Branching::Delete(turns) => chat.delete_turns(&ids(turns))?,
                Branching::DeleteSwipe(message) => chat.delete_message(message)?,
                Branching::Move(turns, index) => chat.move_turns(&ids(turns), *index)?,
            };
            BranchView::new(chat, branched)
        })
    }

    pub fn start_branch(&self, chat_id: &str, branching: Branching) -> u64 {
        let chat_id = chat_id.to_owned();
        self.start_request("branch", move |runtime| {
            Ok(Answer::Branched(Box::new(runtime.branch(&chat_id, &branching)?)))
        })
    }

    pub fn switch_leaf(&self, chat_id: &str, turn_id: Option<&str>) -> Result<()> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            chat.switch_leaf(turn_id)
        })
    }

    fn stop_running(&self, chat_id: &str) -> Result<()> {
        match self.stop_streaming(chat_id) {
            Err(Error::NotStreaming) => Ok(()),
            result => result,
        }
    }

    pub fn restart_chat(&self, chat_id: &str) -> Result<()> {
        let config = self.config();
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            chat.restart(&config)
        })
    }

    pub fn set_tree_view(&self, chat_id: &str, kind: TreeViewKind) -> Result<()> {
        self.change_chat(chat_id, |chat| {
            chat.set_tree_view(kind);
            Ok(())
        })
    }

    pub fn label_turn(&self, chat_id: &str, turn_id: &str, label: &str) -> Result<String> {
        self.change_chat(chat_id, |chat| {
            chat.label_turn(turn_id, label)?;
            Ok(label.trim().to_owned())
        })
    }

    pub fn clear_label(&self, chat_id: &str, turn_id: &str) -> Result<()> {
        self.change_chat(chat_id, |chat| chat.clear_label(turn_id))
    }

    pub fn fork_chat(&self, chat_id: &str, turn_id: &str) -> Result<String> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        let mut fork = chat.fork(turn_id)?;
        fork.unsaved.change_state();
        let id = fork.id.clone();
        let fork = shared.opening(fork);
        shared.registered_chats.insert(id.clone(), fork);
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
        self.change_chat(chat_id, |chat| {
            chat.edit_reasoning(message_id, reasoning.to_owned())?;
            view_turn(chat, &message_turn(chat, message_id)?)
        })
    }

    pub fn toggle_turn(&self, chat_id: &str, turn_id: &str) -> Result<TurnView> {
        self.change_chat(chat_id, |chat| {
            chat.toggle_turn(turn_id)?;
            view_turn(chat, turn_id)
        })
    }

    pub fn set_turns_enabled(&self, chat_id: &str, turn_ids: &[String], enabled: bool) -> Result<Vec<TurnView>> {
        self.change_chat(chat_id, |chat| {
            for id in turn_ids {
                chat.find_turn(id)?;
            }
            let mut changed = Vec::new();
            for id in turn_ids {
                if chat.find_turn(id)?.enabled != enabled {
                    chat.toggle_turn(id)?;
                    changed.push(view_turn(chat, id)?);
                }
            }
            Ok(changed)
        })
    }

    pub fn swipe_turn(&self, chat_id: &str, turn_id: &str, direction: Direction) -> Result<TurnView> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            match direction {
                Direction::Left => chat.cycle_turn_left(turn_id)?,
                Direction::Right => chat.cycle_turn_right(turn_id)?,
            }
            view_turn(chat, turn_id)
        })
    }

    pub fn rename_chat(&self, chat_id: &str, name: &str) -> Result<String> {
        self.change_chat(chat_id, |chat| {
            chat.rename(name)?;
            Ok(chat.name.clone().unwrap_or_default())
        })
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
        if shared.open_chat(chat_id).is_some_and(|open| open.state != chat.state) {
            chat.unsaved.change_state();
        }
        if config != shared.config {
            config.save(&self.paths.config_file)?;
            shared.config = config;
        }
        if temporary {
            shared.temporary_chat = Some(chat);
        } else {
            *shared.registered_chats.get_mut(chat_id).expect("the chat is open") = chat;
        }
        Ok(result)
    }

    pub fn update_chat_settings(&self, chat_id: &str, patch: &SettingsPatch) -> Result<GreetingChange> {
        self.change_settings(chat_id, |chat, config| {
            let only = (chat.item_count() == 1).then(|| chat.leaf().map(str::to_owned)).flatten();
            let empty = chat.leaf().is_none();
            chat.update_settings(config, patch)?;
            let removed = only.filter(|id| chat.leaf() != Some(id));
            let seeded = (chat.tail_turn()).filter(|_| empty || removed.is_some()).map(|turn| TurnView::new(turn, 0));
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
