use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ashyo::auth::Method;
use ashyo::chat::{Role, SettingsPatch, Spot, Timing, TreeViewKind};
use ashyo::config::{ImportedItem, Kind, Protocol, ProviderKey, Ui};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{self, Answer, Branching, Direction, HistoryEntry, Preview, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::transcript::Include;
use ashyo::view::{ChatView, TreeView, TurnView};
use log::error;
use serde_json::{Map, Value};
use tui_logger::TuiWidgetState;
use uuid::Uuid;

use super::alert::{self, Ending, Notifier};
use super::board::{Board, Choosing, Mode};
use super::chat::{Batch, Blocks, Chat, Key, Look, Match, Stamp};
use super::completion::Dock;
use super::composer::Composer;
use super::editor::Editor;
use super::field::{Field, Target};
use super::files::{self, ChatExport, Files, Pick};
use super::inspector::{Inspector, Itemization};
use super::logs::Logs;
use super::picker::{Entry, Picker};
use super::popup::Popup;
use super::session::Session;
use super::settings::{Login, login_under_way};
use super::surface::{Answered, Surface};
use super::tree::Tree;

const DRAFT_PAUSE: Duration = Duration::from_secs(1);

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
    Swipe(Uuid),
    Continue(Uuid),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub generate: Generate,
    pub content: String,
    pub reasoning: String,
    pub timing: Timing,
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
            timing: Timing::default(),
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
    RenameListedChat(String, String),
    DeleteChat(String),
    CloseChat,
    AddMessage(Role, String),
    Generate(Generate),
    Previewed(Generate, Box<Preview>),
    Inspect(Generate),
    Stop,
    EditMessage(Uuid, Uuid, String),
    EditReasoning(Uuid, Uuid, String),
    SetTurnsEnabled(Vec<Uuid>, bool),
    DeleteMessage(Uuid, Uuid),
    DeleteTurns(Vec<Uuid>),
    MoveTurns(Vec<Uuid>, usize),
    CycleTurn(Uuid, Direction),
    Itemization(Uuid),
    Copy(String),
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
    OpenLogs,
    ReadLogFile,
    Find,
    NewItem(Kind, String),
    OpenFiles(Pick),
    Browse(PathBuf, bool),
    Pick(PathBuf),
    Save(PathBuf, bool),
    ImportCard(String, Vec<u8>, bool),
    AddEntry(Target, Value),
    SendLoreEntry { book: String, index: usize, to: String, moving: bool },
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

#[derive(Debug, Clone, PartialEq)]
pub enum Asked {
    Confirm(Action),
    Code(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageMenu {
    pub turns: Vec<Uuid>,
    pub popup: Popup,
    pub pending: Option<(Asked, Option<usize>)>,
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

#[derive(Debug)]
pub enum Awaiting {
    Box,
    Branch(String),
    Dock(Option<String>),
    Login(Login),
    Logout,
    Test,
    Alert,
}

pub struct App {
    pub runtime: Arc<Runtime>,
    events: Receiver<StreamEvent>,
    deferred: VecDeque<StreamEvent>,
    pub ui: Ui,
    pub shown: Option<Session>,
    pub parked: Vec<Session>,
    laying: Vec<(String, JoinHandle<Laid>)>,
    estimating: Option<(Sender<Batch>, Receiver<Batch>)>,
    pub pending: HashMap<u64, Awaiting>,
    pub boxes: Vec<Surface>,
    pub composer: Composer,
    pub composer_offset: usize,
    typing: (u64, Option<Instant>),
    pub focus: Focus,
    pub dock: Option<Dock>,
    pub history: Vec<HistoryEntry>,
    pub recall: Option<(usize, String)>,
    history_failed: Option<String>,
    refresh_failed: Option<String>,
    pub drag: Option<Drag>,
    pub quit_prompt: Option<Focus>,
    pub search: Option<Editor>,
    pub prompt_offset: usize,
    pub quit_armed: Option<Instant>,
    pub esc_armed: Option<Instant>,
    pub notice: Option<Report>,
    pub notice_drawn: bool,
    pub refusal: Option<String>,
    pub quit: bool,
    flushed: bool,
    pub saving: Vec<(String, String)>,
    pub opening: Vec<(String, String)>,
    pub temporary: Option<Session>,
    left: Vec<String>,
    pub clock: Box<dyn Fn() -> Instant>,
    started: (jiff::Timestamp, Instant),
    pub list_models: ListModels,
    pub list_model_providers: ListModelProviders,
    pub read_clipboard: Box<dyn Fn() -> Result<String, String>>,
    pub capture: Option<Capture>,
    pub output: Vec<String>,
    pub terminal_focused: bool,
    pub notify: Notifier,
    pub size: (u16, u16),
    pub layout: super::frame::Layout,
    pub logging: bool,
    log_view: Arc<TuiWidgetState>,
}

type Outcome = Result<(), Failure>;

#[cfg(test)]
thread_local! {
    pub static VIEWED_TREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static REFRESHED_CHATS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn tree_view(runtime: &Runtime, id: &str) -> runtime::Result<TreeView> {
    #[cfg(test)]
    VIEWED_TREES.with(|count| count.set(count.get() + 1));
    runtime.tree_view(id)
}

type Laid = runtime::Result<Session>;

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

fn listed_refusal(error: runtime::Error) -> Failure {
    match error {
        runtime::Error::ChatSaving => Failure::refusal(super::input::SAVING),
        runtime::Error::ChatOpening => Failure::refusal(super::input::OPENING),
        error => error.into(),
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|e| Failure::refusal(e.to_string()))
}

fn login_in(pending: &HashMap<u64, Awaiting>) -> Option<&Login> {
    pending.values().find_map(|awaiting| match awaiting {
        Awaiting::Login(login) => Some(login),
        _ => None,
    })
}

impl App {
    pub fn new(runtime: Arc<Runtime>, events: Receiver<StreamEvent>) -> App {
        let ui = runtime.config().ui;
        let mut app = App {
            runtime,
            events,
            deferred: VecDeque::new(),
            ui,
            shown: None,
            parked: Vec::new(),
            laying: Vec::new(),
            estimating: None,
            pending: HashMap::new(),
            boxes: Vec::new(),
            composer: Composer::default(),
            composer_offset: 0,
            typing: (0, None),
            focus: Focus::Composer,
            dock: None,
            history: Vec::new(),
            recall: None,
            history_failed: None,
            refresh_failed: None,
            drag: None,
            quit_prompt: None,
            search: None,
            prompt_offset: 0,
            quit_armed: None,
            esc_armed: None,
            notice: None,
            notice_drawn: false,
            refusal: None,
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
            terminal_focused: false,
            notify: Arc::new(alert::notify_send),
            size: (80, 24),
            layout: super::frame::Layout::default(),
            logging: true,
            log_view: Arc::new(TuiWidgetState::new()),
        };
        match app.runtime.history().read() {
            Ok(history) => app.history = history,
            Err(e) => app.history_failure(e),
        }
        app.open_picker();
        if app.runtime.first_run() {
            match Board::first_run(&app.runtime) {
                Ok(settings) => app.open_box(Surface::Board(Box::new(settings))),
                Err(e) => app.fail(e.into()),
            }
        }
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

    pub fn chat(&self) -> Option<&Chat> {
        self.shown.as_ref().map(|session| &session.chat)
    }

    pub fn chat_mut(&mut self) -> Option<&mut Chat> {
        self.shown.as_mut().map(|session| &mut session.chat)
    }

    pub fn transcript(&self) -> Option<&Transcript> {
        self.shown.as_ref().map(|session| &session.transcript)
    }

    pub fn transcript_mut(&mut self) -> Option<&mut Transcript> {
        self.shown.as_mut().map(|session| &mut session.transcript)
    }

    pub fn menu(&self) -> Option<&MessageMenu> {
        self.shown.as_ref()?.menu.as_ref()
    }

    pub fn live(&self) -> Option<&Live> {
        self.chat()?.live.as_ref()
    }

    pub fn streaming(&self) -> bool {
        self.open_chats().any(|chat| chat.live.is_some())
    }

    pub fn editing(&self) -> bool {
        self.open_chats().any(|chat| chat.edit.is_some())
    }

    pub fn open_chats(&self) -> impl Iterator<Item = &Chat> {
        self.shown.iter().chain(&self.parked).chain(&self.temporary).map(|session| &session.chat)
    }

    #[cfg(test)]
    pub fn open_chats_named(&self, id: &str) -> usize {
        self.open_chats().filter(|chat| chat.id == id).count()
    }

    fn open_session_mut(&mut self, id: &str) -> Option<&mut Session> {
        let mut sessions = self.shown.iter_mut().chain(&mut self.parked).chain(&mut self.temporary);
        sessions.find(|session| session.chat.id == id)
    }

    fn open_chat_mut(&mut self, id: &str) -> Option<&mut Chat> {
        self.open_session_mut(id).map(|session| &mut session.chat)
    }

    fn picker_entries(&self) -> (Vec<Entry>, Vec<Entry>) {
        let open: Vec<Entry> = (self.open_chats())
            .filter(|chat| !chat.temporary)
            .map(|chat| Entry {
                id: chat.id.clone(),
                label: (chat.name.clone())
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
        self.open_box(Surface::Picker(Picker::new(open, disk, &self.ui)));
        self.runtime.start_rescan();
    }

    pub fn open_tree(&mut self) {
        let Some(Session { chat, .. }) = self.shown.as_mut().filter(|session| !session.chat.loading()) else {
            return;
        };
        let opened = self.runtime.tree_revision(&chat.id).and_then(|built| match chat.tree.take() {
            Some(kept) if kept.built == built => Ok(Tree::opened(kept)),
            _ => Ok(Tree::new(tree_view(&self.runtime, &chat.id)?, built)),
        });
        match opened {
            Ok(tree) => self.open_box(Surface::Tree(Box::new(tree))),
            Err(e) => self.fail(e.into()),
        }
    }

    fn open_box(&mut self, surface: Surface) {
        if let Some(Surface::Board(board)) = self.boxes.last_mut() {
            board.cover();
        }
        self.boxes.push(surface);
    }

    fn close_tree(&mut self) {
        while let Some(at) = self.boxes.iter().position(|surface| matches!(surface, Surface::Tree(_))) {
            let surface = self.boxes.remove(at);
            self.put_away(surface);
        }
    }

    fn put_away(&mut self, surface: Surface) {
        if let (Some(kept), Some(chat)) = (surface.put_away(), self.chat_mut()) {
            chat.tree = Some(kept);
        }
    }

    fn close_picker(&mut self) {
        self.boxes.retain(|surface| !matches!(surface, Surface::Picker(_)));
    }

    fn chat_id(&self) -> Result<String, Failure> {
        self.chat().map(|chat| chat.id.clone()).ok_or_else(|| Failure::refusal(self.no_chat()))
    }

    pub fn no_chat(&self) -> &'static str {
        if self.opening.is_empty() { super::input::NO_CHAT } else { super::input::OPENING }
    }

    pub fn refresh(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        let mut failure = self.chat_mut().and_then(|chat| chat.refresh(&runtime).err());
        let entries =
            self.boxes.iter().any(|surface| matches!(surface, Surface::Picker(_))).then(|| self.picker_entries());
        let chat = self.shown.as_ref().map(|session| &session.chat);
        for surface in &mut self.boxes {
            if let Err(e) = surface.refresh(&runtime, chat, entries.as_ref(), &self.ui) {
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
        match &mut self.shown {
            Some(session) => &mut session.chat.refresh_failed,
            None => &mut self.refresh_failed,
        }
    }

    pub fn fail(&mut self, failure: Failure) {
        self.report(failure.shown());
    }

    pub fn report(&mut self, report: Report) {
        match &mut self.shown {
            Some(session) if self.boxes.is_empty() => session.chat.note(report),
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
        tui_logger::move_events();
        if let Some(surface) = self.boxes.last_mut() {
            surface.tick(&self.runtime);
        }
        let (changed, now) = (self.composer.editor.changed(), self.now());
        match self.typing {
            (seen, _) if seen != changed => self.typing = (changed, Some(now)),
            (_, Some(at)) if now.saturating_duration_since(at) >= DRAFT_PAUSE => {
                self.keep_draft();
            }
            _ => {}
        }
    }

    fn keep_draft(&mut self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let draft = self.composer.text();
        let _ = self.runtime.with_chat(&chat.id, |chat| chat.set_draft(draft));
        self.typing = (self.composer.editor.changed(), None);
    }

    fn leave_draft(&mut self) {
        if self.shown.is_some() {
            self.keep_draft();
            self.composer.take();
            self.dock = None;
            self.typing.0 = self.composer.editor.changed();
        }
    }

    pub fn now(&self) -> Instant {
        (self.clock)()
    }

    pub fn login(&self) -> Option<&Login> {
        login_in(&self.pending)
    }

    fn show_login(&mut self) {
        let login = login_in(&self.pending);
        for surface in &mut self.boxes {
            surface.show_login(login);
        }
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
        let input = self.boxes.last().is_some_and(Surface::takes_input).then_some(Input::Box);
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

    pub fn refuse(&mut self, failure: Failure, input: Option<Input>) {
        let shown = failure.refusal
            && match input {
                Some(Input::Command) => {
                    self.refusal = Some(failure.text.clone());
                    true
                }
                Some(Input::Box) => self.boxes.last_mut().is_some_and(|surface| surface.refuse(&failure.text)),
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
                if self.chat().is_some_and(|chat| chat.busy() || chat.loading()) => {}
            Action::DeleteMessage(..) | Action::DeleteTurns(_) | Action::MoveTurns(..)
                if self.chat().is_some_and(Chat::busy) => {}
            Action::OpenChat(id) => {
                if self.chat().is_some_and(|chat| chat.id == id) {
                    self.close_picker();
                } else if let Some(session) = self.take(&id) {
                    self.show(session);
                } else {
                    self.start_opening(id);
                }
            }
            Action::CreateChat(name) => {
                if self.creatable() {
                    if self.shown.is_some() {
                        self.park();
                    }
                    let chat = Chat::open(&runtime, runtime.create_chat(name))?;
                    self.show(Session::new(chat, Blocks::default()));
                }
            }
            Action::CreateTemporaryChat => {
                if self.creatable() {
                    self.park();
                    let chat = Chat::open(&runtime, runtime.create_temporary_chat(None))?;
                    self.show(Session::new(chat, Blocks::default()));
                }
            }
            Action::RenameChat(name) => {
                let id = self.chat_id()?;
                let renamed = runtime.rename_chat(&id, &name)?;
                if let Some(chat) = self.chat_mut() {
                    chat.name = Some(renamed);
                }
            }
            Action::RenameListedChat(id, name) => {
                if self.opening.iter().any(|(opening, _)| *opening == id) {
                    return Err(Failure::refusal(super::input::OPENING));
                }
                let renamed = runtime.rename_chat(&id, &name).map_err(listed_refusal)?;
                if let Some(chat) = self.open_chat_mut(&id) {
                    chat.name = Some(renamed.clone());
                }
                if let Some(Surface::Picker(picker)) = self.boxes.last_mut() {
                    picker.renamed(&renamed);
                }
            }
            Action::DeleteChat(id) => {
                runtime.delete_chat(&id).map_err(listed_refusal)?;
                let opening = self.opening.iter().any(|(opening, _)| *opening == id);
                if opening || self.open_chats().any(|chat| chat.id == id) {
                    self.close(&id);
                }
            }
            Action::CloseChat => {
                let id = self.chat_id()?;
                self.keep_draft();
                if self.chat().is_some_and(|chat| chat.temporary) {
                    runtime.discard_temporary_chat(&id)?;
                } else {
                    runtime.close_chat(&id)?;
                }
                self.close(&id);
            }
            Action::AddMessage(role, content) => {
                let turn = runtime.add_message(&self.chat_id()?, role, &content)?;
                self.put(turn);
            }
            Action::Generate(generate) => self.generate(generate, None)?,
            Action::Previewed(generate, preview) => {
                self.generate(generate, Some(preview))?;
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
                        Generate::Swipe(turn) => runtime.inspect_chat_swipe(&id, *turn),
                        Generate::Continue(turn) => runtime.inspect_chat_continue(&id, *turn),
                    }
                    .map(|inspection| Answer::Inspection(Box::new(inspection)))
                });
                self.pending.insert(request, Awaiting::Box);
                let inspector = Inspector::loading(generate, request);
                self.open_box(Surface::Inspector(inspector));
            }
            Action::Stop => runtime.stop_streaming(&self.chat_id()?)?,
            Action::EditMessage(turn, message, content) => {
                let turn = runtime.edit_message(&self.chat_id()?, turn, message, &content)?;
                self.put_edited(turn);
            }
            Action::EditReasoning(turn, message, reasoning) => {
                let turn = runtime.edit_reasoning(&self.chat_id()?, turn, message, &reasoning)?;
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
                let turn = runtime.swipe_turn(&self.chat_id()?, turn, direction)?;
                self.put(turn);
            }
            Action::Itemization(message) => {
                let itemization = runtime.read_message_itemization(&self.chat_id()?, message)?;
                self.open_box(Surface::Itemization(Box::new(Itemization::new(itemization))));
            }
            Action::Copy(text) => {
                self.output.push(super::clipboard::copy(&text));
                self.set_notice(Some(Report::Notice("Copied.".to_owned())));
            }
            Action::SwitchLeaf(spot) => {
                self.close_tree();
                let id = self.chat_id()?;
                runtime.switch_leaf(&id, spot.as_ref())?;
                let focused = self.focus == Focus::Transcript;
                if let Some(session) = &mut self.shown {
                    session.reproject(&runtime, focused)?;
                }
            }
            Action::RestartChat => {
                self.close_tree();
                runtime.restart_chat(&self.chat_id()?)?;
                let focused = self.focus == Focus::Transcript;
                if let Some(session) = &mut self.shown {
                    session.reproject(&runtime, focused)?;
                }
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
                let chat = self.chat().map(|chat| chat.id.clone());
                let mut settings = Surface::Board(Box::new(Board::settings(&runtime, chat)?));
                settings.show_login(self.login());
                self.open_box(settings);
            }
            Action::Set(target, value) => {
                self.set(target, value)?;
                self.answered(|mode| matches!(mode, Mode::Edit(_) | Mode::Text(_)));
            }
            Action::AddEntry(target, value) => {
                let lore = matches!(target, Target::Item(Kind::LoreBook, ..));
                let added = value.as_array().map_or(0, Vec::len).saturating_sub(1);
                self.set(target, value)?;
                if let Some(surface) = self.boxes.last_mut() {
                    surface.open_entry(added, lore);
                }
            }
            Action::SendLoreEntry { book, index, to, moving } => {
                let label = runtime.send_lore_entry(&book, index, &to, moving)?;
                self.answered(|mode| matches!(mode, Mode::List(_)));
                let sent = if moving { "Moved" } else { "Copied" };
                self.report(Report::Notice(format!("{sent} “{label}” to {to}.")));
            }
            Action::Reset(target) => self.reset(target)?,
            Action::Select(kind, name, discard) => {
                let dirty = !discard && self.boxes.last().is_some_and(|surface| surface.dirty(kind));
                match self.boxes.last_mut() {
                    Some(surface) if dirty => surface.ask_switch(kind, name),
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
                self.report(Report::Notice("Saved.".to_owned()));
            }
            Action::SavePresetAs(kind, name) => {
                let name = match self.subject()? {
                    Some(id) => runtime.save_preset_as(&id, kind, &name),
                    None => runtime.save_default_preset_as(kind, &name),
                }?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                self.report(Report::Notice(format!("Saved as {name}.")));
            }
            Action::RenamePreset(kind, name, new_name) => {
                runtime.rename_preset(kind, &name, &new_name)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(surface) = self.boxes.last_mut() {
                    surface.renamed(kind, new_name);
                }
            }
            Action::DeletePreset(kind, name) => {
                runtime.delete_preset(kind, &name)?;
            }
            Action::PickModel(target) => {
                let listing = match (target, self.subject()?) {
                    (Target::Item(_, name, _), _) => Listing::Preset(name),
                    (_, Some(id)) => Listing::Chat(id),
                    _ => Listing::Defaults,
                };
                let request = self.start_listing(listing);
                self.pending.insert(request, Awaiting::Box);
                if let Some(surface) = self.boxes.last_mut() {
                    surface.list_loading(Choosing::Models, request);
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
                self.pending.insert(request, Awaiting::Box);
                if let Some(surface) = self.boxes.last_mut() {
                    surface.list_loading(Choosing::Additions, request);
                }
            }
            Action::PickAccount(provider, field) => {
                let accounts = runtime.accounts(provider)?;
                if let Some(surface) = self.boxes.last_mut() {
                    surface.list_accounts(*field, accounts);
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
                if !matches!(self.boxes.last(), Some(Surface::Board(_))) {
                    return Ok(());
                }
                if let Some(login) = self.login() {
                    return Err(Failure::refusal(login_under_way(&login.account)));
                }
                let request = runtime.start_login(provider, &account, method);
                self.pending.insert(request, Awaiting::Login(Login { request, provider, account, note: None }));
                self.show_login();
            }
            Action::Logout { provider, account } => {
                let Some(logging_out) = self.boxes.last_mut().and_then(Surface::logging_out) else {
                    return Ok(());
                };
                let request = runtime.start_logout(provider, &account);
                self.pending.insert(request, Awaiting::Logout);
                *logging_out = Some(request);
            }
            Action::CancelLogin => {
                if let Some(login) = self.login() {
                    runtime.cancel_request(login.request);
                }
            }
            Action::TestConnection => {
                let subject = self.subject()?;
                let Some(testing) = self.boxes.last_mut().and_then(Surface::testing) else {
                    return Ok(());
                };
                let request = runtime.start_request("connection test", move |runtime| {
                    match subject {
                        Some(id) => runtime.test_chat_connection(&id),
                        None => (runtime.default_connection()).and_then(|connection| connection.test_connection()),
                    }
                    .map(|()| Answer::ConnectionTested)
                });
                self.pending.insert(request, Awaiting::Test);
                *testing = Some(request);
            }
            Action::ResetSamplers => self.patch(settings_patch!(discard_sampler_overrides: true))?,
            Action::Neutralize => self.patch(settings_patch!(use_sampler_defaults: true))?,
            Action::OpenLibrary => {
                self.open_box(Surface::Board(Box::new(Board::library(&runtime))));
            }
            Action::OpenLogs => {
                self.open_box(Surface::Logs(Box::new(Logs::new(Arc::clone(&self.log_view), self.logging))));
            }
            Action::ReadLogFile => {
                if let Some(Surface::Logs(logs)) = self.boxes.last_mut() {
                    self.pending.insert(logs.read(&runtime), Awaiting::Box);
                }
            }
            Action::Find => self.search = Some(Editor::default()),
            Action::NewItem(kind, name) => {
                let name = runtime.save_library_object(kind, None, &name, &Map::new())?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(surface) = self.boxes.last_mut() {
                    surface.show(kind, name);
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
                self.pending.insert(request, Awaiting::Box);
                self.open_box(Surface::Files(Box::new(Files::new(pick, state, request))));
            }
            Action::Browse(dir, hidden) => {
                if let Some(request) = self.boxes.last_mut().and_then(|surface| surface.browse(&runtime, dir, hidden)) {
                    self.pending.insert(request, Awaiting::Box);
                }
            }
            Action::Pick(path) => {
                let picking = self.boxes.last_mut().and_then(|surface| surface.pick(&runtime, path));
                if let Some((request, remembered)) = picking {
                    self.pending.insert(request, Awaiting::Box);
                    remembered?;
                }
            }
            Action::Save(path, replace) => {
                let saving = self.boxes.last_mut().and_then(|surface| surface.save(&runtime, path, replace));
                if let Some((request, remembered)) = saving {
                    self.pending.insert(request, Awaiting::Box);
                    remembered?;
                }
            }
            Action::ImportCard(stem, body, keep_scripts) => {
                let at = self.boxes.len().saturating_sub(1);
                let surface = self.boxes.last_mut();
                if let Some(answered) = surface.and_then(|surface| surface.import(&runtime, &stem, &body, keep_scripts))
                {
                    self.box_answered(at, answered);
                }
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
                if let Some(surface) = self.boxes.last_mut() {
                    surface.ask_format(include, &loading);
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
        if let Some(chat) = self.chat_mut() {
            chat.pending = Some((request, branching));
        }
        self.pending.insert(request, Awaiting::Branch(id));
        Ok(())
    }

    fn branched(&mut self, chat_id: &str, request: u64, answer: runtime::Result<Answer>) {
        let Some(session) = self.open_session_mut(chat_id) else {
            return;
        };
        let Some((_, branching)) = session.chat.pending.take_if(|(awaited, _)| *awaited == request) else {
            return;
        };
        let branch = match answer {
            Ok(Answer::Branched(branch)) => *branch,
            Ok(_) => return,
            Err(error) => {
                let id = session.chat.id.clone();
                return self.report_on(&id, Failure::from(error).shown());
            }
        };
        let renamed = session.chat.branched(branch);
        session.rename(&renamed);
        if matches!(branching, Branching::Move(..)) {
            session.transcript.follow = true;
        }
        self.refresh();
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
        if self.chat().is_some_and(|chat| chat.temporary) {
            self.leave_draft();
        }
        if let Some(mut session) = self.shown.take_if(|session| session.chat.temporary) {
            session.park();
            self.temporary = Some(session);
        } else if self.shown.is_some() {
            self.park();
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
                Ok(Session::new(chat, blocks))
            })
            .expect("the OS starts a thread");
        self.laying.push((chat_id.to_owned(), laying));
    }

    fn lay_down(&mut self) {
        while let Some(at) = self.laying.iter().position(|(_, laying)| laying.is_finished()) {
            let (id, laying) = self.laying.remove(at);
            self.shown.iter_mut().for_each(Session::unkeep);
            let laid = laying.join().unwrap_or(Err(runtime::Error::Panicked("layout")));
            self.laid(&id, laid.map_err(Failure::from));
        }
    }

    fn laid(&mut self, chat_id: &str, laid: Result<Session, Failure>) {
        if !self.awaited(chat_id) {
            return;
        }
        let newest = self.opening.last().is_some_and(|(id, _)| id == chat_id);
        self.opening.retain(|(id, _)| id != chat_id);
        let mut session = match laid {
            Ok(laid) => laid,
            Err(failure) => {
                self.fail(failure);
                self.close(chat_id);
                self.refresh();
                return;
            }
        };
        let batch = session.chat.sync(&self.runtime, &look_at(&session.chat, self.size.0, self.now(), &self.ui));
        if newest && self.chat().is_none() {
            self.show(session);
        } else {
            self.parked.insert(0, session);
        }
        self.estimate(batch);
        self.refresh();
    }

    fn lay_parked(&mut self, chat_id: &str) {
        let (screen, now, ui) = (self.size.0, self.now(), &self.ui);
        let Some(Session { chat, transcript, .. }) = self.parked.iter_mut().find(|parked| parked.chat.id == chat_id)
        else {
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
        chat.refresh_marker(&runtime);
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
        self.close(chat_id);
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
        self.keep_draft();
        if let Err(e) = self.runtime.close_chat(chat_id) {
            return self.fail(e.into());
        }
        self.load_failed(chat_id, failure);
    }

    fn show(&mut self, session: Session) {
        self.park();
        self.present(session);
        self.close_picker();
        self.set_focus(Focus::Composer);
    }

    fn present(&mut self, mut session: Session) {
        session.chat.reset_mark(self.focus == Focus::Transcript);
        let draft = self.runtime.with_chat(&session.chat.id, |chat| chat.draft.clone()).unwrap_or_default();
        self.shown = Some(session);
        self.refusal = None;
        if !draft.is_empty() {
            self.composer.replace(draft);
            self.dock = None;
            self.typing = (self.composer.editor.changed(), None);
        }
    }

    fn park(&mut self) {
        self.leave_draft();
        for mut session in self.shown.take().into_iter().chain(self.temporary.take()) {
            if session.chat.temporary {
                if let Err(e) = self.runtime.discard_temporary_chat(&session.chat.id) {
                    self.fail(e.into());
                }
            } else {
                session.park();
                self.parked.insert(0, session);
            }
        }
    }

    fn take(&mut self, id: &str) -> Option<Session> {
        match self.parked.iter().position(|parked| parked.chat.id == id) {
            Some(at) => Some(self.parked.remove(at)),
            None => self.temporary.take_if(|temporary| temporary.chat.id == id),
        }
    }

    fn close(&mut self, id: &str) {
        self.opening.retain(|(opening, _)| opening != id);
        self.take(id);
        if self.chat().is_some_and(|chat| chat.id == id) {
            self.leave_draft();
            self.shown = None;
            return self.show_next();
        }
        if self.chat().is_some() || !self.opening.is_empty() {
            return;
        }
        match self.temporary.take() {
            Some(session) => self.present(session),
            None => self.show_next(),
        }
    }

    fn show_next(&mut self) {
        self.set_focus(Focus::Composer);
        if !self.parked.is_empty() {
            let session = self.parked.remove(0);
            self.present(session);
        } else if !(self.boxes.iter()).any(|surface| matches!(surface, Surface::Picker(_))) {
            self.open_picker();
        }
    }

    fn put(&mut self, turn: TurnView) {
        let Some(session) = &mut self.shown else {
            return;
        };
        let renamed = session.chat.put(turn);
        if !renamed.is_empty() {
            session.rename(&renamed);
        }
    }

    fn put_edited(&mut self, turn: TurnView) {
        if let Some(chat) = self.chat_mut() {
            chat.edit = None;
        }
        self.put(turn);
    }

    fn subject(&self) -> Result<Option<String>, Failure> {
        match self.boxes.last() {
            Some(Surface::Board(board)) => Ok(board.content.chat_id().map(str::to_owned)),
            _ => self.chat_id().map(Some),
        }
    }

    fn answered(&mut self, asking: impl Fn(&Mode) -> bool) {
        if let Some(surface) = self.boxes.last_mut() {
            surface.settle(asking);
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
        let Some(chat) = self.chat_mut().filter(|chat| chat.id == id) else {
            return Ok(());
        };
        if let Some(removed) = change.removed {
            chat.remove(removed);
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
            Target::LoreBooks => settings_patch!(lore_books: Some(decode(value)?)),
            Target::LoreSetting(key) => settings_patch!(lore_settings: one(key, value)),
            Target::Shown(kind) => {
                if let Some(surface) = self.boxes.last_mut() {
                    surface.show(kind, decode(value)?);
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
                    for session in self.shown.iter_mut().chain(&mut self.parked) {
                        session.chat.reset_reasoning();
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

    fn generate(&mut self, generate: Generate, preview: Option<Box<Preview>>) -> Outcome {
        let id = self.chat_id()?;
        let runtime = &self.runtime;
        let generation = match (&generate, preview) {
            (_, Some(preview)) => runtime.prepare_preview(&id, *preview),
            (Generate::Send(content), None) => runtime.prepare_chat_send(&id, content),
            (Generate::Sysgen(prompt), None) => runtime.prepare_chat_sysgen(&id, prompt),
            (Generate::Swipe(turn), None) => runtime.prepare_chat_swipe(&id, *turn),
            (Generate::Continue(turn), None) => runtime.prepare_chat_continue(&id, *turn),
        }?;
        if let Generate::Send(_) = &generate {
            self.composer.take();
            self.dock = None;
            self.keep_draft();
        }
        let started = self.now();
        if let Some(chat) = self.chat_mut() {
            chat.edit = None;
            chat.live = Some(Live::new(generate, started));
        }
        self.runtime.start_stream(generation);
        Ok(())
    }

    pub fn drain_events(&mut self) {
        let mut handled = false;
        while let Some(event) = self.deferred.pop_front().or_else(|| self.events.try_recv().ok()) {
            self.handle_event(event);
            handled = true;
        }
        if handled {
            self.relist_menu();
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
                let request = self.runtime.start_request("tree search", move |_| Ok(job()));
                self.pending.insert(request, Awaiting::Box);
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
        while self.pending.contains_key(&request) {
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

    pub fn handle_event(&mut self, event: StreamEvent) {
        self.shown.iter_mut().for_each(Session::unkeep);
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
            StreamEvent::Delta { chat_id, turn_id, content, reasoning, timing } => {
                let Some(chat) = self.open_chat_mut(&chat_id) else {
                    return;
                };
                let Some(live) = &mut chat.live else {
                    return;
                };
                live.content.push_str(&content);
                live.reasoning.push_str(&reasoning);
                live.timing = timing;
                live.received = true;
                if matches!(live.generate, Generate::Continue(_)) {
                    chat.append_delta(turn_id, (content.as_str(), reasoning.as_str()), timing);
                }
            }
            StreamEvent::Finished { chat_id, turn } => {
                self.alert(&chat_id, Ending::Replied(&turn));
                self.outcome(&chat_id, Some(turn));
                self.finish(&chat_id);
            }
            StreamEvent::Stopped { chat_id, turn } => {
                self.outcome(&chat_id, Some(turn));
                self.finish(&chat_id);
            }
            StreamEvent::Discarded { chat_id, turn, stopped } => {
                if !stopped {
                    self.alert(&chat_id, Ending::Empty);
                }
                self.outcome(&chat_id, turn);
                self.finish(&chat_id);
            }
            StreamEvent::Failed { chat_id, error } => {
                let reason = error.to_string();
                self.alert(&chat_id, Ending::Failed(&reason));
                let turn = self.continued(&chat_id);
                self.outcome(&chat_id, turn);
                self.finish(&chat_id);
                self.report_on(&chat_id, Report::Failure(reason));
            }
            StreamEvent::Answered { request, answer } => self.answer(request, Ok(answer)),
            StreamEvent::Notice { request, text } => {
                if let Some(Awaiting::Login(login)) = self.pending.get_mut(&request) {
                    login.note = Some(text);
                    self.show_login();
                }
            }
            StreamEvent::Refused { request, error } => self.answer(request, Err(error)),
            StreamEvent::Refreshed { chat_id } => {
                let runtime = Arc::clone(&self.runtime);
                let shown = self.chat().is_some_and(|chat| chat.id == chat_id);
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
        let shown = self.chat().is_some_and(|chat| chat.id == chat_id);
        match self.open_chat_mut(chat_id) {
            Some(chat) if !shown => chat.note(report),
            _ => self.report(report),
        }
    }

    pub fn answer(&mut self, request: u64, answer: runtime::Result<Answer>) {
        let Some(awaiting) = self.pending.remove(&request) else {
            return;
        };
        match awaiting {
            Awaiting::Box => {
                if let Some(at) = self.boxes.iter().rposition(|surface| surface.awaits(request)) {
                    let answered = self.boxes[at].answer(&self.runtime, answer);
                    self.box_answered(at, answered);
                }
            }
            Awaiting::Branch(chat_id) => self.branched(&chat_id, request, answer),
            Awaiting::Dock(current) => {
                if !self.dock.as_ref().is_some_and(|dock| dock.awaits(request)) {
                    return;
                }
                self.dock = None;
                match answer {
                    Ok(Answer::Models(models)) => {
                        self.dock = Some(Dock::models(models, current, self.composer.text()));
                    }
                    Ok(_) => {}
                    Err(e) => self.fail(e.into()),
                }
            }
            Awaiting::Login(_) => {
                self.show_login();
                self.logged(answer);
            }
            Awaiting::Logout => {
                let mut awaited = false;
                for surface in &mut self.boxes {
                    awaited |= surface.logging_out().is_some_and(|out| out.take_if(|out| *out == request).is_some());
                }
                if awaited {
                    self.logged(answer);
                }
            }
            Awaiting::Test => self.tested(request, answer),
            Awaiting::Alert => {
                if let Err(error) = answer {
                    self.alert_failed(&error);
                }
            }
        }
    }

    fn box_answered(&mut self, at: usize, answered: Answered) {
        match answered {
            Answered::Kept => {}
            Answered::Failed(e) => self.fail(e.into()),
            Answered::Closed(e) => {
                self.boxes.remove(at);
                self.fail(e.into());
            }
            Answered::Exported(path) => {
                self.boxes.remove(at);
                self.refresh();
                self.report(Report::Notice(format!("Exported to {}.", path.display())));
            }
            Answered::Transcribed(imported) => self.transcribed(at, imported),
            Answered::Imported(ImportedItem { kind, name, notice }) => {
                self.boxes.remove(at);
                if let Some(surface) = self.boxes.last_mut() {
                    surface.reveal(kind, name);
                }
                self.refresh();
                if let Some(notice) = notice {
                    self.report(Report::Notice(notice));
                }
            }
        }
    }

    fn logged(&mut self, answer: runtime::Result<Answer>) {
        self.refresh();
        if let Err(e) = answer {
            self.fail(e.into());
        }
    }

    fn tested(&mut self, request: u64, answer: runtime::Result<Answer>) {
        let testing = |surface: &mut Surface| surface.testing().is_some_and(|testing| *testing == Some(request));
        if !self.boxes.iter_mut().any(testing) {
            return;
        }
        self.refresh();
        let verdict = answer.as_ref().map(|_| ()).map_err(ToString::to_string);
        for surface in &mut self.boxes {
            surface.tested(request, &verdict);
        }
    }

    fn transcribed(&mut self, at: usize, imported: runtime::Imported) {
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
        self.report(Report::Notice(notice));
    }

    fn continued(&self, chat_id: &str) -> Option<TurnView> {
        let live = self.open_chats().find(|chat| chat.id == chat_id)?.live.as_ref()?;
        let Generate::Continue(turn) = &live.generate else {
            return None;
        };
        self.runtime.turn_view(chat_id, *turn).ok()
    }

    fn outcome(&mut self, chat_id: &str, turn: Option<TurnView>) {
        let Some(turn) = turn else {
            return;
        };
        if let Some(session) = self.open_session_mut(chat_id) {
            let renamed = session.chat.put(turn);
            session.rename(&renamed);
        }
    }

    fn finish(&mut self, chat_id: &str) {
        if let Some(chat) = self.open_chat_mut(chat_id) {
            chat.live = None;
            chat.bound_notes();
        }
        self.refresh();
        self.close_failed();
    }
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
        Kind::LoreBook => return Err(Failure::refusal("A chat's lore books are listed in its Lore settings.")),
        Kind::RegexScript => return Err(Failure::refusal("A chat runs the global regex scripts and its character's.")),
    })
}

impl App {
    pub fn leave(&mut self) {
        let closed = self.close_all();
        self.left.extend(closed.err());
        let name = |id: &String| self.runtime.catalog_entry(id).map_or_else(|| id.clone(), |entry| entry.display_name);
        self.saving = self.runtime.unwritten().iter().map(|id| (id.clone(), name(id))).collect();
        self.boxes.clear();
        self.search = None;
        self.quit_prompt = None;
        if self.saving.is_empty() {
            self.quit = true;
        } else {
            self.runtime.start_flush();
        }
    }

    pub fn terminate(&mut self) {
        if !self.quit && self.saving.is_empty() {
            self.leave();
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
        self.keep_draft();
        let held = self.parked.drain(..).chain(self.temporary.take());
        let chats: Vec<Chat> = self.shown.take().into_iter().chain(held).map(|session| session.chat).collect();
        for chat in &chats {
            if chat.live.is_some() {
                let _ = self.runtime.cancel_streaming(&chat.id);
            }
        }
        self.runtime.stop();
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
            let _ = writeln!(io::stderr(), "ashyo: {message}");
            error!("{message}");
        }
    }
}
