use std::collections::{HashMap, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ashyo::auth::Method;
use ashyo::chat::{Role, SettingsPatch, Spot, Timestamp, TreeViewKind};
use ashyo::config::{Kind, Protocol, ProviderKey, Ui};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{self, Answer, Branching, Direction, HistoryEntry, Runtime, StreamEvent, Worked};
use ashyo::settings_patch;
use ashyo::transcript::Include;
use ashyo::view::{ChatView, TreeView, TurnView};
use log::error;
use serde_json::{Map, Value};

use super::board::{Board, Choosing, Mode};
use super::chat::{self, Batch, Blocks, Chat, Key, Look, Match, Stamp};
use super::completion::{Dock, Source};
use super::composer::Composer;
use super::editor::Editor;
use super::field::{Field, Target};
use super::files::{self, ChatExport, Files, Listed, Pick, Read, Saved, Transcribed};
use super::inspector::{Inspector, Itemization};
use super::library::Library;
use super::picker::{Entry, Picker};
use super::popup::Popup;
use super::settings::{PendingLogin, Settings, login_under_way};
use super::transcript::Kept;
use super::tree::Tree;

pub enum Surface {
    Settings(Box<Board<Settings>>),
    Library(Box<Board<Library>>),
    Inspector(Inspector),
    Itemization(Box<Itemization>),
    Picker(Picker),
    Tree(Box<Tree>),
    Files(Box<Files>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Failure(String),
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    text: String,
    refusal: bool,
}

impl Failure {
    pub fn refusal(text: impl Into<String>) -> Failure {
        Failure { text: text.into(), refusal: true }
    }

    fn shown(self) -> Report {
        if !self.refusal {
            error!("{}", self.text);
        }
        Report::Failure(self.text)
    }
}

impl From<runtime::Error> for Failure {
    fn from(error: runtime::Error) -> Failure {
        Failure { text: error.to_string(), refusal: error.is_refusal() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Box,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Transcript,
    Prompt,
    Composer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generate {
    Send(String),
    Sysgen(String),
    Swipe(String),
    Continue(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub generate: Generate,
    pub content: String,
    pub reasoning: String,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub reply_received_time: Option<Timestamp>,
    pub started: Instant,
    pub turn: Option<TurnView>,
    pub received: bool,
}

impl Live {
    pub fn new(generate: Generate, started: Instant) -> Live {
        Live {
            generate,
            content: String::new(),
            reasoning: String::new(),
            content_duration: 0.0,
            reasoning_duration: 0.0,
            reply_received_time: None,
            started,
            turn: None,
            received: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Fail(Failure),
    OpenChat(String),
    CreateChat(Option<String>),
    CreateTemporaryChat,
    RenameChat(String),
    DeleteChat(String),
    CloseChat,
    AddMessage(Role, String),
    Generate(Generate),
    Inspect(Generate),
    Stop,
    EditMessage(String, String, String),
    EditReasoning(String, String, String),
    SetTurnsEnabled(Vec<String>, bool),
    DeleteMessage(String, String),
    DeleteTurns(Vec<String>),
    MoveTurns(Vec<String>, usize),
    CycleTurn(String, Direction),
    Itemization(String),
    SwitchLeaf(Option<Spot>),
    RestartChat,
    LabelTurn(Spot, String),
    ClearLabel(Spot),
    SetTreeView(TreeViewKind),
    ForkChat(Spot),
    OpenSettings,
    Set(Target, Value),
    Reset(Target),
    Select(Kind, Option<String>, bool),
    SaveThenSelect(Kind, Option<String>),
    SavePreset(Kind),
    SavePresetAs(Kind, String),
    RenamePreset(Kind, String, String),
    DeletePreset(Kind, String),
    PickModel(Target),
    PickModelProvider(Box<Field>),
    PickAccount(ProviderKey, Box<Field>),
    AddAccount(ProviderKey, String, Target),
    RenameAccount(ProviderKey, String, String),
    DeleteAccount(ProviderKey, String),
    SetCredential(ProviderKey, String, String),
    Login { provider: ProviderKey, account: String, method: Method },
    Logout { provider: ProviderKey, account: String },
    CancelLogin,
    TestConnection,
    ResetSamplers,
    Neutralize,
    OpenLibrary,
    NewItem(Kind, String),
    OpenFiles(Pick),
    Browse(PathBuf, bool),
    Pick(PathBuf),
    Save(PathBuf, bool),
    AddEntry(Target, Value),
    ImportTranscript,
    StartExport,
    ExportTranscript(ChatExport),
}

pub enum Command {
    None,
    Do(Action),
    Back,
}

#[derive(Debug, Clone, Default)]
pub struct Transcript {
    pub anchor: Option<(Key, usize)>,
    pub top: usize,
    pub pinned: bool,
    pub follow: bool,
    pub blocks: Blocks,
    pub query: String,
    pub matches: Vec<Match>,
    pub found: Option<Stamp>,
    pub current: usize,
}

impl Transcript {
    fn bottom() -> Transcript {
        Transcript { pinned: true, ..Transcript::default() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageMenu {
    pub turns: Vec<String>,
    pub popup: Popup,
    pub pending: Option<(Action, Option<usize>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct End {
    pub key: Key,
    pub at: usize,
    pub row: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Option<End>,
    pub head: Option<End>,
    pub on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    Transcript,
    Composer,
    Box,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    Asked,
    Arriving(String),
}

pub struct App {
    pub runtime: Arc<Runtime>,
    events: Receiver<StreamEvent>,
    deferred: VecDeque<StreamEvent>,
    pub ui: Ui,
    pub chat: Option<Chat>,
    pub parked: Vec<(Chat, Transcript)>,
    streams: HashMap<String, JoinHandle<()>>,
    laying: Vec<(String, JoinHandle<Laid>)>,
    estimating: Option<(Sender<Batch>, Receiver<Batch>)>,
    pub boxes: Vec<Surface>,
    pub composer: Composer,
    pub composer_offset: usize,
    pub focus: Focus,
    pub dock: Option<Dock>,
    pub history: Vec<HistoryEntry>,
    pub recall: Option<(usize, String)>,
    history_failed: Option<String>,
    refresh_failed: Option<String>,
    pub transcript: Transcript,
    pub kept: Option<Kept>,
    pub selection: Selection,
    pub drag: Option<Drag>,
    pub quit_prompt: Option<Focus>,
    pub menu: Option<MessageMenu>,
    pub search: Option<Editor>,
    pub prompt_offset: usize,
    pub quit_armed: Option<Instant>,
    pub esc_armed: Option<Instant>,
    pub notice: Option<Report>,
    pub notice_drawn: bool,
    pub refusal: Option<String>,
    pub login: Option<PendingLogin>,
    pub login_note: Option<String>,
    pub quit: bool,
    flushed: bool,
    pub saving: Vec<(String, String)>,
    pub opening: Vec<(String, String)>,
    pub temporary: Option<(Chat, Transcript)>,
    left: Vec<String>,
    pub clock: Box<dyn Fn() -> Instant>,
    started: (jiff::Timestamp, Instant),
    pub list_models: ListModels,
    pub list_model_providers: ListModelProviders,
    pub read_clipboard: Box<dyn Fn() -> Result<String, String>>,
    pub capture: Option<Capture>,
    pub output: Vec<String>,
    pub size: (u16, u16),
    pub layout: super::frame::Layout,
}

type Outcome = Result<(), Failure>;

#[cfg(test)]
thread_local! {
    pub static DROPPED_SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static VIEWED_TREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static REFRESHED_CHATS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn tree_view(runtime: &Runtime, id: &str) -> runtime::Result<TreeView> {
    #[cfg(test)]
    VIEWED_TREES.with(|count| count.set(count.get() + 1));
    runtime.tree_view(id)
}

type Laid = runtime::Result<(Chat, Blocks)>;

fn look_at<'a>(chat: &Chat, screen: u16, now: Instant, ui: &'a Ui) -> Look<'a> {
    let column = chat.column(ui) as u16;
    let (width, page) = (super::frame::width_at(screen, ui, column), super::frame::page_at(screen, ui, column));
    Look { width, page, focused: false, now, ui }
}

fn estimator() -> (Sender<Batch>, Receiver<Batch>) {
    let (jobs, work) = mpsc::channel::<Batch>();
    let (done, results) = mpsc::channel();
    thread::Builder::new()
        .name("estimate".to_owned())
        .spawn(move || {
            for mut batch in work {
                let _ = panic::catch_unwind(AssertUnwindSafe(|| batch.estimate()));
                if done.send(batch).is_err() {
                    return;
                }
            }
        })
        .expect("the OS starts a thread");
    (jobs, results)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Chat(String),
    Defaults,
    Preset(String),
}

pub type ListModels = Arc<dyn Fn(&Runtime, &Listing) -> ashyo::runtime::Result<Vec<Model>> + Send + Sync>;

pub type ListModelProviders =
    Arc<dyn Fn(&Runtime, ProviderKey) -> ashyo::runtime::Result<Vec<ModelProvider>> + Send + Sync>;

fn unseen(seen: &mut Option<String>, failure: Option<Failure>) -> Option<Failure> {
    let text = failure.as_ref().map(|failure| failure.text.clone());
    if *seen == text {
        return None;
    }
    *seen = text;
    failure
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|e| Failure::refusal(e.to_string()))
}

impl App {
    pub fn new(runtime: Arc<Runtime>, events: Receiver<StreamEvent>) -> App {
        let ui = runtime.config().ui;
        let mut app = App {
            runtime,
            events,
            deferred: VecDeque::new(),
            ui,
            chat: None,
            parked: Vec::new(),
            streams: HashMap::new(),
            laying: Vec::new(),
            estimating: None,
            boxes: Vec::new(),
            composer: Composer::default(),
            composer_offset: 0,
            focus: Focus::Composer,
            dock: None,
            history: Vec::new(),
            recall: None,
            history_failed: None,
            refresh_failed: None,
            transcript: Transcript::default(),
            kept: None,
            selection: Selection::default(),
            drag: None,
            quit_prompt: None,
            menu: None,
            search: None,
            prompt_offset: 0,
            quit_armed: None,
            esc_armed: None,
            notice: None,
            notice_drawn: false,
            refusal: None,
            login: None,
            login_note: None,
            quit: false,
            flushed: false,
            saving: Vec::new(),
            opening: Vec::new(),
            temporary: None,
            left: Vec::new(),
            clock: Box::new(Instant::now),
            started: (jiff::Timestamp::now(), Instant::now()),
            list_models: Arc::new(|runtime, listing| match listing {
                Listing::Chat(id) => runtime.connection(id)?.list_models(),
                Listing::Defaults => runtime.default_connection()?.list_models(),
                Listing::Preset(name) => runtime.list_library_connection_models(Some(name), &Map::new()),
            }),
            list_model_providers: Arc::new(|runtime, key| runtime.list_model_providers(runtime.config().provider(key))),
            read_clipboard: Box::new(super::clipboard::read_tool),
            capture: None,
            output: Vec::new(),
            size: (80, 24),
            layout: super::frame::Layout::default(),
        };
        match app.runtime.history().read() {
            Ok(history) => app.history = history,
            Err(e) => app.history_failure(e),
        }
        app.open_picker();
        app
    }

    pub fn wall_now(&self) -> jiff::Timestamp {
        let (wall, instant) = self.started;
        let elapsed = self.now().saturating_duration_since(instant);
        wall.checked_add(elapsed).unwrap_or(wall)
    }

    pub fn history_failure(&mut self, error: runtime::Error) {
        let text = format!("input history: {error}; messages are sent as usual and nothing is recalled");
        if let Some(failure) = unseen(&mut self.history_failed, Some(Failure { text, refusal: error.is_refusal() })) {
            self.fail(failure);
        }
    }

    pub fn history_written(&mut self) {
        self.history_failed = None;
    }

    pub fn live(&self) -> Option<&Live> {
        self.chat.as_ref()?.live.as_ref()
    }

    pub fn streaming(&self) -> bool {
        self.open_chats().any(|chat| chat.live.is_some())
    }

    fn open_chats(&self) -> impl Iterator<Item = &Chat> {
        let held = self.parked.iter().chain(&self.temporary).map(|(chat, _)| chat);
        self.chat.iter().chain(held)
    }

    #[cfg(test)]
    pub fn open_chats_named(&self, id: &str) -> usize {
        self.open_chats().filter(|chat| chat.id == id).count()
    }

    fn open_chat_mut(&mut self, id: &str) -> Option<&mut Chat> {
        let held = self.parked.iter_mut().chain(&mut self.temporary).map(|(chat, _)| chat);
        self.chat.iter_mut().chain(held).find(|chat| chat.id == id)
    }

    fn picker_entries(&self) -> (Vec<Entry>, Vec<Entry>) {
        let open: Vec<Entry> = (self.open_chats())
            .filter(|chat| !chat.view.temporary)
            .map(|chat| Entry {
                id: chat.id.clone(),
                label: (chat.view.name.clone())
                    .or_else(|| self.runtime.participants(&chat.id).ok())
                    .unwrap_or_else(|| chat.name().to_owned()),
                entry: self.runtime.catalog_entry(&chat.id),
            })
            .collect();
        let disk = (self.runtime.list_chats().into_iter())
            .filter(|entry| !open.iter().any(|open| open.id == entry.meta.id))
            .map(|entry| Entry { id: entry.meta.id.clone(), label: entry.display_name.clone(), entry: Some(entry) })
            .collect();
        (open, disk)
    }

    pub fn open_picker(&mut self) {
        let (open, disk) = self.picker_entries();
        self.boxes.push(Surface::Picker(Picker::new(open, disk, &self.ui)));
        self.runtime.start_rescan();
    }

    pub fn open_tree(&mut self) {
        let Some(chat) = self.chat.as_mut().filter(|chat| !chat.loading()) else {
            return;
        };
        let opened = self.runtime.tree_revision(&chat.id).and_then(|built| match chat.tree.take() {
            Some(kept) if kept.built == built => Ok(Tree::opened(kept)),
            _ => Ok(Tree::new(tree_view(&self.runtime, &chat.id)?, built)),
        });
        match opened {
            Ok(tree) => self.boxes.push(Surface::Tree(Box::new(tree))),
            Err(e) => self.fail(e.into()),
        }
    }

    fn close_tree(&mut self) {
        while let Some(at) = self.boxes.iter().position(|surface| matches!(surface, Surface::Tree(_))) {
            let surface = self.boxes.remove(at);
            self.put_away(surface);
        }
    }

    fn put_away(&mut self, surface: Surface) {
        if let (Surface::Tree(tree), Some(chat)) = (surface, &mut self.chat) {
            chat.tree = Some(tree.kept());
        }
    }

    fn reproject(&mut self) -> Outcome {
        let focused = self.focus == Focus::Transcript;
        let Some(chat) = &mut self.chat else {
            return Ok(());
        };
        chat.reproject(&self.runtime)?;
        chat.reset_mark(focused);
        chat.edit = None;
        self.menu = None;
        self.selection = Selection::default();
        self.transcript.anchor = None;
        self.transcript.top = 0;
        self.transcript.pinned = true;
        Ok(())
    }

    fn close_picker(&mut self) {
        self.boxes.retain(|surface| !matches!(surface, Surface::Picker(_)));
    }

    fn chat_id(&self) -> Result<String, Failure> {
        self.chat.as_ref().map(|chat| chat.id.clone()).ok_or_else(|| Failure::refusal(self.no_chat()))
    }

    pub fn no_chat(&self) -> &'static str {
        if self.opening.is_empty() { super::input::NO_CHAT } else { super::input::OPENING }
    }

    pub fn refresh(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        let mut failure = self.chat.as_mut().and_then(|chat| chat.refresh(&runtime).err());
        let entries =
            self.boxes.iter().any(|surface| matches!(surface, Surface::Picker(_))).then(|| self.picker_entries());
        for surface in &mut self.boxes {
            let result = match surface {
                Surface::Settings(settings) => settings.refresh(&runtime),
                Surface::Library(library) => library.refresh(&runtime),
                Surface::Picker(picker) => {
                    if let Some((open, disk)) = entries.clone() {
                        picker.refresh(open, disk, &self.ui);
                    }
                    Ok(())
                }
                Surface::Tree(tree) => match self.chat.as_ref() {
                    Some(chat) => runtime.tree_revision(&chat.id).and_then(|built| {
                        if built != tree.built {
                            tree.refresh(tree_view(&runtime, &chat.id)?);
                            tree.built = built;
                        }
                        Ok(())
                    }),
                    None => Ok(()),
                },
                Surface::Inspector(_) | Surface::Itemization(_) | Surface::Files(_) => Ok(()),
            };
            if let Err(e) = result {
                failure.get_or_insert(e);
            }
        }
        self.relist_menu();
        if let Some(failure) = unseen(self.refresh_seen(), failure.map(Failure::from)) {
            self.fail(failure);
        }
        self.start_searches();
    }

    fn refresh_seen(&mut self) -> &mut Option<String> {
        match &mut self.chat {
            Some(chat) => &mut chat.refresh_failed,
            None => &mut self.refresh_failed,
        }
    }

    pub fn fail(&mut self, failure: Failure) {
        self.show(failure.shown());
    }

    pub fn show(&mut self, report: Report) {
        match &mut self.chat {
            Some(chat) if self.boxes.is_empty() => chat.note(report),
            _ => self.set_notice(Some(report)),
        }
    }

    pub fn set_notice(&mut self, notice: Option<Report>) {
        let replaced = std::mem::replace(&mut self.notice, notice);
        if let Some(Report::Failure(text)) = replaced.filter(|_| !self.notice_drawn) {
            let seen = self.refresh_seen();
            if seen.as_ref() == Some(&text) {
                *seen = None;
            }
        }
        self.notice_drawn = false;
    }

    pub fn tick(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) => settings.tick(&runtime),
            Some(Surface::Picker(picker)) => picker.saving = runtime.saving(),
            _ => {}
        }
    }

    pub fn now(&self) -> Instant {
        (self.clock)()
    }

    pub fn run(&mut self, command: Command) {
        match command {
            Command::None => {}
            Command::Do(action) => self.perform(action),
            Command::Back => {
                if let Some(surface) = self.boxes.pop() {
                    self.put_away(surface);
                }
                self.refresh();
            }
        }
        self.close_failed();
        self.start_searches();
    }

    pub fn perform(&mut self, action: Action) {
        let input = self.box_input().then_some(Input::Box);
        self.perform_from(action, input);
    }

    pub fn command(&mut self, action: Action) {
        self.perform_from(action, Some(Input::Command));
    }

    fn perform_from(&mut self, action: Action, input: Option<Input>) {
        let outcome = self.act(action);
        self.refresh();
        if let Err(failure) = outcome {
            self.refuse(failure, input);
        }
    }

    fn box_input(&self) -> bool {
        match self.boxes.last() {
            Some(Surface::Settings(settings)) => settings.takes_input(),
            Some(Surface::Library(library)) => library.takes_input(),
            Some(Surface::Tree(tree)) => tree.popup().is_some(),
            _ => false,
        }
    }

    pub fn refuse(&mut self, failure: Failure, input: Option<Input>) {
        let shown = failure.refusal
            && match input {
                Some(Input::Command) => {
                    self.refusal = Some(failure.text.clone());
                    true
                }
                Some(Input::Box) => match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) => settings.refuse(&failure.text),
                    Some(Surface::Library(library)) => library.refuse(&failure.text),
                    Some(Surface::Tree(tree)) => tree.refuse(&failure.text),
                    _ => false,
                },
                None => false,
            };
        if !shown {
            self.fail(failure);
        }
    }

    fn act(&mut self, action: Action) -> Outcome {
        let runtime = Arc::clone(&self.runtime);
        match action {
            Action::Fail(failure) => return Err(failure),
            Action::SwitchLeaf(_) | Action::RestartChat | Action::LabelTurn(..) | Action::ClearLabel(_)
                if self.chat.as_ref().is_some_and(|chat| chat.busy() || chat.loading()) => {}
            Action::DeleteMessage(..) | Action::DeleteTurns(_) | Action::MoveTurns(..)
                if self.chat.as_ref().is_some_and(Chat::busy) => {}
            Action::OpenChat(id) => {
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    self.close_picker();
                } else if let Some(at) = self.parked.iter().position(|(chat, _)| chat.id == id) {
                    let (chat, transcript) = self.parked.remove(at);
                    self.leave_chat();
                    self.show_chat(chat, transcript);
                } else {
                    self.start_opening(id);
                }
            }
            Action::CreateChat(name) => {
                if self.creatable() {
                    self.leave_chat();
                    let chat = Chat::open(&runtime, runtime.create_chat(name))?;
                    self.show_chat(chat, Transcript::bottom());
                }
            }
            Action::CreateTemporaryChat => {
                if self.creatable() {
                    self.leave_chat();
                    self.drop_temporary();
                    let chat = Chat::open(&runtime, runtime.create_temporary_chat(None))?;
                    self.show_chat(chat, Transcript::bottom());
                }
            }
            Action::RenameChat(name) => {
                let id = self.chat_id()?;
                let renamed = runtime.rename_chat(&id, &name)?;
                if let Some(chat) = &mut self.chat {
                    chat.view.name = Some(renamed);
                }
            }
            Action::DeleteChat(id) => {
                runtime.delete_chat(&id).map_err(|error| match error {
                    runtime::Error::ChatSaving => Failure::refusal(super::input::SAVING),
                    error => error.into(),
                })?;
                self.parked.retain(|(chat, _)| chat.id != id);
                if self.opening.iter().any(|(opening, _)| *opening == id) {
                    self.opening.retain(|(opening, _)| *opening != id);
                    self.unopened();
                }
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    self.chat = None;
                    self.show_next();
                }
            }
            Action::CloseChat => {
                let id = self.chat_id()?;
                if self.chat.as_ref().is_some_and(|chat| chat.view.temporary) {
                    runtime.discard_temporary_chat(&id)?;
                } else {
                    runtime.close_chat(&id)?;
                }
                self.chat = None;
                self.show_next();
            }
            Action::AddMessage(role, content) => {
                let turn = runtime.add_message(&self.chat_id()?, role, &content)?;
                self.put(turn);
            }
            Action::Generate(generate) => {
                self.generate(generate)?;
                if matches!(self.boxes.last(), Some(Surface::Inspector(_))) {
                    self.boxes.pop();
                }
            }
            Action::Inspect(generate) => {
                let id = self.chat_id()?;
                let inspected = generate.clone();
                let request = runtime.start_request("prompt inspection", move |runtime| {
                    match &inspected {
                        Generate::Send(content) => runtime.inspect_chat_send(&id, content),
                        Generate::Sysgen(prompt) => runtime.inspect_chat_sysgen(&id, prompt),
                        Generate::Swipe(turn) => runtime.inspect_chat_swipe(&id, turn),
                        Generate::Continue(turn) => runtime.inspect_chat_continue(&id, turn),
                    }
                    .map(|inspection| Answer::Inspection(Box::new(inspection)))
                });
                let inspector = Inspector::loading(generate, request);
                self.boxes.push(Surface::Inspector(inspector));
            }
            Action::Stop => runtime.stop_streaming(&self.chat_id()?)?,
            Action::EditMessage(turn, message, content) => {
                let turn = runtime.edit_message(&self.chat_id()?, &turn, &message, &content)?;
                self.put_edited(turn);
            }
            Action::EditReasoning(turn, message, reasoning) => {
                let turn = runtime.edit_reasoning(&self.chat_id()?, &turn, &message, &reasoning)?;
                self.put_edited(turn);
            }
            Action::SetTurnsEnabled(turns, enabled) => {
                for turn in runtime.set_turns_enabled(&self.chat_id()?, &turns, enabled)? {
                    self.put(turn);
                }
            }
            Action::DeleteMessage(turn, message) => self.branch(Branching::DeleteSwipe(turn, message))?,
            Action::DeleteTurns(turns) => self.branch(Branching::Delete(turns))?,
            Action::MoveTurns(turns, index) => self.branch(Branching::Move(turns, index))?,
            Action::CycleTurn(turn, direction) => {
                let turn = runtime.swipe_turn(&self.chat_id()?, &turn, direction)?;
                self.put(turn);
            }
            Action::Itemization(message) => {
                let itemization = runtime.read_message_itemization(&self.chat_id()?, &message)?;
                self.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
            }
            Action::SwitchLeaf(spot) => {
                self.close_tree();
                let id = self.chat_id()?;
                runtime.switch_leaf(&id, spot.as_ref())?;
                self.reproject()?;
            }
            Action::RestartChat => {
                self.close_tree();
                runtime.restart_chat(&self.chat_id()?)?;
                self.reproject()?;
            }
            Action::LabelTurn(spot, label) => {
                let labelled = runtime.label_turn(&self.chat_id()?, &spot, &label)?;
                self.labelled(labelled);
            }
            Action::ClearLabel(spot) => {
                let labelled = runtime.clear_label(&self.chat_id()?, &spot)?;
                self.labelled(labelled);
            }
            Action::SetTreeView(kind) => runtime.set_tree_view(&self.chat_id()?, kind)?,
            Action::ForkChat(spot) => {
                self.close_tree();
                let fork = runtime.fork_chat(&self.chat_id()?, &spot)?;
                return self.act(Action::OpenChat(fork));
            }
            Action::OpenSettings => {
                let chat = self.chat.as_ref().map(|chat| chat.id.clone());
                let mut settings = Board::settings(&runtime, chat)?;
                if self.login.is_some() {
                    settings.content.logging_in = self.login.clone();
                    settings.content.login_note = self.login_note.clone();
                    settings.rebuild();
                }
                self.boxes.push(Surface::Settings(Box::new(settings)));
            }
            Action::Set(target, value) => {
                self.set(target, value)?;
                self.answered(|mode| matches!(mode, Mode::Edit(_) | Mode::Text(_)));
            }
            Action::AddEntry(target, value) => {
                let lore = matches!(target, Target::Item(Kind::LoreBook, ..));
                let added = value.as_array().map_or(0, Vec::len).saturating_sub(1);
                self.set(target, value)?;
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    if lore {
                        library.open_entry(added);
                    } else {
                        library.open_text(Some("text"), String::new());
                    }
                }
            }
            Action::Reset(target) => self.reset(target)?,
            Action::Select(kind, name, discard) => {
                let dirty = !discard
                    && match self.boxes.last() {
                        Some(Surface::Settings(settings)) => settings.content.dirty(kind),
                        _ => false,
                    };
                match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) if dirty => settings.ask_switch(kind, name),
                    _ => self.patch(select_patch(kind, name, discard)?)?,
                }
            }
            Action::SaveThenSelect(kind, name) => {
                match self.subject()? {
                    Some(id) => runtime.save_preset(&id, kind),
                    None => runtime.save_default_preset(kind),
                }?;
                self.patch(select_patch(kind, name, false)?)?;
            }
            Action::SavePreset(kind) => {
                match self.subject()? {
                    Some(id) => runtime.save_preset(&id, kind),
                    None => runtime.save_default_preset(kind),
                }?;
                self.show(Report::Notice("Saved.".to_owned()));
            }
            Action::SavePresetAs(kind, name) => {
                let name = match self.subject()? {
                    Some(id) => runtime.save_preset_as(&id, kind, &name),
                    None => runtime.save_default_preset_as(kind, &name),
                }?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                self.show(Report::Notice(format!("Saved as {name}.")));
            }
            Action::RenamePreset(kind, name, new_name) => {
                runtime.rename_preset(kind, &name, &new_name)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, new_name);
                }
            }
            Action::DeletePreset(kind, name) => {
                runtime.delete_preset(kind, &name)?;
            }
            Action::PickModel(target) => {
                let library = matches!(self.boxes.last(), Some(Surface::Library(_)));
                let subject = if library { None } else { self.subject()? };
                let listing = match (target, subject) {
                    (Target::Item(_, name, _), _) if library => Listing::Preset(name),
                    (_, Some(id)) => Listing::Chat(id),
                    _ => Listing::Defaults,
                };
                let request = self.start_listing(listing);
                match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) => {
                        settings.list_loading(Choosing::Models, request);
                    }
                    Some(Surface::Library(library)) => {
                        library.list_loading(Choosing::Models, request);
                    }
                    _ => {}
                }
            }
            Action::PickModelProvider(field) => {
                let config = runtime.config();
                let provider = match &field.target {
                    Target::Item(_, name, _) => (config.connection_presets.iter())
                        .find(|preset| preset.name == *name)
                        .map(|preset| preset.provider),
                    _ => match self.subject()? {
                        Some(id) => runtime.with_chat(&id, |chat| chat.provider(&config))?,
                        None => config.defaults.provider(&config),
                    },
                }
                .ok_or_else(|| runtime::Error::from(ashyo::chat::Error::NoProvider))?;
                let list = Arc::clone(&self.list_model_providers);
                let request = runtime.start_request("model-provider listing", move |runtime| {
                    list(runtime, provider).map(Answer::ModelProviders)
                });
                match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) => {
                        settings.list_loading(Choosing::Providers, request);
                    }
                    Some(Surface::Library(library)) => {
                        library.list_loading(Choosing::Providers, request);
                    }
                    _ => {}
                }
            }
            Action::PickAccount(provider, field) => {
                let accounts = runtime.accounts(provider)?;
                match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) => settings.list_accounts(*field, accounts),
                    Some(Surface::Library(library)) => library.list_accounts(*field, accounts),
                    _ => {}
                }
            }
            Action::AddAccount(provider, name, target) => {
                let name = runtime.add_account(provider, &name)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                self.set(target, Value::String(name))?;
            }
            Action::RenameAccount(provider, name, new_name) => {
                runtime.rename_account(provider, &name, &new_name)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
            }
            Action::DeleteAccount(provider, name) => {
                runtime.remove_account(provider, &name)?;
            }
            Action::SetCredential(provider, account, key) => {
                runtime.save_api_key(provider, &account, &key)?;
                self.answered(|mode| matches!(mode, Mode::Edit(_)));
            }
            Action::Login { provider, account, method } => {
                let Some(Surface::Settings(settings)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                if let Some(login) = &self.login {
                    return Err(Failure::refusal(login_under_way(&login.account)));
                }
                let request = runtime.start_login(provider, &account, method);
                let login = PendingLogin { request, provider, account };
                settings.content.logging_in = Some(login.clone());
                settings.content.login_note = None;
                self.login = Some(login);
                self.login_note = None;
            }
            Action::Logout { provider, account } => {
                let Some(Surface::Settings(settings)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                settings.content.logging_out = Some(runtime.start_logout(provider, &account));
            }
            Action::CancelLogin => {
                if let Some(login) = &self.login {
                    runtime.cancel_request(login.request);
                }
            }
            Action::TestConnection => {
                let subject = self.subject()?;
                let Some(Surface::Settings(settings)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                let request = runtime.start_request("connection test", move |runtime| {
                    match subject {
                        Some(id) => runtime.test_chat_connection(&id),
                        None => (runtime.default_connection()).and_then(|connection| connection.test_connection()),
                    }
                    .map(|()| Answer::ConnectionTested)
                });
                settings.content.testing = Some(request);
            }
            Action::ResetSamplers => self.patch(settings_patch!(discard_sampler_overrides: true))?,
            Action::Neutralize => self.patch(settings_patch!(use_sampler_defaults: true))?,
            Action::OpenLibrary => {
                let library = Board::library(&runtime);
                self.boxes.push(Surface::Library(Box::new(library)));
            }
            Action::NewItem(kind, name) => {
                let name = runtime.save_library_object(kind, None, &name, &Map::new())?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, name);
                }
            }
            Action::OpenFiles(pick) => {
                let state = runtime.file_dialog();
                let (dir, fallback) = match state.directory.clone() {
                    Some(dir) => (dir, Some(files::home())),
                    None => (files::home(), None),
                };
                let listing = files::list(dir, fallback, state.hidden, pick.extensions());
                let request = runtime.start_request("directory listing", listing);
                self.boxes.push(Surface::Files(Box::new(Files::new(pick, state, request))));
            }
            Action::Browse(dir, hidden) => {
                if let Some(Surface::Files(files)) = self.boxes.last_mut() {
                    let listing = files::list(dir, None, hidden, files.pick.extensions());
                    files.loading = Some(runtime.start_request("directory listing", listing));
                }
            }
            Action::Pick(path) => {
                let Some(Surface::Files(files)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                files.state.directory = path.parent().map(Path::to_owned);
                files.writing = files.pick == Pick::ImportTranscript;
                files.loading = Some(match files.pick {
                    Pick::ImportTranscript => {
                        runtime.start_request("transcript import", files::import_transcript(path))
                    }
                    _ => runtime.start_request("file read", files::read(path)),
                });
                runtime.save_file_dialog(&files.state)?;
            }
            Action::Save(path, replace) => {
                let Some(Surface::Files(files)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                files.state.directory = path.parent().map(Path::to_owned);
                files.writing = true;
                let save = files::save(files.pick.clone(), path, replace);
                files.loading = Some(runtime.start_request("export", save));
                runtime.save_file_dialog(&files.state)?;
            }
            Action::ImportTranscript => {
                self.refuse_streaming()?;
                return self.act(Action::OpenFiles(Pick::ImportTranscript));
            }
            Action::StartExport => {
                self.refuse_streaming()?;
                let include = Include::from_ui(&self.ui);
                let opening = self.opening.iter().map(|(id, _)| id.clone());
                let loading: Vec<String> = (self.open_chats().filter(|chat| chat.partial()))
                    .map(|chat| chat.id.clone())
                    .chain(opening)
                    .collect();
                if let Some(Surface::Picker(picker)) = self.boxes.last_mut()
                    && !picker.chosen().is_some_and(|entry| loading.contains(&entry.id))
                {
                    picker.ask_format(include);
                }
            }
            Action::ExportTranscript(transcript) => {
                let parts = transcript.format.parts();
                if !parts.is_empty() {
                    runtime.update_ui(&transcript.include.ui_values(parts))?;
                    self.ui = runtime.config().ui;
                }
                return self.act(Action::OpenFiles(Pick::ExportTranscript(transcript)));
            }
        }
        Ok(())
    }

    fn branch(&mut self, branching: Branching) -> Outcome {
        let id = self.chat_id()?;
        let request = self.runtime.start_branch(&id, branching.clone());
        if let Some(chat) = &mut self.chat {
            chat.pending = Some((request, branching));
        }
        Ok(())
    }

    fn branched(&mut self, request: u64, answer: runtime::Result<Answer>) {
        let awaits = |chat: &Chat| chat.pending.as_ref().is_some_and(|(awaited, _)| *awaited == request);
        let shown = self.chat.as_ref().is_some_and(awaits);
        let mut held = self.parked.iter_mut().chain(&mut self.temporary).map(|(chat, transcript)| (chat, transcript));
        let found = match self.chat.as_mut().filter(|_| shown) {
            Some(chat) => Some((chat, &mut self.transcript)),
            None => held.find(|(chat, _)| awaits(chat)),
        };
        let Some((chat, transcript)) = found else {
            return;
        };
        let Some((_, branching)) = chat.pending.take() else {
            return;
        };
        let branch = match answer {
            Ok(Answer::Branched(branch)) => *branch,
            Ok(_) => return,
            Err(error) => {
                let id = chat.id.clone();
                return self.report_on(&id, Failure::from(error).shown());
            }
        };
        let renamed = chat.branched(branch);
        rename_in(transcript, &renamed);
        if matches!(branching, Branching::Move(..)) {
            transcript.follow = true;
        }
        if shown {
            self.rename_shown(&renamed);
        }
        self.refresh();
    }

    fn rename_shown(&mut self, renamed: &HashMap<String, String>) {
        for end in [&mut self.selection.anchor, &mut self.selection.head].into_iter().flatten() {
            chat::rename(&mut end.key, renamed);
        }
        for turn in self.menu.iter_mut().flat_map(|menu| &mut menu.turns) {
            if let Some(copy) = renamed.get(turn) {
                turn.clone_from(copy);
            }
        }
    }

    fn creatable(&mut self) -> bool {
        let Err(error) = self.runtime.default_settings() else {
            return true;
        };
        self.set_notice(Some(Failure::from(error).shown()));
        false
    }

    fn refuse_streaming(&self) -> Outcome {
        match self.streaming() {
            true => Err(runtime::Error::from(ashyo::chat::Error::StreamingInProgress).into()),
            false => Ok(()),
        }
    }

    fn start_opening(&mut self, id: String) {
        match self.chat.take() {
            Some(chat) if chat.view.temporary => {
                self.temporary = Some((chat, std::mem::take(&mut self.transcript)));
            }
            chat => {
                self.chat = chat;
                self.leave_chat();
            }
        }
        self.close_picker();
        self.set_focus(Focus::Composer);
        let picked = self.opening.iter().position(|(opening, _)| *opening == id);
        let opening = match picked {
            Some(at) => self.opening.remove(at),
            None => {
                self.runtime.start_open_chat(&id, self.transcript_rows());
                let label = self.chat_label(&id);
                (id, label)
            }
        };
        self.opening.push(opening);
    }

    fn unopened(&mut self) {
        if self.chat.is_some() || !self.opening.is_empty() {
            return;
        }
        match self.temporary.take() {
            Some((chat, transcript)) => self.present(chat, transcript),
            None => self.show_next(),
        }
    }

    fn chat_label(&self, id: &str) -> String {
        (self.runtime.catalog_entry(id)).map_or_else(|| id.to_owned(), |entry| entry.display_name)
    }

    fn awaited(&mut self, chat_id: &str) -> bool {
        if self.quit || !self.saving.is_empty() {
            return false;
        }
        if self.open_chats().any(|chat| chat.id == chat_id) {
            self.opening.retain(|(id, _)| id != chat_id);
            return false;
        }
        self.opening.iter().any(|(id, _)| id == chat_id)
    }

    fn opened(&mut self, chat_id: &str, view: Result<ChatView, Failure>) {
        if !self.awaited(chat_id) {
            return;
        }
        let view = match view {
            Ok(view) => view,
            Err(failure) => return self.laid(chat_id, Err(failure)),
        };
        let runtime = Arc::clone(&self.runtime);
        let (id, ui, screen, now) = (chat_id.to_owned(), self.ui.clone(), self.size.0, self.now());
        let laying = thread::Builder::new()
            .name("lay-out".to_owned())
            .spawn(move || {
                let chat = Chat::viewed(&runtime, id, view)?;
                let mut blocks = chat.blocks(&look_at(&chat, screen, now, &ui));
                blocks.settle();
                Ok((chat, blocks))
            })
            .expect("the OS starts a thread");
        self.laying.push((chat_id.to_owned(), laying));
    }

    fn lay_down(&mut self) {
        while let Some(at) = self.laying.iter().position(|(_, laying)| laying.is_finished()) {
            let (id, laying) = self.laying.remove(at);
            self.kept = None;
            let laid = laying.join().unwrap_or(Err(runtime::Error::Panicked("layout")));
            self.laid(&id, laid.map_err(Failure::from));
        }
    }

    fn laid(&mut self, chat_id: &str, laid: Result<(Chat, Blocks), Failure>) {
        if !self.awaited(chat_id) {
            return;
        }
        let newest = self.opening.last().is_some_and(|(id, _)| id == chat_id);
        self.opening.retain(|(id, _)| id != chat_id);
        let (mut chat, blocks) = match laid {
            Ok(laid) => laid,
            Err(failure) => {
                self.fail(failure);
                self.unopened();
                self.refresh();
                return;
            }
        };
        let batch = chat.sync(&self.runtime, &look_at(&chat, self.size.0, self.now(), &self.ui));
        let transcript = Transcript { blocks, ..Transcript::bottom() };
        if newest && self.chat.is_none() {
            self.show_chat(chat, transcript);
        } else {
            self.parked.insert(0, (chat, transcript));
        }
        self.estimate(batch);
        self.refresh();
    }

    fn lay_parked(&mut self, chat_id: &str) {
        let (screen, now, ui) = (self.size.0, self.now(), &self.ui);
        let Some((chat, transcript)) = self.parked.iter_mut().find(|(chat, _)| chat.id == chat_id) else {
            return;
        };
        if let Some(next) = chat.arrange(&mut transcript.blocks, &look_at(chat, screen, now, ui)) {
            transcript.blocks.adopt(next);
        }
    }

    fn sync(&mut self, chat_id: &str) {
        let (runtime, screen, now, ui) = (Arc::clone(&self.runtime), self.size.0, self.now(), self.ui.clone());
        let Some(chat) = self.open_chat_mut(chat_id) else {
            return;
        };
        let batch = chat.sync(&runtime, &look_at(chat, screen, now, &ui));
        self.estimate(batch);
        self.lay_parked(chat_id);
        self.relist_menu();
    }

    fn estimate(&mut self, batch: Option<Batch>) {
        let Some(batch) = batch else {
            return;
        };
        let (jobs, _) = self.estimating.get_or_insert_with(estimator);
        let _ = jobs.send(batch);
    }

    fn merge_estimates(&mut self) {
        while let Some(batch) = self.estimating.as_ref().and_then(|(_, results)| results.try_recv().ok()) {
            self.merge(batch);
        }
    }

    fn merge(&mut self, batch: Batch) {
        let id = batch.chat.clone();
        if self.open_chat_mut(&id).is_some_and(|chat| chat.merge(batch)) {
            self.lay_parked(&id);
            self.relist_menu();
        }
    }

    fn load_failed(&mut self, chat_id: &str, failure: Failure) {
        self.opening.retain(|(id, _)| id != chat_id);
        self.parked.retain(|(chat, _)| chat.id != chat_id);
        if self.chat.as_ref().is_some_and(|chat| chat.id == chat_id) {
            self.chat = None;
            self.show_next();
        } else {
            self.unopened();
        }
        self.fail(failure);
        self.refresh();
    }

    fn branches_failed(&mut self, chat_id: &str, error: runtime::Error) {
        let notice = match &error {
            runtime::Error::BranchesNotLoaded { reason, .. } => format!("Could not load the other branches: {reason}"),
            error => error.to_string(),
        };
        let failure = Failure::from(error);
        let opening = self.opening.iter().any(|(id, _)| id == chat_id);
        match self.open_chat_mut(chat_id) {
            Some(chat) => chat.failed = Some((notice, failure)),
            None if opening => self.close_unloaded(chat_id, failure),
            None => {}
        }
        self.close_failed();
    }

    fn close_failed(&mut self) {
        let idle = |chat: &&Chat| chat.live.is_none() && chat.edit.is_none();
        let failed = |chat: &Chat| Some((chat.id.clone(), chat.failed.as_ref()?.1.clone()));
        let closing: Vec<(String, Failure)> = self.open_chats().filter(idle).filter_map(failed).collect();
        for (id, failure) in closing {
            self.close_unloaded(&id, failure);
        }
    }

    fn close_unloaded(&mut self, chat_id: &str, failure: Failure) {
        if let Err(e) = self.runtime.close_chat(chat_id) {
            return self.fail(e.into());
        }
        self.load_failed(chat_id, failure);
    }

    fn drop_temporary(&mut self) {
        if let Some((temporary, _)) = self.temporary.take()
            && let Err(e) = self.runtime.discard_temporary_chat(&temporary.id)
        {
            self.fail(e.into());
        }
    }

    fn show_chat(&mut self, chat: Chat, transcript: Transcript) {
        self.drop_temporary();
        self.present(chat, transcript);
        self.selection = Selection::default();
        self.menu = None;
        self.close_picker();
        self.set_focus(Focus::Composer);
    }

    fn present(&mut self, mut chat: Chat, transcript: Transcript) {
        chat.reset_mark(self.focus == Focus::Transcript);
        self.chat = Some(chat);
        self.transcript = transcript;
        self.refusal = None;
    }

    fn leave_chat(&mut self) {
        let Some(chat) = self.chat.take() else {
            return;
        };
        if chat.view.temporary {
            if let Err(e) = self.runtime.discard_temporary_chat(&chat.id) {
                self.fail(e.into());
            }
        } else {
            let transcript = std::mem::take(&mut self.transcript);
            self.parked.insert(0, (chat, transcript));
        }
    }

    fn show_next(&mut self) {
        self.selection = Selection::default();
        self.menu = None;
        self.transcript = Transcript::default();
        self.set_focus(Focus::Composer);
        if !self.parked.is_empty() {
            let (chat, transcript) = self.parked.remove(0);
            self.present(chat, transcript);
        } else if !(self.boxes.iter()).any(|surface| matches!(surface, Surface::Picker(_))) {
            self.open_picker();
        }
    }

    fn put(&mut self, turn: TurnView) {
        let Some(chat) = &mut self.chat else {
            return;
        };
        let renamed = chat.put(turn);
        if !renamed.is_empty() {
            rename_in(&mut self.transcript, &renamed);
            self.rename_shown(&renamed);
        }
    }

    fn put_edited(&mut self, turn: TurnView) {
        if let Some(chat) = &mut self.chat {
            chat.edit = None;
        }
        self.put(turn);
    }

    fn subject(&self) -> Result<Option<String>, Failure> {
        match self.boxes.last() {
            Some(Surface::Settings(settings)) => Ok(settings.content.chat_id.clone()),
            _ => self.chat_id().map(Some),
        }
    }

    fn answered(&mut self, asking: impl Fn(&Mode) -> bool) {
        let mode = match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) => &mut settings.mode,
            Some(Surface::Library(library)) => &mut library.mode,
            _ => return,
        };
        if asking(mode) {
            *mode = Mode::Rows;
        }
    }

    fn labelled(&mut self, labelled: runtime::Labelled) {
        if let Some(Surface::Tree(tree)) = self.boxes.last_mut() {
            tree.labelled(&labelled.spot);
        }
        if let Some(turn) = labelled.turn {
            self.put(turn);
        }
    }

    fn patch(&mut self, patch: SettingsPatch) -> Outcome {
        let Some(id) = self.subject()? else {
            return Ok(self.runtime.update_defaults(&patch)?);
        };
        let change = self.runtime.update_chat_settings(&id, &patch)?;
        self.runtime.start_connection_metadata_refresh(&id);
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == id) else {
            return Ok(());
        };
        if let Some(removed) = change.removed {
            chat.remove(&removed);
        }
        if let Some(turn) = change.seeded {
            self.put(turn);
        }
        Ok(())
    }

    fn set(&mut self, target: Target, value: Value) -> Outcome {
        let one = |key: &str, value: Value| Map::from_iter([(key.to_owned(), value)]);
        let patch = match target {
            Target::Select(kind) => {
                return self.act(Action::Select(kind, decode(value)?, false));
            }
            Target::Provider => settings_patch!(
                connection_provider: Some(decode::<Option<ProviderKey>>(value)?),
            ),
            Target::Protocol => {
                settings_patch!(connection_protocol: Some(decode::<Protocol>(value)?))
            }
            Target::Connection(key) => settings_patch!(connection_overrides: one(key, value)),
            Target::Sampler(key) => settings_patch!(sampler_overrides: one(key, value)),
            Target::GlobalBans => settings_patch!(global_banned_tokens: Some(decode(value)?)),
            Target::SystemPrompt => settings_patch!(system_prompt: Some(Some(decode(value)?))),
            Target::Participant(Kind::Persona, key) => {
                settings_patch!(persona_overrides: one(key, value))
            }
            Target::Participant(_, key) => settings_patch!(character_overrides: one(key, value)),
            Target::Shown(kind) => {
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, decode(value)?);
                }
                return Ok(());
            }
            Target::Item(kind, name, key) => {
                self.runtime.save_library_object(kind, Some(&name), &name, &one(&key, value))?;
                return Ok(());
            }
            Target::LoreEntry(book, index, key) => {
                self.runtime.update_lore_entry(&book, index, &one(key, value))?;
                return Ok(());
            }
            Target::Credential(..) | Target::Login(..) => return Ok(()),
            Target::Ui(key) => {
                self.runtime.update_ui(&one(key, value))?;
                let display = self.ui.reasoning_display;
                self.ui = self.runtime.config().ui;
                if self.ui.reasoning_display != display {
                    let parked = self.parked.iter_mut().map(|(chat, _)| chat);
                    for chat in self.chat.iter_mut().chain(parked) {
                        chat.open = None;
                    }
                }
                return Ok(());
            }
        };
        self.patch(patch)
    }

    fn reset(&mut self, target: Target) -> Outcome {
        let keys = |key: &str| vec![key.to_owned()];
        let patch = match target {
            Target::Provider => settings_patch!(connection_resets: keys("provider")),
            Target::Protocol => settings_patch!(connection_resets: keys("protocol")),
            Target::Connection(key) => settings_patch!(connection_resets: keys(key)),
            Target::Sampler(key) => settings_patch!(sampler_resets: keys(key)),
            Target::SystemPrompt => settings_patch!(system_prompt: Some(None)),
            Target::Participant(Kind::Persona, key) => settings_patch!(persona_resets: keys(key)),
            Target::Participant(_, key) => settings_patch!(character_resets: keys(key)),
            _ => return Err(Failure::refusal("Nothing to reset.")),
        };
        self.patch(patch)
    }

    pub fn start_listing(&self, listing: Listing) -> u64 {
        let list = Arc::clone(&self.list_models);
        self.runtime.start_request("model listing", move |runtime| list(runtime, &listing).map(Answer::Models))
    }

    fn generate(&mut self, generate: Generate) -> Outcome {
        let id = self.chat_id()?;
        let runtime = &self.runtime;
        let generation = match &generate {
            Generate::Send(content) => runtime.prepare_chat_send(&id, content),
            Generate::Sysgen(prompt) => runtime.prepare_chat_sysgen(&id, prompt),
            Generate::Swipe(turn) => runtime.prepare_chat_swipe(&id, turn),
            Generate::Continue(turn) => runtime.prepare_chat_continue(&id, turn),
        }?;
        if let Generate::Send(_) = &generate {
            self.composer.take();
            self.dock = None;
        }
        let started = self.now();
        if let Some(chat) = &mut self.chat {
            chat.edit = None;
            chat.live = Some(Live::new(generate, started));
        }
        let runtime = Arc::clone(&self.runtime);
        let stream = thread::Builder::new()
            .name("stream".to_owned())
            .spawn(move || runtime.stream(generation))
            .expect("failed to spawn the stream thread");
        self.streams.insert(id, stream);
        Ok(())
    }

    pub fn drain_events(&mut self) {
        while let Some(event) = self.deferred.pop_front().or_else(|| self.events.try_recv().ok()) {
            self.handle_event(event);
        }
        self.lay_down();
        self.merge_estimates();
    }

    pub fn start_searches(&mut self) {
        let mut started = None;
        for surface in &mut self.boxes {
            if let Surface::Tree(tree) = surface
                && let Some(job) = tree.job()
            {
                let request = self.runtime.start_request("tree search", move |_| Ok(Answer::Worked(Worked(job()))));
                tree.started(request);
                started = Some((request, tree.patience()));
            }
        }
        if let Some((request, patience)) = started {
            self.await_search(request, patience);
        }
    }

    fn await_search(&mut self, request: u64, patience: Duration) {
        let deadline = Instant::now() + patience;
        while self.searching(request) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            match self.events.recv_timeout(left) {
                Ok(StreamEvent::Answered { request: answered, answer }) if answered == request => {
                    self.answer(request, Ok(answer));
                }
                Ok(StreamEvent::Refused { request: refused, error }) if refused == request => {
                    self.answer(request, Err(error));
                }
                Ok(event) => self.deferred.push_back(event),
                Err(_) => return,
            }
        }
    }

    fn searching(&self, request: u64) -> bool {
        (self.boxes.iter()).any(|surface| matches!(surface, Surface::Tree(tree) if tree.awaits(request)))
    }

    pub fn handle_event(&mut self, event: StreamEvent) {
        self.kept = None;
        match event {
            StreamEvent::Start { chat_id, turn } => {
                let Some(live) = self.open_chat_mut(&chat_id).and_then(|chat| chat.live.as_mut()) else {
                    return;
                };
                live.turn = Some(turn.clone());
                if matches!(live.generate, Generate::Continue(_)) {
                    self.outcome(&chat_id, Some(turn));
                }
            }
            StreamEvent::Append { chat_id, turn } => {
                if let Some(chat) = self.open_chat_mut(&chat_id) {
                    chat.put(turn);
                }
            }
            StreamEvent::Update { chat_id, turn } => {
                if let Some(chat) = self.open_chat_mut(&chat_id) {
                    chat.replace(turn);
                }
            }
            StreamEvent::Delta {
                chat_id,
                turn_id,
                content,
                reasoning,
                content_duration,
                reasoning_duration,
                reply_received_time,
            } => {
                let Some(chat) = self.open_chat_mut(&chat_id) else {
                    return;
                };
                let Some(live) = &mut chat.live else {
                    return;
                };
                live.content.push_str(&content);
                live.reasoning.push_str(&reasoning);
                live.content_duration = content_duration;
                live.reasoning_duration = reasoning_duration;
                live.reply_received_time = reply_received_time.or(live.reply_received_time);
                live.received = true;
                if matches!(live.generate, Generate::Continue(_)) {
                    let durations = (content_duration, reasoning_duration);
                    let texts = (content.as_str(), reasoning.as_str());
                    chat.append_delta(&turn_id, texts, durations, reply_received_time);
                }
            }
            StreamEvent::Finished { chat_id, turn } | StreamEvent::Stopped { chat_id, turn } => {
                self.outcome(&chat_id, Some(turn));
                self.finish(&chat_id);
            }
            StreamEvent::Discarded { chat_id, turn } => {
                self.outcome(&chat_id, turn);
                self.finish(&chat_id);
            }
            StreamEvent::Failed { chat_id, error } => {
                let turn = self.continued(&chat_id);
                self.outcome(&chat_id, turn);
                self.finish(&chat_id);
                self.report_on(&chat_id, Report::Failure(error.to_string()));
            }
            StreamEvent::Answered { request, answer } => self.answer(request, Ok(answer)),
            StreamEvent::Notice { request, text } => {
                if self.login.as_ref().is_some_and(|login| login.request == request) {
                    self.login_note = Some(text.clone());
                }
                for surface in &mut self.boxes {
                    if let Surface::Settings(settings) = surface
                        && pending(&settings.content, request)
                    {
                        settings.content.login_note = Some(text.clone());
                        settings.rebuild();
                    }
                }
            }
            StreamEvent::Refused { request, error } => self.answer(request, Err(error)),
            StreamEvent::Refreshed { chat_id } => {
                let runtime = Arc::clone(&self.runtime);
                let shown = self.chat.as_ref().is_some_and(|chat| chat.id == chat_id);
                if shown {
                    self.refresh();
                } else if let Some(chat) = self.open_chat_mut(&chat_id) {
                    let failure = chat.refresh(&runtime).err().map(Failure::from);
                    if let Some(failure) = unseen(&mut chat.refresh_failed, failure) {
                        chat.note(failure.shown());
                    }
                }
            }
            StreamEvent::RefreshFailed { chat_id, error } => {
                if self.open_chat_mut(&chat_id).is_some() {
                    self.report_on(&chat_id, Failure::from(error).shown());
                }
            }
            StreamEvent::Opened { chat_id, view } => self.opened(&chat_id, Ok(*view)),
            StreamEvent::OpenFailed { chat_id, error } => self.opened(&chat_id, Err(error.into())),
            StreamEvent::Loaded { chat_id } => self.sync(&chat_id),
            StreamEvent::LoadFailed { chat_id, error } => self.load_failed(&chat_id, error.into()),
            StreamEvent::BranchesFailed { chat_id, error } => self.branches_failed(&chat_id, error),
            StreamEvent::Saved { .. } => {
                if !self.saving.is_empty() {
                    let unwritten = self.runtime.unwritten();
                    self.saving.retain(|(id, _)| unwritten.contains(id));
                }
            }
            StreamEvent::WriteFailed { chat_id, error } => self.report_on(&chat_id, Report::Failure(error.to_string())),
            StreamEvent::Flushed { failures } => {
                self.flushed = true;
                self.left.extend(failures);
                self.saving.clear();
                self.quit = true;
            }
            StreamEvent::Rescanned => self.refresh(),
        }
    }

    fn report_on(&mut self, chat_id: &str, report: Report) {
        let shown = self.chat.as_ref().is_some_and(|chat| chat.id == chat_id);
        match self.open_chat_mut(chat_id) {
            Some(chat) if !shown => chat.note(report),
            _ => self.show(report),
        }
    }

    pub fn answer(&mut self, request: u64, answer: runtime::Result<Answer>) {
        if self.open_chats().any(|chat| chat.pending.as_ref().is_some_and(|(awaited, _)| *awaited == request)) {
            return self.branched(request, answer);
        }
        for surface in &mut self.boxes {
            if let Surface::Tree(tree) = surface
                && tree.awaits(request)
            {
                let found = match answer {
                    Ok(Answer::Worked(Worked(found))) => Some(found),
                    _ => None,
                };
                return tree.answered(found);
            }
        }
        let browsing =
            (self.boxes.iter()).position(|surface| matches!(surface, Surface::Files(files) if files.awaits(request)));
        if let Some(at) = browsing {
            return self.browsed(at, answer);
        }
        if let Ok(Answer::Worked(_)) = answer {
            #[cfg(test)]
            DROPPED_SEARCHES.with(|count| count.set(count.get() + 1));
            return;
        }
        if let Some(Dock { source: Source::Loading(awaited, current), .. }) = &self.dock
            && *awaited == request
        {
            let current = current.clone();
            self.dock = None;
            match answer {
                Ok(Answer::Models(models)) => {
                    self.dock = Some(Dock::models(models, current, self.composer.text()));
                }
                Ok(_) => {}
                Err(e) => self.fail(e.into()),
            }
            return;
        }
        let inspecting = self
            .boxes
            .iter()
            .position(|surface| matches!(surface, Surface::Inspector(inspector) if inspector.loading == Some(request)));
        if let Some(at) = inspecting {
            let Surface::Inspector(inspector) = &self.boxes[at] else {
                return;
            };
            let generate = inspector.generate.clone();
            let inspected = match answer {
                Ok(Answer::Inspection(inspection)) => Ok(Inspector::new(*inspection, generate)),
                Ok(_) => return,
                Err(message) => Err(message),
            };
            match inspected {
                Ok(inspector) => self.boxes[at] = Surface::Inspector(inspector),
                Err(e) => {
                    self.boxes.remove(at);
                    self.fail(e.into());
                }
            }
            return;
        }
        let login = |settings: &Settings| pending(settings, request) || settings.logging_out == Some(request);
        let ours = self.login.as_ref().is_some_and(|login| login.request == request);
        let logging = ours
            || (self.boxes.iter()).any(|surface| matches!(surface, Surface::Settings(board) if login(&board.content)));
        if logging {
            if ours {
                self.login = None;
                self.login_note = None;
            }
            for surface in &mut self.boxes {
                if let Surface::Settings(settings) = surface
                    && login(&settings.content)
                {
                    settings.content.logging_in = None;
                    settings.content.logging_out = None;
                    settings.content.login_note = None;
                }
            }
            self.refresh();
            if let Err(e) = answer {
                self.fail(e.into());
            }
            return;
        }
        let testing = self
            .boxes
            .iter()
            .any(|surface| matches!(surface, Surface::Settings(settings) if settings.content.testing == Some(request)));
        if testing {
            self.refresh();
            for surface in &mut self.boxes {
                if let Surface::Settings(settings) = surface
                    && settings.content.testing == Some(request)
                {
                    settings.content.testing = None;
                    settings.content.judge(answer.as_ref().map(|_| ()).map_err(ToString::to_string));
                    settings.rebuild();
                }
            }
            return;
        }
        let mut answered = None;
        for surface in &mut self.boxes {
            let result = match surface {
                Surface::Settings(board) if board.awaits(request) => board.answer(answer),
                Surface::Library(board) if board.awaits(request) => board.answer(answer),
                _ => continue,
            };
            answered = Some(result);
            break;
        }
        if let Some(Err(e)) = answered {
            self.fail(e.into());
        }
    }

    fn browsed(&mut self, at: usize, answer: runtime::Result<Answer>) {
        let Surface::Files(files) = &mut self.boxes[at] else {
            return;
        };
        (files.loading, files.writing) = (None, false);
        let worked = match answer {
            Ok(Answer::Worked(Worked(worked))) => worked,
            Ok(_) => return,
            Err(e) => return self.fail(e.into()),
        };
        let worked = match worked.downcast::<Listed>() {
            Ok(listed) => {
                let hidden = files.state.hidden;
                files.listed(*listed);
                if files.state.hidden != hidden
                    && let Err(e) = self.runtime.save_file_dialog(&files.state)
                {
                    self.fail(e.into());
                }
                return;
            }
            Err(worked) => worked,
        };
        let worked = match worked.downcast::<Saved>() {
            Ok(saved) => {
                if let Some(path) = files.saved(*saved) {
                    self.boxes.remove(at);
                    self.refresh();
                    self.show(Report::Notice(format!("Exported to {}.", path.display())));
                }
                return;
            }
            Err(worked) => worked,
        };
        let worked = match worked.downcast::<Transcribed>() {
            Ok(transcribed) => return self.transcribed(at, transcribed.0),
            Err(worked) => worked,
        };
        let Ok(read) = worked.downcast::<Read>() else {
            return;
        };
        match read.0.and_then(|body| self.runtime.import_item(&body).map_err(Failure::from)) {
            Ok((kind, name)) => {
                self.boxes.remove(at);
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.reveal(kind, name);
                }
                self.refresh();
            }
            Err(failure) => self.refused(at, failure),
        }
    }

    fn refused(&mut self, at: usize, failure: Failure) {
        match &mut self.boxes[at] {
            Surface::Files(files) if failure.refusal => files.note = Some(failure.text),
            _ => self.fail(failure),
        }
    }

    fn transcribed(&mut self, at: usize, imported: Result<runtime::Imported, Failure>) {
        let imported = match imported {
            Ok(imported) => imported,
            Err(failure) => return self.refused(at, failure),
        };
        self.boxes.remove(at);
        self.refresh();
        if let (Some(Surface::Picker(picker)), Some(first)) = (self.boxes.last_mut(), imported.chats.first()) {
            picker.highlight(first);
        }
        let notice = match (imported.chats.len(), imported.messages) {
            (1, 1) => "Imported 1 message.".to_owned(),
            (1, messages) => format!("Imported {messages} messages."),
            (chats, _) => format!("Imported {chats} chats."),
        };
        self.show(Report::Notice(notice));
    }

    fn continued(&self, chat_id: &str) -> Option<TurnView> {
        let live = self.open_chats().find(|chat| chat.id == chat_id)?.live.as_ref()?;
        let Generate::Continue(turn) = &live.generate else {
            return None;
        };
        self.runtime.turn_view(chat_id, turn).ok()
    }

    fn outcome(&mut self, chat_id: &str, turn: Option<TurnView>) {
        let Some(turn) = turn else {
            return;
        };
        if self.chat.as_ref().is_some_and(|chat| chat.id == chat_id) {
            return self.put(turn);
        }
        let mut held = self.parked.iter_mut().chain(&mut self.temporary);
        if let Some((chat, transcript)) = held.find(|(chat, _)| chat.id == chat_id) {
            rename_in(transcript, &chat.put(turn));
        }
    }

    fn finish(&mut self, chat_id: &str) {
        if let Some(chat) = self.open_chat_mut(chat_id) {
            chat.live = None;
            chat.bound_notes();
        }
        if let Some(stream) = self.streams.remove(chat_id) {
            let _ = stream.join();
        }
        self.refresh();
        self.close_failed();
    }
}

