//! The application: the runtime it drives, the chats it holds open, the frame it lays out (the
//! shown chat's transcript over the composer and the status line), the boxes over it, and the generations streaming, one in each chat at most; every key, mouse event, and
//! stream event goes through it, and every change it asks of the runtime. A request to a provider
//! is never made on its thread: the runtime runs it on a worker and its answer arrives among the
//! stream events, applied where it belongs while that is still up and dropped otherwise. A failure
//! it reports is logged at `error` as well, except a generation's, which the runtime logged.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use ashyo::chat::{SettingsPatch, Timestamp};
use ashyo::config::{Kind, Protocol, ProviderKey, Ui};
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{Answer, Direction, HistoryEntry, Runtime, StreamEvent};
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
use super::settings::Settings;
use super::tree::Tree;

/// A box over the frame, taking every key until it closes.
pub enum Surface {
    /// The key help, scrolled `offset` rows.
    Keys(usize),
    Settings(Box<Board<Settings>>),
    Library(Box<Board<Library>>),
    Inspector(Inspector),
    Itemization(Itemization),
    Picker(Picker),
    Tree(Tree),
}

/// What an action reported: a failure, or a notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Failure(String),
    Notice(String),
}

/// The region of the frame the keys go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The shown chat's transcript.
    Transcript,
    /// The docked prompt.
    Prompt,
    Composer,
}

/// What a generation does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generate {
    /// Send the text, or reply to the transcript as it is when it is empty.
    Send(String),
    /// Generate another alternate of the turn with this id.
    Swipe(String),
    /// Continue the active message of the turn with this id.
    Continue(String),
}

/// A generation streaming into its chat, and what its events brought so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub generate: Generate,
    pub content: String,
    pub reasoning: String,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    /// When its reply was received, as the last delta said.
    pub reply_received_time: Option<Timestamp>,
    pub started: Instant,
    /// The turn the generation began, once it started: a sent reply's new turn, a swipe's
    /// preview, the continued turn.
    pub turn: Option<TurnView>,
    /// Whether a delta arrived.
    pub received: bool,
    /// Whether the chat's leaf was switched while it ran, so its outcome re-reads the transcript
    /// rather than being put in it.
    pub switched: bool,
}

impl Live {
    /// `generate`, begun at `started`.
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

/// What a key asks of the application.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Report a failure or a notice.
    Report(Report),
    /// Show the chat with this id, opening it first if it is not open.
    OpenChat(String),
    /// Create a chat, named so or unnamed, and show it.
    CreateChat(Option<String>),
    CreateTemporaryChat,
    /// Rename the shown chat.
    RenameChat(String),
    DeleteChat(String),
    /// Close the shown chat.
    CloseChat,
    Generate(Generate),
    /// Inspect the prompt a generation would send before sending it.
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
    /// Put the shown chat's conversation on the turn with this id, or with none on the chat
    /// itself, and show the path it leaves.
    SwitchLeaf(Option<String>),
    /// Label the turn with this id of the shown chat.
    LabelTurn(String, String),
    /// Fork the shown chat at the turn with this id into a chat of its own and show it.
    ForkChat(String),
    OpenSettings,
    Set(Target, Value),
    Reset(Target),
    /// Select the item of the kind named so, or none, discarding the kind's unsaved changes if
    /// asked.
    Select(Kind, Option<String>, bool),
    SaveThenSelect(Kind, Option<String>),
    SavePreset(Kind),
    SavePresetAs(Kind, String),
    RenamePreset(Kind, String, String),
    DeletePreset(Kind, String),
    PickModel(Target),
    /// Add a provider its connection's provider routes to to the end of the field's list.
    PickModelProvider(Field),
    TestConnection,
    ResetSamplers,
    Neutralize,
    OpenLibrary,
    NewItem(Kind, String),
    ImportCard(String),
}

/// What a surface's key asks for.
pub enum Command {
    None,
    Do(Action),
    /// Close the box.
    Back,
}

/// Where the transcript's window is, what it last drew, and what its search found there.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    /// The first row in the window.
    pub offset: usize,
    /// Whether the window stays on the last row as rows come.
    pub pinned: bool,
    /// Whether the window is to bring the marked message, or an in-place edit's cursor, into
    /// view on the next draw.
    pub follow: bool,
    /// The rows last drawn.
    pub rows: Rows,
    /// The search committed last; empty for none.
    pub query: String,
    /// The rows saying it, as last drawn, and which of them the search is on.
    pub matches: Vec<usize>,
    pub current: usize,
}

