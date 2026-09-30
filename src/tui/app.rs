//! Provider requests run on runtime workers; answers arrive as stream events, dropped once stale.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use ashyo::auth::Method;
use ashyo::chat::{SettingsPatch, Timestamp};
use ashyo::config::{Kind, Protocol, ProviderKey, Ui};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{self, Answer, Direction, HistoryEntry, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::view::{ChatQuery, ChatSort, TurnView};
use log::error;
use serde_json::{Map, Value};

use super::board::{Board, Choosing, Mode};
use super::chat::{Chat, Note, Rows};
use super::completion::{Dock, Source};
use super::composer::Composer;
use super::editor::Editor;
use super::field::{Field, Target};
use super::inspector::{Inspector, Itemization};
use super::library::Library;
use super::picker::{Entry, Picker};
use super::settings::{PendingLogin, Settings, login_under_way};
use super::tree::Tree;

/// A box over the frame, taking every key until it closes.
pub enum Surface {
    Keys(usize),
    Settings(Box<Board<Settings>>),
    Library(Box<Board<Library>>),
    Inspector(Inspector),
    Itemization(Box<Itemization>),
    Picker(Picker),
    Tree(Tree),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Failure(String),
    Notice(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Transcript,
    Prompt,
    Composer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generate {
    /// Send the text, or reply to the transcript as it is when it is empty.
    Send(String),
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
    /// As the last delta said.
    pub reply_received_time: Option<Timestamp>,
    pub started: Instant,
    /// A sent reply's new turn, a swipe's preview, or the continued turn; set once it started.
    pub turn: Option<TurnView>,
    pub received: bool,
    /// Set when the leaf switched mid-run, so the outcome re-reads the transcript, not patches it.
    pub switched: bool,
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
            switched: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Report(Report),
    /// Opens the chat first if it is not open.
    OpenChat(String),
    CreateChat(Option<String>),
    CreateTemporaryChat,
    RenameChat(String),
    DeleteChat(String),
    CloseChat,
    Generate(Generate),
    Inspect(Generate),
    Stop,
    EditMessage(String, String),
    EditReasoning(String, String),
    ToggleTurn(String),
    DeleteTurn(String),
    DeleteMessage(String),
    DeleteTurns(Vec<String>),
    MoveTurn(String, usize),
    CycleTurn(String, Direction),
    Itemization(String),
    /// `None` puts it on the chat itself.
    SwitchLeaf(Option<String>),
    LabelTurn(String, String),
    ForkChat(String),
    OpenSettings,
    Set(Target, Value),
    Reset(Target),
    /// The `bool` discards the kind's unsaved changes.
    Select(Kind, Option<String>, bool),
    SaveThenSelect(Kind, Option<String>),
    SavePreset(Kind),
    SavePresetAs(Kind, String),
    RenamePreset(Kind, String, String),
    DeletePreset(Kind, String),
    PickModel(Target),
    /// Add a provider its connection's provider routes to to the end of the field's list.
    PickModelProvider(Field),
    /// List the provider's accounts in place for the Account field.
    PickAccount(ProviderKey, Field),
    /// Add the provider's account with the name, then name it in the field of the target.
    AddAccount(ProviderKey, String, Target),
    /// The provider's account with the first name, to the second.
    RenameAccount(ProviderKey, String, String),
    DeleteAccount(ProviderKey, String),
    /// Save the key to the provider's account, a blank one leaving it holding none.
    SetCredential(ProviderKey, String, String),
    /// Log the provider's account in by the method, on a worker.
    Login {
        provider: ProviderKey,
        account: String,
        method: Method,
    },
    /// Log the provider's account out, on a worker.
    Logout {
        provider: ProviderKey,
        account: String,
    },
    /// Cancel the login pending in the settings.
    CancelLogin,
    TestConnection,
    ResetSamplers,
    Neutralize,
    OpenLibrary,
    NewItem(Kind, String),
    ImportCard(String),
}

pub enum Command {
    None,
    Do(Action),
    Back,
}

#[derive(Debug, Clone, Default)]
pub struct Transcript {
    pub offset: usize,
    /// Whether the window stays on the last row as rows come.
    pub pinned: bool,
    /// Bring the marked message, or an in-place edit's cursor, into view on the next draw.
    pub follow: bool,
    pub rows: Rows,
    /// Empty for none.
    pub query: String,
    /// The rows saying it, as last drawn, and which of them the search is on.
    pub matches: Vec<usize>,
    pub current: usize,
}

impl Transcript {
    fn bottom() -> Transcript {
        Transcript { pinned: true, ..Transcript::default() }
    }
}

/// Where an interaction docks, between the transcript and the composer.
#[derive(Debug, Clone, PartialEq)]
pub enum Docked {
    Actions {
        turn: String,
        cursor: usize,
    },
    /// "Delete?" before this deletion.
    Delete(Action),
}

/// Anchor and head are each a whole-transcript row and a column past its gutter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (usize, usize),
    pub head: (usize, usize),
    /// A release that moved nothing takes it back.
    pub on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    Transcript,
    Composer,
}

/// For a Ctrl-V the clipboard tool could not serve: asked of the terminal, or text arriving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    Asked,
    Arriving(String),
}

pub struct App {
    pub runtime: Arc<Runtime>,
    events: Receiver<StreamEvent>,
    /// The appearance preferences as last read, which the transcript renders by.
    pub ui: Ui,
    pub chat: Option<Chat>,
    /// The one shown last first.
    pub parked: Vec<(Chat, Transcript)>,
    streams: HashMap<String, JoinHandle<()>>,
    pub boxes: Vec<Surface>,
    pub composer: Composer,
    pub composer_offset: usize,
    pub focus: Focus,
    pub dock: Option<Dock>,
    /// Newest first.
    pub history: Vec<HistoryEntry>,
    pub recall: Option<(usize, String)>,
    /// Reported once.
    pub history_failed: bool,
    pub transcript: Transcript,
    pub selection: Selection,
    pub drag: Option<Drag>,
    /// The focus the quit prompt returns to, while it is docked.
    pub quit_prompt: Option<Focus>,
    pub docked: Option<Docked>,
    pub docked_return: Focus,
    /// On the status row while it is open.
    pub search: Option<Editor>,
    pub prompt_offset: usize,
    /// When the unpartnered Ctrl-C, and the unpartnered Esc, arrived.
    pub quit_armed: Option<Instant>,
    pub esc_armed: Option<Instant>,
    pub notice: Option<Report>,
    /// The running login, which a settings box opened while it runs shows, and whose answer is
    /// reported though its box has closed.
    pub login: Option<PendingLogin>,
    /// The running login's last notice.
    pub login_note: Option<String>,
    pub quit: bool,
    /// The tests move it.
    pub clock: Box<dyn Fn() -> Instant>,
    /// The wall-clock time at the clock's start, which the history's times are read from.
    started: (jiff::Timestamp, Instant),
    /// The tests stand in for it.
    pub list_models: ListModels,
    /// The tests stand in for it.
    pub list_model_providers: ListModelProviders,
    /// The tests stand in for it.
    pub read_clipboard: Box<dyn Fn() -> Result<String, String>>,
    pub capture: Option<Capture>,
    /// The clipboard's escapes.
    pub output: Vec<String>,
    /// Whether the terminal tells Shift-Enter from Enter, which the key help words.
    pub keyboard_enhanced: bool,
    /// The rows as last laid out, which the mouse reads.
    pub size: (u16, u16),
    pub layout: super::frame::Layout,
}

type Outcome = Result<(), String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Chat(String),
    Defaults,
    Preset(String),
}

