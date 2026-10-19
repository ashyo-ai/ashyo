mod accounts;
mod catalog;
mod dialog;
mod error;
mod generation;
mod history;
mod inspection;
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
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{error, info};
use serde_json::{Map, Value};

use crate::auth;
use crate::chat::{self, Chat, HumanMessage, Message, Records, Role, SettingsPatch, Spot, Store, TreeViewKind, Turn};
use crate::config::{self, Config, ImportedItem, Kind};
use crate::files::{io_error, write_atomic_unique};
use crate::prompt::apply_context_formatting;
use crate::report::Chain;
use crate::rules::{self, Rules, chat_macros};
use crate::tokenizer::{self, Vocabularies, Vocabulary};
use crate::transport::Stop;
use crate::view::{BranchView, ChatView, GreetingChange, TurnView};

pub use catalog::{Catalog, CatalogEntry};
pub use dialog::DialogState;
pub use error::{Error, Result};
pub use history::{Entry as HistoryEntry, History, LIMIT as HISTORY_LIMIT};
pub use inspection::{Preview, Previewed};
pub use provider::{Connection, endpoint_label};
pub use streaming::{Generation, StreamEvent};
pub use transcript::Imported;
pub use transport::{Claim, Gate, Response};
pub use worker::{Answer, Fold, Notify, Saved, TreeRow};

pub(crate) use provider::{counted, learned, stored_count};

use references::{Op, Referent};
use uuid::Uuid;
use view::{changed, view_turn};
use writer::Rewrite;

const PASS_INTERVAL: Duration = Duration::from_millis(100);
const SAVING_POLL: Duration = Duration::from_millis(5);
const BATCH: (usize, usize) = (256, 8192);