fn rename_in(transcript: &mut Transcript, renamed: &HashMap<String, String>) {
    transcript.blocks.rename(renamed);
    if let Some((key, _)) = &mut transcript.anchor {
        chat::rename(key, renamed);
    }
    for (turn, message, _) in &mut transcript.matches {
        for id in [turn, message] {
            if let Some(copy) = renamed.get(id) {
                id.clone_from(copy);
            }
        }
    }
}

fn pending(settings: &Settings, request: u64) -> bool {
    (settings.logging_in.as_ref()).is_some_and(|login| login.request == request)
}

fn select_patch(kind: Kind, name: Option<String>, discard: bool) -> Result<SettingsPatch, Failure> {
    Ok(match kind {
        Kind::Connection => settings_patch!(connection_preset: Some(name)),
        Kind::ChatCompletions | Kind::TextCompletions => settings_patch!(
            sampler_preset: Some(name),
            discard_sampler_overrides: discard,
        ),
        Kind::SystemPrompt => settings_patch!(
            system_prompt_preset: Some(name),
            discard_system_prompt_override: discard,
        ),
        Kind::ContextTemplate => settings_patch!(context_template: Some(name)),
        Kind::InstructTemplate => settings_patch!(instruct_template: Some(name)),
        Kind::Persona => {
            settings_patch!(persona: Some(name.ok_or(Failure::refusal("A persona is always selected."))?))
        }
        Kind::Character => {
            settings_patch!(character: Some(name.ok_or(Failure::refusal("A character is always selected."))?))
        }
        Kind::LoreBook => return Err(Failure::refusal("A chat uses its character's lore book.")),
    })
}