impl Transcript {
    /// The window of a chat just opened: on its last row, and staying there as rows come.
    fn bottom() -> Transcript {
        Transcript {
            pinned: true,
            ..Transcript::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Docked {
    /// The actions of the message of the turn with this id, the highlighted one.
    Actions { turn: String, cursor: usize },
    /// "Delete?" before this deletion.
    Delete(Action),
}

/// Text selected with the mouse on the transcript: from the anchor to the head, each a row of
/// the whole transcript and a column past its gutter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (usize, usize),
    pub head: (usize, usize),
    /// Whether it stands: a release that moved nothing takes it back.
    pub on: bool,
}

/// Where a drag with the button down is selecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    Transcript,
    Composer,
}

/// Where the reply to a Ctrl-V the clipboard tool could not serve is in its arrival: asked of
/// the terminal, or its text arriving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    Asked,
    Arriving(String),
}

/// The application.
pub struct App {
    pub runtime: Arc<Runtime>,
    events: Receiver<StreamEvent>,
    /// The appearance preferences as last read, which the transcript renders by.
    pub ui: Ui,
    /// The chat shown.
    pub chat: Option<Chat>,
    /// The other open chats, each with its transcript's window, the one shown last first.
    pub parked: Vec<(Chat, Transcript)>,
    /// The thread each generation streams on, by its chat's id.
    streams: HashMap<String, JoinHandle<()>>,
    pub boxes: Vec<Surface>,
    pub composer: Composer,
    /// The composer's window: its first row.
    pub composer_offset: usize,
    pub focus: Focus,
    pub dock: Option<Dock>,
    /// The input history as last read, newest first.
    pub history: Vec<HistoryEntry>,
    /// Where the composer's text was recalled from in the history, and the text recalled.
    pub recall: Option<(usize, String)>,
    /// Whether the history failed to read or write, which is reported once.
    pub history_failed: bool,
    pub transcript: Transcript,
    pub selection: Selection,
    pub drag: Option<Drag>,
    /// The focus the quit prompt returns to, while it is docked.
    pub quit_prompt: Option<Focus>,
    /// What is docked, and the focus it returns to once it closes.
    pub docked: Option<Docked>,
    pub docked_return: Focus,
    /// The transcript's search prompt, on the status row while it is open.
    pub search: Option<Editor>,
    /// The docked prompt's window: its first row.
    pub prompt_offset: usize,
    /// When the unpartnered Ctrl-C, and the unpartnered Esc, arrived.
    pub quit_armed: Option<Instant>,
    pub esc_armed: Option<Instant>,
    /// What the status row carries until the next action.
    pub notice: Option<Report>,
    pub quit: bool,
    /// The time, which the tests move.
    pub clock: Box<dyn Fn() -> Instant>,
    /// The wall-clock time the clock's start was at, which the history's times are read from.
    started: (jiff::Timestamp, Instant),
    /// The models a connection lists, which the tests stand in for.
    pub list_models: ListModels,
    /// The providers a provider routes to, which the tests stand in for.
    pub list_model_providers: ListModelProviders,
    /// The clipboard as its tool reads it, which the tests stand in for.
    pub read_clipboard: Box<dyn Fn() -> Result<String, String>>,
    pub capture: Option<Capture>,
    /// What is to be written to the terminal: the clipboard's escapes.
    pub output: Vec<String>,
    /// Whether the terminal tells Shift-Enter from Enter, which the key help words.
    pub keyboard_enhanced: bool,
    /// The terminal's size and the rows as last laid out, which the mouse reads.
    pub size: (u16, u16),
    pub layout: super::frame::Layout,
}

type Outcome = Result<(), String>;

/// Whose connection's models are listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    /// The open chat's with this id.
    Chat(String),
    /// The chat defaults'.
    Defaults,
    /// The connection preset's with this name.
    Preset(String),
}

/// How a connection's models are listed, on a worker thread.
pub type ListModels =
    Arc<dyn Fn(&Runtime, &Listing) -> ashyo::runtime::Result<Vec<Model>> + Send + Sync>;

/// How the providers a provider routes to are listed, on a worker thread.
pub type ListModelProviders =
    Arc<dyn Fn(&Runtime, ProviderKey) -> ashyo::runtime::Result<Vec<ModelProvider>> + Send + Sync>;