pub type ListModels = Arc<dyn Fn(&Runtime, &Listing) -> ashyo::runtime::Result<Vec<Model>> + Send + Sync>;

pub type ListModelProviders =
    Arc<dyn Fn(&Runtime, ProviderKey) -> ashyo::runtime::Result<Vec<ModelProvider>> + Send + Sync>;

fn error(error: impl ToString) -> String {
    error.to_string()
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(error)
}

impl App {
    /// Opens on the chat picker.
    pub fn new(runtime: Arc<Runtime>, events: Receiver<StreamEvent>) -> App {
        let ui = runtime.config().ui;
        let mut app = App {
            runtime,
            events,
            ui,
            chat: None,
            parked: Vec::new(),
            streams: HashMap::new(),
            boxes: Vec::new(),
            composer: Composer::default(),
            composer_offset: 0,
            focus: Focus::Composer,
            dock: None,
            history: Vec::new(),
            recall: None,
            history_failed: false,
            transcript: Transcript::default(),
            selection: Selection::default(),
            drag: None,
            quit_prompt: None,
            docked: None,
            docked_return: Focus::Composer,
            search: None,
            prompt_offset: 0,
            quit_armed: None,
            esc_armed: None,
            notice: None,
            login: None,
            login_note: None,
            quit: false,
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
            keyboard_enhanced: false,
            size: (80, 24),
            layout: super::frame::Layout::default(),
        };
        match app.runtime.history().read() {
            Ok(history) => app.history = history,
            Err(e) => app.history_failure(e.to_string()),
        }
        app.open_picker();
        app
    }