impl App {
    pub fn leave(&mut self) {
        let closed = self.close_all();
        self.left.extend(closed.err());
        let name = |id: &String| self.runtime.catalog_entry(id).map_or_else(|| id.clone(), |entry| entry.display_name);
        self.saving = self.runtime.unwritten().iter().map(|id| (id.clone(), name(id))).collect();
        self.boxes.clear();
        self.menu = None;
        self.search = None;
        self.quit_prompt = None;
        if self.saving.is_empty() {
            self.quit = true;
        } else {
            self.runtime.start_flush();
        }
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        let mut failures = std::mem::take(&mut self.left);
        failures.extend(self.close_all().err());
        if !self.flushed {
            failures.extend(self.runtime.flush());
        }
        self.flushed = true;
        if failures.is_empty() { Ok(()) } else { Err(failures.join("; ")) }
    }

    fn close_all(&mut self) -> Result<(), String> {
        let held = self.parked.drain(..).chain(self.temporary.take()).map(|(chat, _)| chat);
        let chats: Vec<Chat> = self.chat.take().into_iter().chain(held).collect();
        for chat in &chats {
            if chat.live.is_some() {
                let _ = self.runtime.cancel_streaming(&chat.id);
            }
        }
        self.runtime.stop();
        for (_, stream) in self.streams.drain() {
            let _ = stream.join();
        }
        let mut result = Ok(());
        for chat in chats {
            if let Err(e) = self.runtime.close_chat(&chat.id) {
                result = result.and(Err(e.to_string()));
            }
        }
        result
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Err(message) = self.shutdown() {
            eprintln!("ashyo: {message}");
            error!("{message}");
        }
    }
}