fn error(error: impl ToString) -> String {
    error.to_string()
}

/// `value` as a `T`, or a message saying it is none.
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(error)
}

impl App {
    /// The application over `runtime`, following its generations by `events`, on the chat
    /// picker.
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
            quit: false,
            clock: Box::new(Instant::now),
            started: (jiff::Timestamp::now(), Instant::now()),
            list_models: Arc::new(|runtime, listing| match listing {
                Listing::Chat(id) => runtime.adapter(id)?.list_models(),
                Listing::Defaults => runtime.default_adapter()?.list_models(),
                Listing::Preset(name) => {
                    runtime.list_library_connection_models(Some(name), &Map::new())
                }
            }),
            list_model_providers: Arc::new(|runtime, key| {
                runtime.list_model_providers(runtime.config().provider(key))
            }),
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

    /// The wall-clock time now, as the clock moves it.
    pub fn wall_now(&self) -> jiff::Timestamp {
        let (wall, instant) = self.started;
        let elapsed = self.now().saturating_duration_since(instant);
        wall.checked_add(elapsed).unwrap_or(wall)
    }

    /// Report the history failing, the first time only: a history that cannot be read or
    /// written costs only the recall.
    pub fn history_failure(&mut self, message: String) {
        error!("input history: {message}");
        if !self.history_failed {
            self.history_failed = true;
            self.show(Report::Notice(format!(
                "input history: {message}; messages are sent as usual and nothing is recalled"
            )));
        }
    }

    /// The generation streaming into the shown chat.
    pub fn live(&self) -> Option<&Live> {
        self.chat.as_ref()?.live.as_ref()
    }

    /// Whether a generation streams into any open chat.
    pub fn streaming(&self) -> bool {
        self.open_chats().any(|chat| chat.live.is_some())
    }

    /// Every open chat, the shown one first.
    fn open_chats(&self) -> impl Iterator<Item = &Chat> {
        self.chat
            .iter()
            .chain(self.parked.iter().map(|(chat, _)| chat))
    }

    /// The open chat with `id`, shown or parked.
    fn open_chat_mut(&mut self, id: &str) -> Option<&mut Chat> {
        match &mut self.chat {
            Some(chat) if chat.id == id => Some(chat),
            _ => (self.parked.iter_mut())
                .map(|(chat, _)| chat)
                .find(|chat| chat.id == id),
        }
    }