    pub fn wall_now(&self) -> jiff::Timestamp {
        let (wall, instant) = self.started;
        let elapsed = self.now().saturating_duration_since(instant);
        wall.checked_add(elapsed).unwrap_or(wall)
    }

    /// A history that cannot be read or written costs only the recall, so it is reported once.
    pub fn history_failure(&mut self, message: String) {
        error!("input history: {message}");
        if !self.history_failed {
            self.history_failed = true;
            self.show(Report::Notice(format!(
                "input history: {message}; messages are sent as usual and nothing is recalled"
            )));
        }
    }

    pub fn live(&self) -> Option<&Live> {
        self.chat.as_ref()?.live.as_ref()
    }

    pub fn streaming(&self) -> bool {
        self.open_chats().any(|chat| chat.live.is_some())
    }

    fn open_chats(&self) -> impl Iterator<Item = &Chat> {
        self.chat.iter().chain(self.parked.iter().map(|(chat, _)| chat))
    }

    fn open_chat_mut(&mut self, id: &str) -> Option<&mut Chat> {
        match &mut self.chat {
            Some(chat) if chat.id == id => Some(chat),
            _ => (self.parked.iter_mut()).map(|(chat, _)| chat).find(|chat| chat.id == id),
        }
    }

    /// The open chats but a temporary one, and the unopened chats on disk, newest modified first.
    fn picker_entries(&self) -> (Vec<Entry>, Vec<Entry>) {
        let catalog = self.runtime.catalog();
        let open: Vec<Entry> = (self.open_chats())
            .filter(|chat| !chat.view.temporary)
            .map(|chat| Entry {
                id: chat.id.clone(),
                label: chat.name().to_owned(),
                entry: catalog.get(&chat.id).cloned(),
            })
            .collect();
        let listed = self.runtime.list_chats(&ChatQuery {
            page: 1,
            page_size: catalog.len(),
            sort_by: ChatSort::TimeModified,
            ascending: false,
            query: String::new(),
        });
        let disk = (listed.items.unwrap_or_default().into_iter())
            .filter(|entry| !open.iter().any(|open| open.id == entry.meta.id))
            .map(|entry| Entry { id: entry.meta.id.clone(), label: entry.display_name.clone(), entry: Some(entry) })
            .collect();
        (open, disk)
    }

    pub fn open_picker(&mut self) {
        let (open, disk) = self.picker_entries();
        self.boxes.push(Surface::Picker(Picker::new(open, disk)));
    }

