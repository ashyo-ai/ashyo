mod accounts;
mod catalog;
mod error;
mod generation;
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
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{error, info};
use serde_json::{Map, Value};

use crate::auth;
use crate::chat::{self, Chat, Message, Named, Naming, Records, Role, SettingsPatch, Store, Turn};
use crate::config::{Config, ImportedItem, Kind};
use crate::prompt::{Macros, apply_context_formatting};
use crate::report::Chain;
use crate::storage::{Name, Stamp, Storage};
use crate::transport::Network;
use crate::view::{ChangedTurns, ChatView, GreetingChange, TurnView};

pub use crate::chat::Direction;
pub use catalog::{Catalog, CatalogEntry};
pub use error::{Error, Result};
pub use inspection::{Generate, Preview};
pub use provider::Connection;
pub use streaming::{Generation, StreamEvent};
pub use transcript::Imported;
pub use worker::{Answer, Saved};

pub(crate) use provider::{counted, learned, stored_count};

use references::{Op, Referent};
use uuid::Uuid;
use view::view_turn;

const PASS_INTERVAL: Duration = Duration::from_millis(100);
const BATCH: (usize, usize) = (256, 8192);

fn typed(chat: &Chat, config: &Config, content: &str) -> chat::Result<String> {
    let speaker = |kind| chat.state.speaker(config, kind);
    let macros = Macros::new(&speaker(Kind::Persona), &speaker(Kind::Character));
    Ok(apply_context_formatting(chat.state.context_template(config)?, &macros.expand(content), false))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnChange {
    Delete(Vec<Uuid>),
    Move(Vec<Uuid>, usize),
}

struct Shared {
    config: Config,
    catalog: Catalog,
    open_chats: HashMap<String, Chat>,
    closed: HashMap<String, Chat>,
    cleanups: Vec<String>,
    writing: Vec<String>,
    sweeping: Vec<String>,
    loading: Vec<String>,
    forks: Vec<String>,
    unforked: Vec<(String, String)>,
    failing: HashSet<String>,
    unswept: HashSet<String>,
    orphaned: HashSet<String>,
    next_write: Instant,
    openings: u64,
    requests: u64,
    generation_stops: HashMap<String, Arc<AtomicBool>>,
    aborts: HashMap<String, (Chat, Config)>,
    generation_threads: HashMap<String, JoinHandle<()>>,
    context_gc_last_run: Option<Instant>,
    providers: provider::ProviderState,
    stream_events: Option<Sender<StreamEvent>>,
    revision: u64,
    checked: HashMap<String, view::Checked>,
}

impl Shared {
    fn opening(&mut self, mut chat: Chat) -> Chat {
        self.openings += 1;
        chat.opening = self.openings;
        chat
    }

    fn chat(&self, id: &str) -> Option<&Chat> {
        self.open_chats.get(id)
    }

    fn revise(&mut self) {
        self.revision += 1;
    }

    fn open_chat(&mut self, id: &str) -> Option<&mut Chat> {
        self.open_chats.get_mut(id)
    }

    fn ask_name(&mut self, id: &str, read: Option<Stamp>) -> Option<(u64, Option<u64>)> {
        let (config, chat) = (&self.config, self.open_chats.get_mut(id)?);
        let naming = chat.state.naming(config);
        let retried = |named: &Named| matches!(named, Named::Failed(failed) if read.is_none_or(|auth| auth != *failed));
        if chat.named.as_ref().is_some_and(|(asked, named)| *asked == naming && !retried(named)) {
            return Some((chat.opening, None));
        }
        let provider = chat.state.provider(config);
        let listed = provider.is_some_and(|key| key.adapter().names_models());
        let typed = chat.state.model(config).ok().flatten().filter(|_| !listed);
        let ask = (provider.is_some() && typed.is_none()).then(|| {
            self.requests += 1;
            self.requests
        });
        chat.named = Some((naming, ask.map_or(Named::Answered(typed), Named::Asked)));
        Some((chat.opening, ask))
    }

    fn land_name(&mut self, id: &str, ask: u64, fetched: Option<(Naming, Named)>) {
        let (config, chat) = (&self.config, self.open_chats.get_mut(id));
        if let Some(chat) = chat.filter(|chat| matches!(chat.named, Some((_, Named::Asked(pending))) if pending == ask))
        {
            chat.named = fetched.filter(|(naming, _)| *naming == chat.state.naming(config));
        }
    }

    fn busy(&self, id: &str) -> bool {
        self.closed.contains_key(id) || self.writing.iter().chain(&self.sweeping).any(|other| other == id)
    }

    fn streams(&self) -> bool {
        self.open_chats.values().any(|chat| chat.streaming)
    }

    fn publish(&self, event: StreamEvent) {
        if let Some(events) = &self.stream_events {
            let _ = events.send(event);
        }
    }
}

struct State {
    shared: Mutex<Shared>,
    workers: Mutex<usize>,
    worker_finished: Condvar,
    settled: Condvar,
    writer: Mutex<()>,
}

impl State {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_while(&self, busy: impl Fn(&Shared) -> bool) -> MutexGuard<'_, Shared> {
        self.settled.wait_while(self.lock(), |shared| busy(shared)).unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone)]