fn typed(chat: &Chat, config: &Config, content: &str, role: Role) -> chat::Result<String> {
    let macros = chat_macros(chat, config);
    let content = Rules::of(&chat.state, config)?.stored(content, rules::target(role), false, &macros);
    Ok(apply_context_formatting(chat.context_template(config)?, &macros.expand(&content), false))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branching {
    Delete(Vec<Uuid>),
    DeleteSwipe(Uuid, Uuid),
    Move(Vec<Uuid>, usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Labelled {
    pub spot: Spot,
    pub turn: Option<TurnView>,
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
    loading: Vec<String>,
    failing: HashSet<String>,
    unswept: HashSet<String>,
    orphaned: HashSet<String>,
    next_write: Instant,
    openings: u64,
    requests: u64,
    stops: HashMap<u64, Stop>,
    generation_stops: HashMap<String, Arc<AtomicBool>>,
    generation_threads: HashMap<String, JoinHandle<()>>,
    endpoints: transport::Endpoints,
    context_gc_last_run: Option<Instant>,
    providers: provider::ProviderState,
    stream_events: Option<Sender<StreamEvent>>,
    revision: u64,
    checked: HashMap<String, view::Checked>,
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

    fn chat(&self, id: &str) -> Option<&Chat> {
        match &self.temporary_chat {
            Some(chat) if chat.id == id => Some(chat),
            _ => self.registered_chats.get(id),
        }
    }

    fn revise(&mut self) {
        self.revision += 1;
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
        self.busy(id) || self.rewrites.iter().any(|rewrite| rewrite.failed && rewrite.id == id)
    }

    fn busy(&self, id: &str) -> bool {
        self.closed.contains_key(id) || self.writing.iter().chain(&self.sweeping).any(|other| other == id)
    }

    fn streams(&self) -> bool {
        self.registered_chats.values().chain(&self.temporary_chat).any(|chat| chat.streaming)
    }

    fn queued_rewrites(&self, id: &str) -> Vec<Rewrite> {
        (self.rewrites.iter()).filter(|rewrite| rewrite.id == id).cloned().collect()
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
    folder_locks: Arc<[File]>,
    first_run: bool,
}

fn folder(path: &Path) -> &Path {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn create_dir(dir: &Path) -> Result<()> {
    Ok(fs::create_dir_all(dir).map_err(io_error(dir))?)
}

fn lock_folder(dir: &Path) -> Result<File> {
    let folder = File::open(dir).map_err(io_error(dir))?;
    match folder.try_lock() {
        Ok(()) => Ok(folder),
        Err(TryLockError::WouldBlock) => Err(Error::AlreadyRunning),
        Err(TryLockError::Error(error)) => Err(io_error(dir)(error).into()),
    }
}

fn lock_folders(dirs: [&Path; 2]) -> Result<Arc<[File]>> {
    let mut folders = Vec::new();
    for dir in dirs {
        let folder = fs::canonicalize(dir).map_err(io_error(dir))?;
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders.iter().map(|dir| lock_folder(dir)).collect()
}

fn normalize_open_chat(shared: &mut Shared, id: &str) {
    let config = &shared.config;
    if let Some(chat) = shared.temporary_chat.as_mut().filter(|chat| chat.id == id) {
        chat.state.normalize(config);
    } else if let Some(chat) = shared.registered_chats.get_mut(id) {
        chat.normalize_state(config);
    }
    shared.revise();
}

type Opened = (Option<ChatView>, Option<(u64, chat::Reader)>);

fn relabel(
    chat: &mut Chat,
    spot: &Spot,
    label: impl FnOnce(&mut Chat) -> chat::Result<Spot>,
) -> chat::Result<Labelled> {
    let (spot, turn) = changed(chat, spot.turn, label)?;
    Ok(Labelled { spot, turn: turn.was.is_some().then_some(turn) })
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
        create_dir(folder(&paths.config_file))?;
        create_dir(&paths.chats_dir)?;
        let folder_locks = lock_folders([folder(&paths.config_file), folder(&paths.chats_dir)])?;
        let first_run = !paths.config_file.exists();
        let config = Config::load(&paths.config_file)?;
        let auth = Arc::new(auth::Store::new(paths.credentials_file.clone()));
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
                    loading: Vec::new(),
                    failing: HashSet::new(),
                    unswept: HashSet::new(),
                    orphaned: HashSet::new(),
                    next_write: Instant::now() + writer::WRITE_INTERVAL,
                    openings: 0,
                    requests: 0,
                    stops: HashMap::new(),
                    generation_stops: HashMap::new(),
                    generation_threads: HashMap::new(),
                    endpoints: transport::Endpoints::default(),
                    context_gc_last_run: None,
                    providers: provider::ProviderState::default(),
                    stream_events: None,
                    revision: 0,
                    checked: HashMap::new(),
                }),
                endpoint_changed: Condvar::new(),
                writer: Mutex::new(()),
            }),
            auth,
            agent: crate::transport::agent(),
            vocabularies,
            folder_locks,
            first_run,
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
        let streams = std::mem::take(&mut self.lock().generation_threads);
        for stream in streams.into_values() {
            let _ = stream.join();
        }
        if was_running {
            info!("Stopped the runtime");
        }
        was_running
    }

    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    pub fn first_run(&self) -> bool {
        self.first_run
    }

    pub fn data_dir(&self) -> &Path {
        self.paths.data_dir()
    }

    pub fn set_provider(&self, provider: config::Provider) {
        let mut shared = self.lock();
        let shipped = (shared.config.providers.iter_mut())
            .find(|shipped| shipped.key == provider.key)
            .expect("every provider key is shipped");
        *shipped = provider;
        shared.revise();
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
        listed.unwrap_or_else(|| self.paths.chats_dir.join(chat::file_name(chat.time_created, &chat.id)))
    }

    pub(super) fn chat_records(&self, id: &str) -> Result<Option<Records>> {
        let path = {
            let shared = self.lock();
            shared.registered_chats.get(id).map(|chat| self.chat_path(&shared, chat))
        };
        Ok(path.map(|path| Store::new(path).records()).transpose()?.flatten())
    }

    fn listed_path(&self, id: &str) -> Result<PathBuf> {
        self.lock().catalog.get(id).map(|entry| entry.path.clone()).ok_or(Error::ChatNotFound)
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
                    Ok((view, rest)) => {
                        let view = Box::new(view.expect("an open asked for a view gets one"));
                        (StreamEvent::Opened { chat_id: requested.clone(), view }, rest)
                    }
                    Err(error) => (StreamEvent::OpenFailed { chat_id: requested.clone(), error }, None),
                };
                runtime.lock().publish(event);
                if let Some((opening, reader)) = rest {
                    runtime.start_load(requested, opening, reader);
                }
            },
        );
    }

    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        let (_, rest) = self.load_chat(id, false, usize::MAX)?;
        if let Some((opening, reader)) = rest
            && let Err(error) = self.load_rest(id, opening, reader)
        {
            return Err(self.fail_load(id, opening, error).unwrap_or(Error::ChatNotLoaded));
        }
        while self
            .lock()
            .open_chat(id)
            .is_some_and(|chat| chat.unloaded.as_ref().is_some_and(|unloaded| !unloaded.failed))
        {
            thread::sleep(SAVING_POLL);
        }
        self.lock().open_chat(id).cloned().ok_or(Error::ChatNotLoaded)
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
                runtime.fail_background_load(&id, opening, error);
            },
        );
    }

    fn load_rest(&self, id: &str, opening: u64, mut reader: chat::Reader) -> Result<()> {
        let loading = |chat: &Chat| chat.opening == opening && chat.unloaded.is_some();
        while let Some(batch) = reader.next(reader.read().clamp(BATCH.0, BATCH.1))? {
            let mut shared = self.lock();
            let Some(chat) = shared.registered_chats.get_mut(id).filter(|chat| loading(chat)) else {
                return Ok(());
            };
            chat.merge(batch);
            shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
        }
        while reader.branches(reader.read().clamp(BATCH.0, BATCH.1))? {
            if !self.lock().registered_chats.get(id).is_some_and(loading) {
                return Ok(());
            }
        }
        let count = reader.total;
        let finished = chat::Finished::new(reader)?;
        let writer = self.state.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut shared = self.lock();
        let Some(chat) = shared.registered_chats.get_mut(id).filter(|chat| loading(chat)) else {
            return Ok(());
        };
        let rest = chat.land_load(finished);
        shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
        drop((shared, writer, rest));
        info!("Loaded chat {id}: {count} turns");
        Ok(())
    }

    fn fail_background_load(&self, id: &str, opening: u64, error: Error) {
        let mut guard = self.lock();
        let shared = &mut *guard;
        let open = shared.registered_chats.get_mut(id).filter(|chat| chat.opening == opening);
        let Some(chat) = open.filter(|chat| chat.path_read() && chat.unloaded.is_some()) else {
            drop(guard);
            if let Some(error) = self.fail_load(id, opening, error) {
                self.lock().publish(StreamEvent::LoadFailed { chat_id: id.to_owned(), error });
            }
            return;
        };
        if let Some(unloaded) = &mut chat.unloaded {
            unloaded.failed = true;
        }
        error!("Could not load the other branches of chat {id}: {}", Chain(&error));
        let name = catalog::display_name(&chat.meta());
        let reason = error.to_string();
        let reason = if reason.ends_with('.') { reason } else { format!("{reason}.") };
        shared.publish(StreamEvent::BranchesFailed {
            chat_id: id.to_owned(),
            error: Error::BranchesNotLoaded { chat: name, reason },
        });
    }

    fn fail_load(&self, id: &str, opening: u64, error: Error) -> Option<Error> {
        let mut guard = self.lock();
        let shared = &mut *guard;
        if !shared.registered_chats.get(id).is_some_and(|chat| chat.opening == opening) {
            return None;
        }
        let mut chat = shared.registered_chats.remove(id).expect("the chat is open");
        if let Some(unloaded) = &mut chat.unloaded {
            unloaded.failed = true;
        }
        error!("Could not load chat {id}: {}", Chain(&error));
        let name = catalog::display_name(&chat.meta());
        self.put_away(shared, chat);
        Some(Error::NotLoaded { chat: name, source: Box::new(error) })
    }

    fn load_chat(&self, id: &str, viewed: bool, rows: usize) -> Result<Opened> {
        let reopened = |runtime: &Runtime| Ok((viewed.then(|| runtime.chat_view(id)).transpose()?, None));
        if self.normalize_if_open(id) {
            return reopened(self);
        }
        loop {
            let mut shared = self.lock();
            if !shared.closing(id) {
                shared.loading.push(id.to_owned());
                break;
            }
            drop(shared);
            thread::sleep(SAVING_POLL);
        }
        let _loading = Loading { runtime: self, id: id.to_owned() };
        let store = Store::new(self.listed_path(id)?);
        let (config, queued) = {
            let shared = self.lock();
            (shared.config.clone(), shared.queued_rewrites(id))
        };
        let amend =
            |state: &mut chat::State| queued.iter().fold(false, |changed, rewrite| (rewrite.apply)(state) | changed);
        let (mut chat, reader) = match Chat::open(&store, &config, rows, amend) {
            Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
            result => result?,
        };
        chat.prompt_total = self.recorded_prompt_total(&chat, &store)?;
        let view = viewed.then(|| ChatView::new(&chat, &config, false));
        let opening;
        {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.open_chat(id).is_some() {
                drop(guard);
                self.normalize_if_open(id);
                return reopened(self);
            }
            if !store.path().exists() {
                return Err(Error::ChatNotFound);
            }
            let rewrites = shared.queued_rewrites(id);
            let later = rewrites.iter().filter(|rewrite| !queued.iter().any(|applied| applied.same(rewrite)));
            if later.fold(false, |changed, rewrite| (rewrite.apply)(&mut chat.state) | changed) {
                chat.normalize_state(&shared.config);
                chat.unsaved.change_state();
            }
            shared.rewrites.retain(|pending| !rewrites.iter().any(|rewrite| rewrite.same(pending)));
            let chat = shared.opening(chat);
            opening = chat.opening;
            shared.registered_chats.insert(id.to_owned(), chat);
            shared.orphaned.insert(id.to_owned());
            info!("Opened chat {id}");
        }
        self.start_connection_metadata_refresh(id);
        Ok((view, reader.map(|reader| (opening, reader))))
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
        chat.close_load();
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
        let mut pending: Vec<String> = shared.closed.keys().chain(rewrites).cloned().collect();
        pending.sort_unstable();
        pending.dedup();
        pending
    }

    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let path = self.lock().catalog.get(id).map(|entry| entry.path.clone());
        let deletable = |shared: &Shared| if shared.closing(id) { Err(Error::ChatSaving) } else { Ok(()) };
        deletable(&self.lock())?;
        let Some(path) = path.filter(|path| path.exists()) else {
            return Err(Error::ChatNotFound);
        };
        let streaming = {
            let shared = self.lock();
            deletable(&shared)?;
            shared.registered_chats.get(id).is_some_and(|chat| chat.streaming)
        };
        if streaming {
            self.stop_running(id)?;
        }
        let mut guard = self.lock();
        let shared = &mut *guard;
        deletable(shared)?;
        shared.registered_chats.remove(id);
        shared.catalog.remove(id);
        shared.cleanups.retain(|cleanup| cleanup != id);
        shared.unswept.remove(id);
        shared.orphaned.remove(id);
        shared.failing.remove(id);
        shared.rewrites.retain(|rewrite| rewrite.id != id);
        Store::new(&path).remove_files().map_err(io_error(&path))?;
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
                Branching::Delete(turns) => chat.delete_turns(turns)?,
                Branching::DeleteSwipe(turn, message) => chat.delete_message(*turn, *message)?,
                Branching::Move(turns, index) => chat.move_turns(turns, *index)?,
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

    pub fn switch_leaf(&self, chat_id: &str, spot: Option<&Spot>) -> Result<()> {
        self.change_chat(chat_id, |chat| {
            chat.check_loaded()?;
            chat.switch_to(spot)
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
            chat.check_loaded()?;
            chat.restart(&config)
        })
    }

    pub fn set_tree_view(&self, chat_id: &str, kind: TreeViewKind) -> Result<()> {
        self.change_chat(chat_id, |chat| {
            chat.set_tree_view(kind);
            Ok(())
        })
    }

    pub fn label_turn(&self, chat_id: &str, spot: &Spot, label: &str) -> Result<Labelled> {
        self.change_chat(chat_id, |chat| relabel(chat, spot, |chat| chat.label_turn(spot, label)))
    }

    pub fn clear_label(&self, chat_id: &str, spot: &Spot) -> Result<Labelled> {
        self.change_chat(chat_id, |chat| relabel(chat, spot, |chat| chat.clear_label(spot)))
    }

    pub fn fork_chat(&self, chat_id: &str, spot: &Spot) -> Result<String> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        let mut fork = chat.fork(spot)?;
        fork.unsaved.change_state();
        let id = fork.id.clone();
        let fork = shared.opening(fork);
        shared.registered_chats.insert(id.clone(), fork);
        info!("Forked chat {chat_id} at turn {} into chat {id}", spot.turn);
        Ok(id)
    }

    pub fn add_message(&self, chat_id: &str, role: Role, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.check_streamable()?;
        let content = typed(chat, &config, content, role)?;
        let message = HumanMessage::with_participant(role, chat::participant(chat, &config, role), content);
        let turn = Turn::new(Message::Human(message));
        let turn_id = turn.id;
        chat.register_turn(turn);
        Ok(view_turn(chat, turn_id)?)
    }

    pub fn edit_message(&self, chat_id: &str, turn_id: Uuid, message_id: Uuid, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        Ok(changed(chat, turn_id, |chat| chat.edit_message(&config, turn_id, message_id, content))?.1)
    }

    pub fn edit_reasoning(&self, chat_id: &str, turn_id: Uuid, message_id: Uuid, reasoning: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        Ok(changed(chat, turn_id, |chat| chat.edit_reasoning(&config, turn_id, message_id, reasoning))?.1)
    }

    pub fn set_turns_enabled(&self, chat_id: &str, turn_ids: &[Uuid], enabled: bool) -> Result<Vec<TurnView>> {
        self.change_chat(chat_id, |chat| {
            for &id in turn_ids {
                chat.find_turn(id)?;
            }
            let mut changed = Vec::new();
            for &id in turn_ids {
                if chat.find_turn(chat.follow(id))?.enabled != enabled {
                    changed.push(view::changed(chat, id, |chat| chat.toggle_turn(id))?.1);
                }
            }
            Ok(changed)
        })
    }

    pub fn swipe_turn(&self, chat_id: &str, turn_id: Uuid, direction: Direction) -> Result<TurnView> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            let (_, view) = changed(chat, turn_id, |chat| match direction {
                Direction::Left => chat.cycle_turn_left(turn_id),
                Direction::Right => chat.cycle_turn_right(turn_id),
            })?;
            Ok(view)
        })
    }

    pub fn rename_chat(&self, chat_id: &str, name: &str) -> Result<String> {
        let name = chat::chat_name(name)?;
        let store = {
            let mut shared = self.lock();
            if let Some(chat) = shared.open_chat(chat_id) {
                chat.rename(&name)?;
                return Ok(name);
            }
            if shared.closing(chat_id) {
                return Err(Error::ChatSaving);
            }
            if shared.loading.iter().any(|loading| loading == chat_id) {
                return Err(Error::ChatOpening);
            }
            let listed = shared.catalog.get(chat_id).map(|entry| entry.path.clone());
            let Some(path) = listed.filter(|path| path.exists()) else {
                return Err(Error::ChatNotFound);
            };
            shared.writing.push(chat_id.to_owned());
            Store::new(path)
        };
        let renamed = store.rename(&name, chat::Timestamp::now());
        let stamp = catalog::stamp(store.path());
        let mut shared = self.lock();
        shared.writing.retain(|writing| writing != chat_id);
        let entry = catalog::entry_at(renamed?, store.path().to_owned(), stamp);
        for rewrite in shared.rewrites.iter_mut().filter(|rewrite| rewrite.id == chat_id) {
            rewrite.label.clone_from(&entry.display_name);
        }
        shared.catalog.insert(chat_id.to_owned(), entry);
        drop(shared);
        info!("Renamed chat {chat_id}");
        Ok(name)
    }

    fn change_settings<R>(
        &self,
        chat_id: &str,
        change: impl FnOnce(&mut Chat, &mut Config) -> chat::Result<R>,
    ) -> Result<R> {
        let mut shared = self.lock();
        let shared = &mut *shared;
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
        let open = shared.open_chat(chat_id).expect("the chat is open");
        chat.tally = std::mem::take(&mut open.tally);
        *open = chat;
        shared.revise();
        Ok(result)
    }

    pub fn update_chat_settings(&self, chat_id: &str, patch: &SettingsPatch) -> Result<GreetingChange> {
        self.change_settings(chat_id, |chat, config| {
            let only = (chat.item_count() == 1).then(|| chat.tail_turn().map(|turn| turn.id)).flatten();
            let empty = chat.leaf().is_none();
            chat.update_settings(config, patch)?;
            let removed = only.filter(|id| chat.tail_turn().is_none_or(|tail| tail.id != *id));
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

    pub fn send_lore_entry(&self, book: &str, index: usize, to: &str, moving: bool) -> Result<String> {
        let label = self.change_config(|config| config.send_lore_entry(book, index, to, moving))?;
        let sent = if moving { "Moved" } else { "Copied" };
        info!("{sent} entry {index} of lore book {book:?} to lore book {to:?}");
        Ok(label)
    }

    pub fn import_item(&self, stem: &str, body: &[u8], keep_scripts: bool) -> Result<ImportedItem> {
        let imported = self.change_config(|config| config.import_item(stem, body, keep_scripts))?;
        let ImportedItem { kind, name, notice } = &imported;
        match notice {
            Some(notice) => info!("Imported library item {kind:?} {name:?}: {notice}"),
            None => info!("Imported library item {kind:?} {name:?}"),
        }
        Ok(imported)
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
        shared.revise();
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
            folder_locks: Arc::clone(&self.folder_locks),
            first_run: self.first_run,
        }
    }

    fn weak_state(&self) -> Weak<State> {
        Arc::downgrade(&self.state)
    }
}