    /// Nothing with no chat shown.
    pub fn open_tree(&mut self) {
        let Some(chat) = &self.chat else {
            return;
        };
        match self.runtime.tree_view(&chat.id) {
            Ok(view) => self.boxes.push(Surface::Tree(Tree::new(view))),
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn close_tree(&mut self) {
        self.boxes.retain(|surface| !matches!(surface, Surface::Tree(_)));
    }

    /// A generation running into it is marked switched, so its outcome shows the path afresh too.
    fn reproject(&mut self) -> Outcome {
        let Some(chat) = &mut self.chat else {
            return Ok(());
        };
        chat.reproject(&self.runtime)?;
        chat.mark = None;
        chat.edit = None;
        chat.selecting = None;
        if let Some(live) = &mut chat.live {
            live.switched = true;
        }
        self.close_docked();
        self.selection = Selection::default();
        self.transcript.offset = 0;
        self.transcript.pinned = true;
        Ok(())
    }

    fn close_picker(&mut self) {
        self.boxes.retain(|surface| !matches!(surface, Surface::Picker(_)));
    }

    fn chat_id(&self) -> Result<String, String> {
        self.chat.as_ref().map(|chat| chat.id.clone()).ok_or_else(|| super::input::NO_CHAT.to_owned())
    }

    /// The transcript is patched instead; reports the first failure.
    pub fn refresh(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        let entries =
            self.boxes.iter().any(|surface| matches!(surface, Surface::Picker(_))).then(|| self.picker_entries());
        let mut failure = self.chat.as_mut().and_then(|chat| chat.refresh(&runtime).err());
        for surface in &mut self.boxes {
            let result = match surface {
                Surface::Settings(settings) => settings.refresh(&runtime),
                Surface::Library(library) => library.refresh(&runtime),
                Surface::Picker(picker) => {
                    if let Some((open, disk)) = entries.clone() {
                        picker.refresh(open, disk);
                    }
                    Ok(())
                }
                Surface::Tree(tree) => match self.chat.as_ref() {
                    Some(chat) => (runtime.tree_view(&chat.id)).map(|view| tree.refresh(view)).map_err(error),
                    None => Ok(()),
                },
                Surface::Keys(_) | Surface::Inspector(_) | Surface::Itemization(_) => Ok(()),
            };
            if let Err(message) = result {
                failure.get_or_insert(message);
            }
        }
        if let Some(Docked::Actions { turn, .. }) = &self.docked
            && self.docked_actions(turn).is_empty()
        {
            self.close_docked();
        }
        if let Some(message) = failure {
            self.fail(message);
        }
    }

    pub fn fail(&mut self, message: String) {
        error!("{message}");
        self.show(Report::Failure(message));
    }

    /// A transcript row while a chat is open and no box is up, else on the status row.
    pub fn show(&mut self, report: Report) {
        match &mut self.chat {
            Some(chat) if self.boxes.is_empty() => {
                let after = chat.view.turns.len();
                chat.notes.push(Note { after, report });
            }
            _ => self.notice = Some(report),
        }
    }

    pub fn tick(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        if let Some(Surface::Settings(settings)) = self.boxes.last_mut() {
            settings.tick(&runtime);
        }
    }

    /// What changes on screen with no input or event: a reply's spinner, the settings box's transport.
    pub fn animating(&self) -> bool {
        self.live().is_some() || matches!(self.boxes.last(), Some(Surface::Settings(_)))
    }

    pub fn now(&self) -> Instant {
        (self.clock)()
    }

    pub fn run(&mut self, command: Command) {
        match command {
            Command::None => {}
            Command::Do(action) => self.perform(action),
            Command::Back => {
                self.boxes.pop();
                self.refresh();
            }
        }
    }

    /// Patches the transcript with what it returns, then re-reads the other views.
    pub fn perform(&mut self, action: Action) {
        match self.act(action) {
            Ok(()) => self.refresh(),
            Err(message) => {
                self.refresh();
                self.fail(message);
            }
        }
    }

    fn act(&mut self, action: Action) -> Outcome {
        let runtime = Arc::clone(&self.runtime);
        match action {
            Action::Report(report) => self.show(report),
            Action::OpenChat(id) => {
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    self.close_picker();
                } else if let Some(at) = self.parked.iter().position(|(chat, _)| chat.id == id) {
                    let (chat, transcript) = self.parked.remove(at);
                    self.leave_chat();
                    self.show_chat(chat, transcript);
                } else {
                    runtime.open_chat(&id).map_err(error)?;
                    let chat = Chat::open(&runtime, id)?;
                    self.leave_chat();
                    self.show_chat(chat, Transcript::bottom());
                }
            }
            Action::CreateChat(name) => {
                self.leave_chat();
                let chat = Chat::open(&runtime, runtime.create_chat(name))?;
                self.show_chat(chat, Transcript::bottom());
            }
            Action::CreateTemporaryChat => {
                self.leave_chat();
                let chat = Chat::open(&runtime, runtime.create_temporary_chat(None))?;
                self.show_chat(chat, Transcript::bottom());
            }
            Action::RenameChat(name) => {
                let id = self.chat_id()?;
                let renamed = runtime.rename_chat(&id, &name).map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    chat.view.name = Some(renamed);
                }
            }
            Action::DeleteChat(id) => {
                runtime.delete_chat(&id).map_err(error)?;
                self.parked.retain(|(chat, _)| chat.id != id);
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    self.chat = None;
                    self.show_next();
                }
            }
            Action::CloseChat => {
                let id = self.chat_id()?;
                if self.chat.as_ref().is_some_and(|chat| chat.view.temporary) {
                    runtime.discard_temporary_chat(&id).map_err(error)?;
                } else if self.unless_refused(runtime.close_chat(&id))?.is_none() {
                    return Ok(());
                }
                self.chat = None;
                self.show_next();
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
                        Generate::Swipe(turn) => runtime.inspect_chat_swipe(&id, turn),
                        Generate::Continue(turn) => runtime.inspect_chat_continue(&id, turn),
                    }
                    .map(|inspection| Answer::Inspection(Box::new(inspection)))
                });
                let inspector = Inspector::loading(generate, request);
                self.boxes.push(Surface::Inspector(inspector));
            }
            Action::Stop => runtime.stop_streaming(&self.chat_id()?).map_err(error)?,
            Action::EditMessage(message, content) => {
                let turn = runtime.edit_message(&self.chat_id()?, &message, &content).map_err(error)?;
                self.put_edited(turn);
            }
            Action::EditReasoning(message, reasoning) => {
                let turn = runtime.edit_reasoning(&self.chat_id()?, &message, &reasoning).map_err(error)?;
                self.put_edited(turn);
            }
            Action::ToggleTurn(turn) => {
                let turn = runtime.toggle_turn(&self.chat_id()?, &turn).map_err(error)?;
                self.put(turn);
            }
            Action::DeleteTurn(turn) => {
                let turn = runtime.unregister_turn(&self.chat_id()?, &turn).map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    chat.remove(&turn.id);
                }
            }
            Action::DeleteMessage(message) => {
                let deletion = runtime.delete_message(&self.chat_id()?, &message).map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    match deletion.turn {
                        Some(turn) if !deletion.deleted => chat.put(turn),
                        _ => chat.remove(&deletion.id),
                    }
                }
            }
            Action::DeleteTurns(turns) => {
                let turns: Vec<&str> = turns.iter().map(String::as_str).collect();
                let deleted = runtime.unregister_turns(&self.chat_id()?, &turns).map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    for turn in &deleted {
                        chat.remove(turn);
                    }
                    chat.selecting = None;
                }
            }
            Action::MoveTurn(id, index) => {
                let turn = runtime.move_turn(&self.chat_id()?, &id, index).map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    let index = turn.index;
                    if turn.id == id {
                        chat.put(turn);
                    } else {
                        chat.reproject(&runtime)?;
                    }
                    chat.set_mark(index);
                }
                self.transcript.follow = true;
            }
            Action::CycleTurn(turn, direction) => {
                let turn = runtime.swipe_turn(&self.chat_id()?, &turn, direction).map_err(error)?;
                self.put(turn);
            }
            Action::Itemization(message) => {
                let itemization = runtime.read_message_itemization(&self.chat_id()?, &message).map_err(error)?;
                self.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
            }
            Action::SwitchLeaf(turn) => {
                self.close_tree();
                let id = self.chat_id()?;
                runtime.switch_leaf(&id, turn.as_deref()).map_err(error)?;
                self.reproject()?;
            }
            Action::LabelTurn(turn, label) => {
                runtime.label_turn(&self.chat_id()?, &turn, &label).map_err(error)?;
            }
            Action::ForkChat(turn) => {
                self.close_tree();
                let fork = runtime.fork_chat(&self.chat_id()?, &turn).map_err(error)?;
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
                self.answered(|mode| matches!(mode, Mode::Edit(_)));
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
                }
                .map_err(error)?;
                self.patch(select_patch(kind, name, false)?)?;
            }
            Action::SavePreset(kind) => {
                match self.subject()? {
                    Some(id) => runtime.save_preset(&id, kind),
                    None => runtime.save_default_preset(kind),
                }
                .map_err(error)?;
                self.show(Report::Notice("Saved.".to_owned()));
            }
            Action::SavePresetAs(kind, name) => {
                let name = match self.subject()? {
                    Some(id) => runtime.save_preset_as(&id, kind, &name),
                    None => runtime.save_default_preset_as(kind, &name),
                }
                .map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                self.show(Report::Notice(format!("Saved as {name}.")));
            }
            Action::RenamePreset(kind, name, new_name) => {
                if self.unless_refused(runtime.rename_preset(kind, &name, &new_name))?.is_none() {
                    return Ok(());
                }
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, new_name);
                }
            }
            Action::DeletePreset(kind, name) => {
                self.unless_refused(runtime.delete_preset(kind, &name))?;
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
                        Some(id) => runtime.with_chat(&id, |chat| chat.provider(&config)).map_err(error)?,
                        None => config.defaults.provider(&config),
                    },
                }
                .ok_or_else(|| error(ashyo::chat::Error::NoProvider))?;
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
                let accounts = runtime.accounts(provider).map_err(error)?;
                match self.boxes.last_mut() {
                    Some(Surface::Settings(settings)) => settings.list_accounts(field, accounts),
                    Some(Surface::Library(library)) => library.list_accounts(field, accounts),
                    _ => {}
                }
            }
            Action::AddAccount(provider, name, target) => {
                let name = runtime.add_account(provider, &name).map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                self.set(target, Value::String(name))?;
            }
            Action::RenameAccount(provider, name, new_name) => {
                runtime.rename_account(provider, &name, &new_name).map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
            }
            Action::DeleteAccount(provider, name) => {
                runtime.remove_account(provider, &name).map_err(error)?;
            }
            Action::SetCredential(provider, account, key) => {
                runtime.save_api_key(provider, &account, &key).map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Edit(_)));
            }
            Action::Login { provider, account, method } => {
                let Some(Surface::Settings(settings)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                if let Some(login) = &self.login {
                    return Err(login_under_way(&login.account));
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
                let name = runtime.save_library_object(kind, None, &name, &Map::new()).map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, name);
                }
            }
            Action::ImportCard(path) => {
                let body = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                let Some(name) = self.unless_refused(runtime.import_character_card(&body))? else {
                    return Ok(());
                };
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(Kind::Character, name);
                }
            }
        }
        Ok(())
    }

    /// A refusal is shown, not logged.
    fn fail_unless_refused(&mut self, e: runtime::Error) {
        if e.is_refusal() {
            self.show(Report::Failure(e.to_string()));
        } else {
            self.fail(e.to_string());
        }
    }

    /// None once a refusal is shown, which is not logged; any other failure is the action's.
    fn unless_refused<T>(&mut self, result: runtime::Result<T>) -> Result<Option<T>, String> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(refusal) if refusal.is_refusal() => {
                self.show(Report::Failure(refusal.to_string()));
                Ok(None)
            }
            Err(e) => Err(error(e)),
        }
    }

    fn show_chat(&mut self, chat: Chat, transcript: Transcript) {
        self.chat = Some(chat);
        self.transcript = transcript;
        self.selection = Selection::default();
        self.docked = None;
        self.close_picker();
        self.set_focus(Focus::Composer);
    }

    /// Parks it with its window first, or deletes a temporary one, stopping its generation first.
    fn leave_chat(&mut self) {
        let Some(chat) = self.chat.take() else {
            return;
        };
        if chat.view.temporary {
            if let Err(e) = self.runtime.discard_temporary_chat(&chat.id) {
                self.fail(e.to_string());
            }
        } else {
            let transcript = std::mem::take(&mut self.transcript);
            self.parked.insert(0, (chat, transcript));
        }
    }

    /// Else opens the picker if it is not up.
    fn show_next(&mut self) {
        self.selection = Selection::default();
        self.docked = None;
        self.transcript = Transcript::default();
        self.set_focus(Focus::Composer);
        if !self.parked.is_empty() {
            let (chat, transcript) = self.parked.remove(0);
            self.chat = Some(chat);
            self.transcript = transcript;
        } else if !(self.boxes.iter()).any(|surface| matches!(surface, Surface::Picker(_))) {
            self.open_picker();
        }
    }

    fn put(&mut self, turn: TurnView) {
        if let Some(chat) = &mut self.chat {
            chat.put(turn);
        }
    }

    fn put_edited(&mut self, turn: TurnView) {
        if let Some(chat) = &mut self.chat {
            chat.edit = None;
            chat.put(turn);
        }
    }

    /// The settings box's chat, or none for the chat defaults, while it is up; else the shown chat.
    fn subject(&self) -> Result<Option<String>, String> {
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

    /// Moves a chat's greetings in or out of the transcript; refreshes its connection off-thread.
    fn patch(&mut self, patch: SettingsPatch) -> Outcome {
        let Some(id) = self.subject()? else {
            return self.runtime.update_defaults(&patch).map_err(error);
        };
        let change = self.runtime.update_chat_settings(&id, &patch).map_err(error)?;
        self.runtime.start_connection_metadata_refresh(&id);
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == id) else {
            return Ok(());
        };
        if let Some(removed) = &change.removed {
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
            Target::HiddenGroup(title) => {
                let Some(Surface::Settings(settings)) = self.boxes.last() else {
                    return Ok(());
                };
                let mut hidden = settings.content.settings.sampler_hidden_groups.clone();
                hidden.retain(|group| group != title);
                if value == Value::Bool(true) {
                    hidden.push(title.to_owned());
                }
                settings_patch!(sampler_hidden_groups: Some(hidden))
            }
            Target::Shown(kind) => {
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, decode(value)?);
                }
                return Ok(());
            }
            Target::Item(kind, name, key) => {
                self.runtime.save_library_object(kind, Some(&name), &name, &one(&key, value)).map_err(error)?;
                return Ok(());
            }
            Target::Credential(provider, account) => {
                let key = decode(value)?;
                return self.act(Action::SetCredential(provider, account, key));
            }
            Target::Login(..) => return Ok(()),
            Target::Ui(key) => {
                self.runtime.update_ui(&one(key, value)).map_err(error)?;
                let display = self.ui.reasoning_display;
                self.ui = self.runtime.config().ui;
                if self.ui.reasoning_display != display {
                    // A new display re-syncs every block's open state.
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
            _ => return Err("Nothing to reset.".to_owned()),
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
            Generate::Swipe(turn) => runtime.prepare_chat_swipe(&id, turn),
            Generate::Continue(turn) => runtime.prepare_chat_continue(&id, turn),
        }
        .map_err(error)?;
        if let Generate::Send(_) = &generate {
            self.composer.take();
            self.dock = None;
        }
        self.close_docked();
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

    /// Whether any arrived.
    pub fn drain_events(&mut self) -> bool {
        let mut any = false;
        while let Ok(event) = self.events.try_recv() {
            self.handle_event(event);
            any = true;
        }
        any
    }

    /// Goes to the open chat it is for, shown or parked.
    pub fn handle_event(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Start { chat_id, turn } => {
                let Some(chat) = self.open_chat_mut(&chat_id) else {
                    return;
                };
                let Some(live) = &mut chat.live else {
                    return;
                };
                live.turn = Some(turn.clone());
                if matches!(live.generate, Generate::Continue(_)) {
                    chat.put(turn);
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
                self.finish(&chat_id);
                self.report_on(&chat_id, error.to_string());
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
                } else if let Some(chat) = self.open_chat_mut(&chat_id)
                    && let Err(message) = chat.refresh(&runtime)
                {
                    self.fail(message);
                }
            }
            StreamEvent::RefreshFailed { chat_id, error } => {
                if self.open_chat_mut(&chat_id).is_some() {
                    error!("{error}");
                    self.report_on(&chat_id, error.to_string());
                }
            }
        }
    }

    /// A transcript row when parked, else as [`App::show`] shows it.
    fn report_on(&mut self, chat_id: &str, message: String) {
        let report = Report::Failure(message);
        let shown = self.chat.as_ref().is_some_and(|chat| chat.id == chat_id);
        match self.open_chat_mut(chat_id) {
            Some(chat) if !shown => {
                let after = chat.view.turns.len();
                chat.notes.push(Note { after, report });
            }
            _ => self.show(report),
        }
    }

    /// Tests re-read views first so what they learned stands; refusals report; stale answers drop.
    pub fn answer(&mut self, request: u64, answer: runtime::Result<Answer>) {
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
                Err(e) => self.fail_unless_refused(e),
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
                    self.fail_unless_refused(e);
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
                self.fail_unless_refused(e);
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
                    settings.content.connected = answer.is_ok();
                    settings.rebuild();
                }
            }
            if let Err(e) = answer {
                self.fail_unless_refused(e);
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
            self.fail_unless_refused(e);
        }
    }

    /// Shows its path afresh instead when its leaf was switched while it ran.
    fn outcome(&mut self, chat_id: &str, turn: Option<TurnView>) {
        let runtime = Arc::clone(&self.runtime);
        let Some(chat) = self.open_chat_mut(chat_id) else {
            return;
        };
        if chat.live.as_ref().is_some_and(|live| live.switched) {
            if let Err(message) = chat.reproject(&runtime) {
                self.fail(message);
            }
        } else if let Some(turn) = turn {
            chat.put(turn);
        }
    }

    /// Re-reads the views the generation may have changed, but not the transcript.
    fn finish(&mut self, chat_id: &str) {
        if let Some(chat) = self.open_chat_mut(chat_id) {
            chat.live = None;
        }
        if let Some(stream) = self.streams.remove(chat_id) {
            let _ = stream.join();
        }
        self.refresh();
    }
}