pub struct Runtime {
    storage: Arc<dyn Storage>,
    stopped: Arc<AtomicBool>,
    state: Arc<State>,
    auth: Arc<auth::Store>,
    network: Arc<dyn Network>,
    first_run: bool,
    source: chat::Source,
}

type Opened = (Option<ChatView>, Option<(u64, chat::Reader)>);

struct Listed<'a> {
    runtime: &'a Runtime,
    id: String,
    list: fn(&mut Shared) -> &mut Vec<String>,
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        (self.list)(&mut self.runtime.lock()).retain(|listed| *listed != self.id);
        self.runtime.state.settled.notify_all();
    }
}

struct Teardown<'a>(&'a AtomicBool);

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Runtime {
    pub fn prepare(storage: Arc<dyn Storage>, network: Arc<dyn Network>) -> Result<Runtime> {
        storage.lock().map_err(|error| match error.source.kind() {
            ErrorKind::WouldBlock => Error::AlreadyRunning,
            _ => error.into(),
        })?;
        let first_run = !storage.exists(Name::Config);
        let config = Config::load(&*storage)?;
        let auth = Arc::new(auth::Store::new(Arc::clone(&storage)));
        let catalog = catalog::scan(&storage, |_| None)?;
        info!(
            "Prepared the runtime: config {}, chats {} ({} cataloged)",
            storage.place(Name::Config).display(),
            storage.place(Name::Chats).display(),
            catalog.len()
        );
        Ok(Runtime {
            storage,
            stopped: Arc::new(AtomicBool::new(false)),
            state: Arc::new(State {
                shared: Mutex::new(Shared {
                    config,
                    catalog,
                    open_chats: HashMap::new(),
                    closed: HashMap::new(),
                    cleanups: Vec::new(),
                    writing: Vec::new(),
                    sweeping: Vec::new(),
                    loading: Vec::new(),
                    forks: Vec::new(),
                    unforked: Vec::new(),
                    failing: HashSet::new(),
                    unswept: HashSet::new(),
                    orphaned: HashSet::new(),
                    next_write: Instant::now() + writer::WRITE_INTERVAL,
                    openings: 0,
                    requests: 0,
                    generation_stops: HashMap::new(),
                    aborts: HashMap::new(),
                    generation_threads: HashMap::new(),
                    context_gc_last_run: None,
                    providers: provider::ProviderState::default(),
                    stream_events: None,
                    revision: 0,
                    checked: HashMap::new(),
                }),
                workers: Mutex::new(0),
                worker_finished: Condvar::new(),
                settled: Condvar::new(),
                writer: Mutex::new(()),
            }),
            auth,
            network,
            first_run,
            source: chat::Source::default(),
        })
    }

    #[must_use]
    pub fn stepping(self, start: chat::Timestamp, step: Duration) -> Runtime {
        Runtime { source: chat::Source::stepping(start, step), ..self }
    }

    pub fn run(&self) {
        let _teardown = Teardown(&self.stopped);
        while !self.stopped.load(Ordering::SeqCst) {
            self.run_tasks(Instant::now());
            thread::sleep(PASS_INTERVAL);
        }
    }

    pub fn run_tasks(&self, now: Instant) {
        for task in tasks::TASKS {
            tasks::run_task(self, task, now);
        }
    }

    pub fn stop(&self) {
        let was_running = !self.stopped.swap(true, Ordering::SeqCst);
        let streams = std::mem::take(&mut self.lock().generation_threads);
        for stream in streams.into_values() {
            let _ = stream.join();
        }
        if was_running {
            info!("Stopped the runtime");
        }
    }

    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    pub fn first_run(&self) -> bool {
        self.first_run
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

    fn chat_name(shared: &Shared, chat: &Chat) -> String {
        let listed = shared.catalog.get(&chat.id).map(|entry| entry.name.clone());
        listed.unwrap_or_else(|| format!("{}.db", chat::default_name(chat.time_created, &chat.id)))
    }

    fn store(&self, name: &str) -> Store {
        Store::new(&self.storage, name)
    }

    pub(super) fn chat_records(&self, id: &str) -> Result<Option<Records>> {
        let name = {
            let shared = self.lock();
            shared.chat(id).map(|chat| Runtime::chat_name(&shared, chat))
        };
        Ok(name.map(|name| self.store(&name).records()).transpose()?.flatten())
    }

    fn listed_store(&self, id: &str) -> Result<Store> {
        let name = self.lock().catalog.get(id).map(|entry| entry.name.clone()).ok_or(Error::ChatNotFound)?;
        Ok(self.store(&name))
    }

    pub fn create_chat(&self) -> String {
        let mut shared = self.lock();
        let state = shared.config.defaults.clone();
        let mut chat = Chat { state, ..Chat::with_source(None, self.source.clone()) };
        chat.insert_selected_character_greetings(&shared.config, chat.time_created)
            .expect("the chat defaults select a character, or its shipped default, that exists");
        let id = chat.id.clone();
        let chat = shared.opening(chat);
        shared.open_chats.insert(id.clone(), chat);
        drop(shared);
        info!("Created chat {id}");
        id
    }

    pub fn start_open_chat(&self, id: &str, rows: usize) {
        self.start_opening(id, rows, |_| Ok(()));
    }

    fn start_opening(&self, id: &str, rows: usize, first: impl FnOnce(&Runtime) -> Result<()> + Send + 'static) {
        let opening = id.to_owned();
        let requested = id.to_owned();
        self.spawn_worker(
            "open",
            move |runtime| {
                first(runtime)?;
                runtime.load_chat(&opening, true, rows)
            },
            move |runtime, done| {
                let (event, rest) = match done.flatten() {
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

    pub fn start_fork(&self, chat_id: &str, through: Option<Uuid>, rows: usize) -> Result<(String, String)> {
        let (fork, from) = {
            let mut shared = self.lock();
            let chat = shared.chat(chat_id).ok_or(Error::ChatNotLoaded)?;
            let (fork, from) = (chat.fork(through)?, self.store(&Runtime::chat_name(&shared, chat)));
            shared.forks.push(fork.id.clone());
            (fork, from)
        };
        let opening = (fork.id.clone(), catalog::display_name(&fork.meta()));
        let forked = chat_id.to_owned();
        self.start_opening(&opening.0, rows, move |runtime| runtime.write_fork(fork, &from, &forked));
        Ok(opening)
    }

    fn write_fork(&self, mut fork: Chat, from: &Store, forked: &str) -> Result<()> {
        let _forking = Listed { runtime: self, id: fork.id.clone(), list: |shared| &mut shared.forks };
        let name = Runtime::chat_name(&self.lock(), &fork);
        let store = self.store(&name);
        let commit = fork.take_commit(&store);
        if let Err(error) = store.fork(&commit, from) {
            let error = Error::NotSaved { chat: catalog::display_name(&commit.meta), source: Box::new(error.into()) };
            self.lock().unforked.push((fork.id.clone(), error.to_string()));
            return Err(error);
        }
        let entry = catalog::entry_at(&*self.storage, commit.meta, &name, store.stamp());
        self.lock().catalog.insert(fork.id.clone(), entry);
        info!("Forked chat {forked} into chat {}", fork.id);
        Ok(())
    }

    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        self.load_chat(id, false, usize::MAX)?;
        let loaded = self.state.wait_while(|shared| shared.chat(id).is_some_and(|chat| chat.unloaded.is_some()));
        loaded.chat(id).cloned().ok_or(Error::ChatNotLoaded)
    }

    fn start_load(&self, id: String, opening: u64, reader: chat::Reader) {
        let loading = id.clone();
        self.spawn_worker(
            "load",
            move |runtime| runtime.load_rest(&loading, opening, reader),
            move |runtime, loaded| {
                let Err(error) = loaded.flatten() else {
                    return;
                };
                let mut guard = runtime.lock();
                let shared = &mut *guard;
                if shared.open_chats.get(&id).is_none_or(|chat| chat.opening != opening) {
                    return;
                }
                let chat = shared.open_chats.remove(&id).expect("the chat is open");
                error!("Could not load chat {id}: {}", Chain(&error));
                let name = catalog::display_name(&chat.meta());
                runtime.put_away(shared, chat);
                let error = Error::NotLoaded { chat: name, source: Box::new(error) };
                shared.publish(StreamEvent::LoadFailed { chat_id: id, error });
            },
        );
    }

    fn load_rest(&self, id: &str, opening: u64, mut reader: chat::Reader) -> Result<()> {
        let loading = |chat: &Chat| chat.opening == opening;
        while let Some(batch) = reader.next(reader.read().clamp(BATCH.0, BATCH.1))? {
            let mut shared = self.lock();
            let Some(chat) = shared.open_chats.get_mut(id).filter(|chat| loading(chat)) else {
                return Ok(());
            };
            chat.merge(batch);
            shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
        }
        let count = reader.total;
        reader.finish()?;
        let mut shared = self.lock();
        let Some(chat) = shared.open_chats.get_mut(id).filter(|chat| loading(chat)) else {
            return Ok(());
        };
        chat.land_load();
        shared.publish(StreamEvent::Loaded { chat_id: id.to_owned() });
        self.state.settled.notify_all();
        drop(shared);
        info!("Loaded chat {id}: {count} turns");
        Ok(())
    }

    fn load_chat(&self, id: &str, viewed: bool, rows: usize) -> Result<Opened> {
        let reopened = |runtime: &Runtime| Ok((viewed.then(|| runtime.chat_view(id)).transpose()?, None));
        if self.normalize_if_open(id) {
            return reopened(self);
        }
        self.state.wait_while(|shared| shared.busy(id)).loading.push(id.to_owned());
        let _loading = Listed { runtime: self, id: id.to_owned(), list: |shared| &mut shared.loading };
        let store = self.listed_store(id)?;
        let (mut config, mut revision) = {
            let shared = self.lock();
            (shared.config.clone(), shared.revision)
        };
        let (mut chat, reader) = match Chat::open(&store, &config, rows) {
            Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
            result => result?,
        };
        chat.source = self.source.clone();
        chat.prompt_total = inspection::recorded_prompt_total(&chat, &store)?;
        let view = viewed.then(|| ChatView::new(&chat));
        let opening = loop {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.open_chat(id).is_some() {
                drop(guard);
                self.normalize_if_open(id);
                return reopened(self);
            }
            if !store.stored() {
                return Err(Error::ChatNotFound);
            }
            if shared.revision != revision {
                (config, revision) = (shared.config.clone(), shared.revision);
                drop(guard);
                chat.normalize_state(&config);
                continue;
            }
            self.forget_unknown_account(&mut chat, &shared.config);
            let chat = shared.opening(chat);
            let opening = chat.opening;
            shared.open_chats.insert(id.to_owned(), chat);
            shared.orphaned.insert(id.to_owned());
            info!("Opened chat {id}");
            break opening;
        };
        self.start_connection_metadata_refresh(id);
        Ok((view, reader.map(|reader| (opening, reader))))
    }

    fn normalize_if_open(&self, id: &str) -> bool {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let Some(chat) = shared.open_chats.get_mut(id) else {
            return false;
        };
        chat.normalize_state(&shared.config);
        shared.revise();
        true
    }

    pub fn close_chat(&self, id: &str) -> Result<bool> {
        let mut guard = self.lock();
        let shared = &mut *guard;
        if shared.chat(id).is_some_and(|chat| chat.streaming) {
            return Err(Error::ClosingWhileStreaming);
        }
        let Some(chat) = shared.open_chats.remove(id) else {
            return Ok(false);
        };
        let pending = self.put_away(shared, chat);
        drop(guard);
        info!("Closed chat {id}");
        Ok(pending)
    }

    fn put_away(&self, shared: &mut Shared, mut chat: Chat) -> bool {
        self.state.settled.notify_all();
        let id = chat.id.clone();
        let pending = chat.unwritten() || shared.writing.contains(&id);
        if pending {
            chat.prompt_total = None;
            let name = Runtime::chat_name(shared, &chat);
            let entry = catalog::entry(&*self.storage, chat.meta(), &name, shared.catalog.get(&id));
            shared.catalog.insert(id.clone(), entry);
            shared.closed.insert(id, chat);
        } else {
            shared.cleanups.push(id);
        }
        pending
    }

    pub fn saving(&self) -> Vec<String> {
        let shared = self.lock();
        let mut saving: Vec<String> = shared.closed.keys().chain(&shared.forks).cloned().collect();
        saving.sort_unstable();
        saving
    }

    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let store = self.listed_store(id);
        let deletable = |shared: &Shared| if shared.busy(id) { Err(Error::ChatSaving) } else { Ok(()) };
        deletable(&self.lock())?;
        let Some(store) = store.ok().filter(Store::stored) else {
            return Err(Error::ChatNotFound);
        };
        let streaming = {
            let shared = self.lock();
            deletable(&shared)?;
            shared.open_chats.get(id).is_some_and(|chat| chat.streaming)
        };
        if streaming {
            match self.stop_streaming(id) {
                Err(Error::NotStreaming) => {}
                result => result?,
            }
        }
        let mut guard = self.lock();
        let shared = &mut *guard;
        deletable(shared)?;
        shared.open_chats.remove(id);
        self.state.settled.notify_all();
        shared.catalog.remove(id);
        shared.cleanups.retain(|cleanup| cleanup != id);
        shared.unswept.remove(id);
        shared.orphaned.remove(id);
        shared.failing.remove(id);
        self.storage.remove(Name::Chat(store.name()))?;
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

    pub fn change_turns(&self, chat_id: &str, change: &TurnChange) -> Result<ChangedTurns> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            let spliced = match change {
                TurnChange::Delete(turns) => chat.delete_turns(turns)?,
                TurnChange::Move(turns, index) => chat.move_turns(turns, *index)?,
            };
            Ok(ChangedTurns::new(chat, spliced))
        })
    }

    pub fn start_change_turns(&self, chat_id: &str, change: TurnChange) -> u64 {
        let chat_id = chat_id.to_owned();
        self.start_request("turns", move |runtime| {
            Ok(Answer::TurnsChanged(Box::new(runtime.change_turns(&chat_id, &change)?)))
        })
    }

    pub fn add_message(&self, chat_id: &str, role: Role, content: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.check_streamable()?;
        let content = typed(chat, &config, content)?;
        let message = Message::with_participant(role, chat::participant(chat, &config, role), content, &chat.source);
        let turn = Turn::with_source(message, &chat.source);
        let turn_id = turn.id;
        chat.register_turn(turn);
        Ok(view_turn(chat, turn_id)?)
    }

    pub fn edit_message(&self, chat_id: &str, turn: Uuid, id: Uuid, text: &str) -> Result<TurnView> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        chat.edit_message(&config, turn, id, text)?;
        Ok(view_turn(chat, turn)?)
    }

    pub fn set_turns_hidden(&self, chat_id: &str, turn_ids: &[Uuid], hidden: bool) -> Result<Vec<TurnView>> {
        self.change_chat(chat_id, |chat| {
            let changed = chat.set_hidden(turn_ids, hidden)?;
            Ok(changed.into_iter().map(|at| TurnView::new(&chat.turns[at], at)).collect())
        })
    }

    pub fn swipe_turn(&self, chat_id: &str, turn_id: Uuid, direction: Direction) -> Result<TurnView> {
        self.change_chat(chat_id, |chat| {
            chat.check_streamable()?;
            chat.cycle_turn(turn_id, direction)?;
            view_turn(chat, turn_id)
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
            if shared.busy(chat_id) {
                return Err(Error::ChatSaving);
            }
            if shared.loading.iter().any(|loading| loading == chat_id) {
                return Err(Error::ChatOpening);
            }
            let listed = shared.catalog.get(chat_id).map(|entry| self.store(&entry.name));
            let Some(store) = listed.filter(Store::stored) else {
                return Err(Error::ChatNotFound);
            };
            shared.writing.push(chat_id.to_owned());
            store
        };
        let renamed = store.rename(&name);
        let stamp = store.stamp();
        let mut shared = self.lock();
        shared.writing.retain(|writing| writing != chat_id);
        self.state.settled.notify_all();
        let entry = catalog::entry_at(&*self.storage, renamed?, store.name(), stamp);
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
            config.save(&*self.storage)?;
            shared.config = config;
        }
        *shared.open_chat(chat_id).expect("the chat is open") = chat;
        shared.revise();
        Ok(result)
    }

    pub fn update_chat_settings(&self, chat_id: &str, patch: &SettingsPatch) -> Result<GreetingChange> {
        self.change_settings(chat_id, |chat, config| {
            let only = (chat.item_count() == 1).then(|| chat.turns[0].id);
            let empty = chat.item_count() == 0;
            chat.update_settings(config, patch)?;
            let removed = only.filter(|id| chat.turns.last().is_none_or(|tail| tail.id != *id));
            let seeded = (chat.turns.last()).filter(|_| empty || removed.is_some()).map(|turn| TurnView::new(turn, 0));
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
        self.propagate(&referent, Op::Delete, |_, _| Ok(())).map(drop)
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

    pub fn import_item(&self, body: &[u8]) -> Result<ImportedItem> {
        let imported = self.change_config(|config| config.import_item(body))?;
        info!("Imported library item {:?} {:?}", imported.kind, imported.name);
        Ok(imported)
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
        config.save(&*self.storage)?;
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
        self.propagate(&referent, Op::Rename(new_name.to_owned()), |config, saved| {
            config.update_item(kind, saved, values)
        })
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.state.lock()
    }
}