    /// What the chat picker lists: the open chats but a temporary one, and the chats on disk
    /// that are not open, newest modified first.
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
            .map(|entry| Entry {
                id: entry.meta.id.clone(),
                label: entry.display_name.clone(),
                entry: Some(entry),
            })
            .collect();
        (open, disk)
    }

    /// Open the chat picker over the frame.
    pub fn open_picker(&mut self) {
        let (open, disk) = self.picker_entries();
        self.boxes.push(Surface::Picker(Picker::new(open, disk)));
    }

    /// Open the turn tree of the shown chat over the frame; nothing with no chat shown.
    pub fn open_tree(&mut self) {
        let Some(chat) = &self.chat else {
            return;
        };
        match self.runtime.tree_view(&chat.id) {
            Ok(view) => self.boxes.push(Surface::Tree(Tree::new(view))),
            Err(e) => self.fail(e.to_string()),
        }
    }

    /// Take the turn tree down.
    fn close_tree(&mut self) {
        self.boxes
            .retain(|surface| !matches!(surface, Surface::Tree(_)));
    }

    /// Show the shown chat's path afresh, as its leaf now makes it, the window at its bottom: the
    /// mark on the newest, an edit put back, the selecting of messages and the dock closed, and
    /// each report kept, at most after the last turn. A generation running into it is marked
    /// switched, so its outcome shows the path afresh too.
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

    /// Take the chat picker down.
    fn close_picker(&mut self) {
        self.boxes
            .retain(|surface| !matches!(surface, Surface::Picker(_)));
    }

    fn chat_id(&self) -> Result<String, String> {
        self.chat
            .as_ref()
            .map(|chat| chat.id.clone())
            .ok_or_else(|| super::input::NO_CHAT.to_owned())
    }

    /// Re-read every view but the transcript, which is patched instead, reporting the first
    /// failure.
    pub fn refresh(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        let entries = self
            .boxes
            .iter()
            .any(|surface| matches!(surface, Surface::Picker(_)))
            .then(|| self.picker_entries());
        let mut failure = self
            .chat
            .as_mut()
            .and_then(|chat| chat.refresh(&runtime).err());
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
                    Some(chat) => (runtime.tree_view(&chat.id))
                        .map(|view| tree.refresh(view))
                        .map_err(error),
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

    /// Report `message` as a failure, and log it.
    pub fn fail(&mut self, message: String) {
        error!("{message}");
        self.show(Report::Failure(message));
    }

    /// Show `report`: as a row of the transcript while a chat is open and no box is up, else on
    /// the status row until the next action.
    pub fn show(&mut self, report: Report) {
        match &mut self.chat {
            Some(chat) if self.boxes.is_empty() => {
                let after = chat.view.turns.len();
                chat.notes.push(Note { after, report });
            }
            _ => self.notice = Some(report),
        }
    }

    /// Keep what changes on its own current: the transport status the settings show.
    pub fn tick(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        if let Some(Surface::Settings(settings)) = self.boxes.last_mut() {
            settings.tick(&runtime);
        }
    }

    /// The time now.
    pub fn now(&self) -> Instant {
        (self.clock)()
    }

    /// Do what `command` asks.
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

    /// Do `action`, patching the transcript with what it returns, then re-read the other views; a
    /// failure is reported.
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
                } else {
                    runtime.close_chat(&id).map_err(error)?;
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
                    .map(Answer::Inspection)
                });
                let inspector = Inspector::loading(generate, request);
                self.boxes.push(Surface::Inspector(inspector));
            }
            Action::Stop => runtime.stop_streaming(&self.chat_id()?).map_err(error)?,
            Action::EditMessage(message, content) => {
                let turn = runtime
                    .edit_message(&self.chat_id()?, &message, &content)
                    .map_err(error)?;
                self.put_edited(turn);
            }
            Action::EditReasoning(message, reasoning) => {
                let turn = runtime
                    .edit_reasoning(&self.chat_id()?, &message, &reasoning)
                    .map_err(error)?;
                self.put_edited(turn);
            }
            Action::ToggleTurn(turn) => {
                let turn = runtime
                    .toggle_turn(&self.chat_id()?, &turn)
                    .map_err(error)?;
                self.put(turn);
            }
            Action::DeleteTurn(turn) => {
                let turn = runtime
                    .unregister_turn(&self.chat_id()?, &turn)
                    .map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    chat.remove(&turn.id);
                }
            }
            Action::DeleteMessage(message) => {
                let deletion = runtime
                    .delete_message(&self.chat_id()?, &message)
                    .map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    match deletion.turn {
                        Some(turn) if !deletion.deleted => chat.put(turn),
                        _ => chat.remove(&deletion.id),
                    }
                }
            }
            Action::DeleteTurns(turns) => {
                let turns: Vec<&str> = turns.iter().map(String::as_str).collect();
                let deleted = runtime
                    .unregister_turns(&self.chat_id()?, &turns)
                    .map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    for turn in &deleted {
                        chat.remove(turn);
                    }
                    chat.selecting = None;
                }
            }
            Action::MoveTurn(turn, index) => {
                let turn = runtime
                    .move_turn(&self.chat_id()?, &turn, index)
                    .map_err(error)?;
                if let Some(chat) = &mut self.chat {
                    let index = turn.index;
                    chat.put(turn);
                    chat.set_mark(index);
                }
                self.transcript.follow = true;
            }
            Action::CycleTurn(turn, direction) => {
                let turn = runtime
                    .swipe_turn(&self.chat_id()?, &turn, direction)
                    .map_err(error)?;
                self.put(turn);
            }
            Action::Itemization(message) => {
                let itemization = runtime
                    .read_message_itemization(&self.chat_id()?, &message)
                    .map_err(error)?;
                self.boxes
                    .push(Surface::Itemization(Itemization::new(&itemization)?));
            }
            Action::SwitchLeaf(turn) => {
                self.close_tree();
                let id = self.chat_id()?;
                runtime.switch_leaf(&id, turn.as_deref()).map_err(error)?;
                self.reproject()?;
            }
            Action::LabelTurn(turn, label) => {
                runtime
                    .label_turn(&self.chat_id()?, &turn, &label)
                    .map_err(error)?;
            }
            Action::ForkChat(turn) => {
                self.close_tree();
                let fork = runtime.fork_chat(&self.chat_id()?, &turn).map_err(error)?;
                return self.act(Action::OpenChat(fork));
            }
            Action::OpenSettings => {
                let chat = self.chat.as_ref().map(|chat| chat.id.clone());
                let settings = Board::settings(&runtime, chat)?;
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
                runtime
                    .rename_preset(kind, &name, &new_name)
                    .map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, new_name);
                }
            }
            Action::DeletePreset(kind, name) => {
                runtime.delete_preset(kind, &name).map_err(error)?;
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
                        Some(id) => runtime
                            .with_chat(&id, |chat| chat.provider(&config))
                            .map_err(error)?,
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
            Action::TestConnection => {
                let subject = self.subject()?;
                let Some(Surface::Settings(settings)) = self.boxes.last_mut() else {
                    return Ok(());
                };
                let request = runtime.start_request("connection test", move |runtime| {
                    match subject {
                        Some(id) => runtime.test_chat_connection(&id),
                        None => (runtime.default_adapter())
                            .and_then(|adapter| adapter.test_connection()),
                    }
                    .map(|()| Answer::ConnectionTested)
                });
                settings.content.testing = Some(request);
            }
            Action::ResetSamplers => self.patch(SettingsPatch {
                discard_sampler_overrides: true,
                ..SettingsPatch::default()
            })?,
            Action::Neutralize => self.patch(SettingsPatch {
                use_sampler_defaults: true,
                ..SettingsPatch::default()
            })?,
            Action::OpenLibrary => {
                let library = Board::library(&runtime);
                self.boxes.push(Surface::Library(Box::new(library)));
            }
            Action::NewItem(kind, name) => {
                let name = runtime
                    .save_library_object(kind, None, &name, &Map::new())
                    .map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, name);
                }
            }
            Action::ImportCard(path) => {
                let body = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                let name = runtime.import_character_card(&body).map_err(error)?;
                self.answered(|mode| matches!(mode, Mode::Name { .. }));
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(Kind::Character, name);
                }
            }
        }
        Ok(())
    }

    /// Show `chat`, open, with its transcript's window, the picker taken down, the composer
    /// focused.
    fn show_chat(&mut self, chat: Chat, transcript: Transcript) {
        self.chat = Some(chat);
        self.transcript = transcript;
        self.selection = Selection::default();
        self.docked = None;
        self.close_picker();
        self.set_focus(Focus::Composer);
    }

    /// Take the shown chat off the screen: parked with its window, first, or a temporary one
    /// deleted, its generation stopped first.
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

    /// With the shown chat gone, show the open chat shown last, else open the picker if it is
    /// not up.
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

    /// Put `turn` in the open chat's transcript.
    fn put(&mut self, turn: TurnView) {
        if let Some(chat) = &mut self.chat {
            chat.put(turn);
        }
    }

    /// Put `turn`, edited in its card, in the open chat's transcript, the edit saved.
    fn put_edited(&mut self, turn: TurnView) {
        if let Some(chat) = &mut self.chat {
            chat.edit = None;
            chat.put(turn);
        }
    }

    /// Whose settings a change goes to: while the settings box is up, the chat it edits, or
    /// none for the chat defaults; else the shown chat.
    fn subject(&self) -> Result<Option<String>, String> {
        match self.boxes.last() {
            Some(Surface::Settings(settings)) => Ok(settings.content.chat_id.clone()),
            _ => self.chat_id().map(Some),
        }
    }

    /// The top box's question or field, when `asking` says it is up, answered: the box goes
    /// back to its rows.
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

    /// Apply `patch` to the settings a change goes to: a chat's, taking the greetings it took
    /// out of the shown chat's transcript and putting the greetings it seeded in it, then
    /// refreshing what its connection reports off this thread; or the chat defaults.
    fn patch(&mut self, patch: SettingsPatch) -> Outcome {
        let Some(id) = self.subject()? else {
            return self.runtime.update_defaults(&patch).map_err(error);
        };
        let change = self
            .runtime
            .update_chat_settings(&id, &patch)
            .map_err(error)?;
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

    /// Set the value `target` edits to `value`.
    fn set(&mut self, target: Target, value: Value) -> Outcome {
        let one = |key: &str, value: Value| Map::from_iter([(key.to_owned(), value)]);
        let patch = match target {
            Target::Select(kind) => {
                return self.act(Action::Select(kind, decode(value)?, false));
            }
            Target::Provider => SettingsPatch {
                connection_provider: Some(decode::<Option<ProviderKey>>(value)?),
                ..SettingsPatch::default()
            },
            Target::Protocol => SettingsPatch {
                connection_protocol: Some(decode::<Protocol>(value)?),
                ..SettingsPatch::default()
            },
            Target::Connection(key) => SettingsPatch {
                connection_overrides: one(key, value),
                ..SettingsPatch::default()
            },
            Target::Sampler(key) => SettingsPatch {
                sampler_overrides: one(key, value),
                ..SettingsPatch::default()
            },
            Target::GlobalBans => SettingsPatch {
                global_banned_tokens: Some(decode(value)?),
                ..SettingsPatch::default()
            },
            Target::SystemPrompt => SettingsPatch {
                system_prompt: Some(Some(decode(value)?)),
                ..SettingsPatch::default()
            },
            Target::Participant(Kind::Persona, key) => SettingsPatch {
                persona_overrides: one(key, value),
                ..SettingsPatch::default()
            },
            Target::Participant(_, key) => SettingsPatch {
                character_overrides: one(key, value),
                ..SettingsPatch::default()
            },
            Target::HiddenGroup(title) => {
                let Some(Surface::Settings(settings)) = self.boxes.last() else {
                    return Ok(());
                };
                let mut hidden = settings.content.settings.sampler_hidden_groups.clone();
                hidden.retain(|group| group != title);
                if value == Value::Bool(true) {
                    hidden.push(title.to_owned());
                }
                SettingsPatch {
                    sampler_hidden_groups: Some(hidden),
                    ..SettingsPatch::default()
                }
            }
            Target::Shown(kind) => {
                if let Some(Surface::Library(library)) = self.boxes.last_mut() {
                    library.show(kind, decode(value)?);
                }
                return Ok(());
            }
            Target::Item(kind, name, key) => {
                self.runtime
                    .save_library_object(kind, Some(&name), &name, &one(&key, value))
                    .map_err(error)?;
                return Ok(());
            }
            Target::Ui(key) => {
                self.runtime.update_ui(&one(key, value)).map_err(error)?;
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

    /// Remove the chat's override of the value `target` edits.
    fn reset(&mut self, target: Target) -> Outcome {
        let keys = |key: &str| vec![key.to_owned()];
        let patch = match target {
            Target::Provider => SettingsPatch {
                connection_resets: keys("provider"),
                ..SettingsPatch::default()
            },
            Target::Protocol => SettingsPatch {
                connection_resets: keys("protocol"),
                ..SettingsPatch::default()
            },
            Target::Connection(key) => SettingsPatch {
                connection_resets: keys(key),
                ..SettingsPatch::default()
            },
            Target::Sampler(key) => SettingsPatch {
                sampler_resets: keys(key),
                ..SettingsPatch::default()
            },
            Target::SystemPrompt => SettingsPatch {
                system_prompt: Some(None),
                ..SettingsPatch::default()
            },
            Target::Participant(Kind::Persona, key) => SettingsPatch {
                persona_resets: keys(key),
                ..SettingsPatch::default()
            },
            Target::Participant(_, key) => SettingsPatch {
                character_resets: keys(key),
                ..SettingsPatch::default()
            },
            _ => return Err("Nothing to reset.".to_owned()),
        };
        self.patch(patch)
    }

    /// List the models of `listing`'s connection on a worker thread, returning the listing's
    /// number.
    pub fn start_listing(&self, listing: Listing) -> u64 {
        let list = Arc::clone(&self.list_models);
        self.runtime.start_request("model listing", move |runtime| {
            list(runtime, &listing).map(Answer::Models)
        })
    }

    /// Accept `generate` in the open chat and stream it on a thread of its own.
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

    /// Apply every stream event that arrived.
    pub fn drain_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.handle_event(event);
        }
    }

    /// Apply `event` to the open chat it is for, shown or parked: a turn event patches the
    /// transcript or begins the live generation's turn, a delta adds to the live generation, or to
    /// the continued message, and an outcome puts its turn in place and ends it. A provider
    /// request's answer goes where it was asked for, and a refreshed connection re-reads what
    /// its chat shows.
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
            StreamEvent::Refused { request, error } => self.answer(request, Err(error.to_string())),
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

    /// Report the failure `message` on the open chat with `chat_id`: as a row of its transcript
    /// when it is parked, else as [`App::show`] shows it.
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

    /// Apply the answer of the provider request numbered `request` where it was asked for, if
    /// that is still up: the models to the model picker, the models or providers to the list in
    /// place of a box's rows, the inspection to the inspector, the verdict to the settings' Test
    /// row, the views re-read first so what the test learned does not take it back. A refusal
    /// takes the picker, the list, or the inspector down, or reads Disconnected, and is
    /// reported. An answer nothing waits for is dropped.
    pub fn answer(&mut self, request: u64, answer: Result<Answer, String>) {
        if let Some(Dock {
            source: Source::Loading(awaited, current),
            ..
        }) = &self.dock
            && *awaited == request
        {
            let current = current.clone();
            self.dock = None;
            match answer {
                Ok(Answer::Models(models)) => {
                    self.dock = Some(Dock::models(models, current, self.composer.text()));
                }
                Ok(_) => {}
                Err(message) => self.fail(message),
            }
            return;
        }
        let inspecting = self.boxes.iter().position(|surface| {
            matches!(surface, Surface::Inspector(inspector) if inspector.loading == Some(request))
        });
        if let Some(at) = inspecting {
            let Surface::Inspector(inspector) = &self.boxes[at] else {
                return;
            };
            let generate = inspector.generate.clone();
            let inspected = match answer {
                Ok(Answer::Inspection(json)) => Inspector::new(&json, generate),
                Ok(_) => return,
                Err(message) => Err(message),
            };
            match inspected {
                Ok(inspector) => self.boxes[at] = Surface::Inspector(inspector),
                Err(message) => {
                    self.boxes.remove(at);
                    self.fail(message);
                }
            }
            return;
        }
        let testing = self.boxes.iter().any(|surface| {
            matches!(surface, Surface::Settings(settings) if settings.content.testing == Some(request))
        });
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
            if let Err(message) = answer {
                self.fail(message);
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
        if let Some(Err(message)) = answered {
            self.fail(message);
        }
    }

    /// Put a generation's outcome, `turn`, in the transcript of the open chat with `chat_id`, or
    /// show its path afresh when its leaf was switched while it ran.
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

    /// End the live generation in the chat with `chat_id` and wait for its thread, then re-read
    /// the views the generation may have changed, the transcript not among them.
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

/// The patch selecting the item of `kind` named `name`, or none, discarding its unsaved changes
/// if `discard`.
fn select_patch(kind: Kind, name: Option<String>, discard: bool) -> Result<SettingsPatch, String> {
    let patch = SettingsPatch::default();
    Ok(match kind {
        Kind::Connection => SettingsPatch {
            connection_preset: Some(name),
            ..patch
        },
        Kind::ChatCompletions | Kind::TextCompletions => SettingsPatch {
            sampler_preset: Some(name),
            discard_sampler_overrides: discard,
            ..patch
        },
        Kind::SystemPrompt => SettingsPatch {
            system_prompt_preset: Some(name),
            discard_system_prompt_override: discard,
            ..patch
        },
        Kind::ContextTemplate => SettingsPatch {
            context_template: Some(name),
            ..patch
        },
        Kind::InstructTemplate => SettingsPatch {
            instruct_template: Some(name),
            ..patch
        },
        Kind::Persona => SettingsPatch {
            persona: Some(name.ok_or("A persona is always selected.")?),
            ..patch
        },
        Kind::Character => SettingsPatch {
            character: Some(name.ok_or("A character is always selected.")?),
            ..patch
        },
    })
}

impl App {
    /// Stop every generation streaming, wait for each to end, and close every open chat; the
    /// first failure to close one is returned for `main` to report once the terminal is
    /// restored. Nothing is left to do after.
    pub fn shutdown(&mut self) -> Result<(), String> {
        let chats: Vec<Chat> = (self.chat.take().into_iter())
            .chain(self.parked.drain(..).map(|(chat, _)| chat))
            .collect();
        for chat in &chats {
            if chat.live.is_some() {
                let _ = self.runtime.stop_streaming(&chat.id);
            }
        }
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
    /// Shut down if a panic left it undone; by then the panic hook restored the terminal, so a
    /// failure is printed, and logged.
    fn drop(&mut self) {
        if let Err(message) = self.shutdown() {
            eprintln!("ashyo: {message}");
            error!("{message}");
        }
    }
}