/// Whether `request` is the settings' pending login.
fn pending(settings: &Settings, request: u64) -> bool {
    (settings.logging_in.as_ref()).is_some_and(|login| login.request == request)
}

fn select_patch(kind: Kind, name: Option<String>, discard: bool) -> Result<SettingsPatch, String> {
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
            settings_patch!(persona: Some(name.ok_or("A persona is always selected.")?))
        }
        Kind::Character => {
            settings_patch!(character: Some(name.ok_or("A character is always selected.")?))
        }
    })
}

impl App {
    /// Stops the runtime; the first close failure is returned for `main` to report once the
    /// terminal is restored.
    pub fn shutdown(&mut self) -> Result<(), String> {
        let chats: Vec<Chat> =
            (self.chat.take().into_iter()).chain(self.parked.drain(..).map(|(chat, _)| chat)).collect();
        for chat in &chats {
            if chat.live.is_some() {
                let _ = self.runtime.stop_streaming(&chat.id);
            }
        }
        // A generation still gathering its metadata has no request to stop: its gates wait out
        // their deadlines unless the runtime stops first.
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
    /// The panic hook has restored the terminal by then, so a failure is printed as well as logged.
    fn drop(&mut self) {
        if let Err(message) = self.shutdown() {
            eprintln!("ashyo: {message}");
            error!("{message}");
        }
    }
}
