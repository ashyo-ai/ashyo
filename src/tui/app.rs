//! The application: the runtime it drives, the screens stacked over the chat list, the modal
//! over them, the status line, and the generation streaming; every key and stream event goes
//! through it, and every change it asks of the runtime. A failure it shows on the status line is
//! logged at `error` as well, except a generation's, which the runtime logged.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use ashyo::chat::SettingsPatch;
use ashyo::config::{Kind, Protocol, ProviderKey};
use ashyo::provider::ModelProvider;
use ashyo::runtime::{Direction, Runtime, StreamEvent};
use ashyo::view::TurnView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use log::error;
use serde_json::{Map, Value};

use super::chat::Chat;
use super::editor::Editor;
use super::field::{Field, Target};
use super::home::Home;
use super::inspector::{Inspector, Itemization};
use super::library::Library;
use super::settings::Settings;

/// A surface of the stack.
pub enum Screen {
    Home(Home),
    Chat(Chat),
    Settings(Box<Settings>),
    Library(Library),
    Inspector(Inspector),
    Itemization(Itemization),
}

/// The status line: what the last action reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Info(String),
    Error(String),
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

/// A generation streaming into the open chat, and what its events brought so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub chat_id: String,
    pub generate: Generate,
    pub content: String,
    pub reasoning: String,
    pub content_duration: f64,
    pub reasoning_duration: f64,
    pub started: Instant,
    /// The turn the generation began, once it started: a sent reply's new turn, a swipe's
    /// preview, the continued turn.
    pub turn: Option<TurnView>,
    /// Whether a delta arrived.
    pub received: bool,
    /// Whether stopping was asked.
    pub stopping: bool,
}

impl Live {
    pub fn new(chat_id: String, generate: Generate) -> Live {
        Live {
            chat_id,
            generate,
            content: String::new(),
            reasoning: String::new(),
            content_duration: 0.0,
            reasoning_duration: 0.0,
            started: Instant::now(),
            turn: None,
            received: false,
            stopping: false,
        }
    }
}

/// What a submitted prompt does with its text.
#[derive(Debug, Clone, PartialEq)]
pub enum Submit {
    Search,
    RenameChat(String),
    Field(Field),
    EditMessage(String),
    EditReasoning(String),
    SavePresetAs(Kind),
    RenamePreset(Kind, String),
    NewItem(Kind),
    ImportCard,
}

/// A modal over the screens, taking every key until it closes.
pub enum Modal {
    /// Text to enter: `Enter` submits, `Esc` cancels.
    Prompt {
        title: String,
        editor: Editor,
        submit: Submit,
        /// Why the text last submitted was refused.
        error: Option<String>,
    },
    /// A yes-or-no question: `y` does the action.
    Confirm {
        text: String,
        detail: Option<String>,
        action: Action,
    },
    /// Options to choose from, filtered by what is typed.
    Pick {
        title: String,
        options: Vec<(Value, String)>,
        filter: Editor,
        cursor: usize,
        target: Target,
    },
    /// Switching the item of a kind that has unsaved changes.
    Switch {
        kind: Kind,
        name: Option<String>,
        /// Whether the changes can be saved into the selected item first.
        savable: bool,
    },
}

impl Modal {
    pub fn prompt(title: impl Into<String>, text: impl Into<String>, submit: Submit) -> Modal {
        Modal::Prompt {
            title: title.into(),
            editor: Editor::new(text),
            submit,
            error: None,
        }
    }

    pub fn pick(title: impl Into<String>, options: Vec<(Value, String)>, target: Target) -> Modal {
        Modal::Pick {
            title: title.into(),
            options,
            filter: Editor::default(),
            cursor: 0,
            target,
        }
    }
}

/// What a key asks of the application.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Report on the status line.
    Status(Status),
    Search(String),
    OpenChat(String),
    CreateChat,
    CreateTemporaryChat,
    RenameChat(String, String),
    DeleteChat(String),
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

/// What a screen's key asks for.
pub enum Command {
    None,
    Do(Action),
    Modal(Modal),
    /// Re-read the views.
    Refresh,
    Back,
    Quit,
}

/// The application.
pub struct App {
    pub runtime: Arc<Runtime>,
    events: Receiver<StreamEvent>,
    pub screens: Vec<Screen>,
    pub modal: Option<Modal>,
    pub status: Option<Status>,
    pub live: Option<Live>,
    stream: Option<JoinHandle<()>>,
    pub quit: bool,
}

type Outcome = Result<(), String>;

fn error(error: impl ToString) -> String {
    error.to_string()
}

/// `value` as a `T`, or a message saying it is none.
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(error)
}

impl App {
    /// The application over `runtime`, following its generations by `events`, on the chat list.
    pub fn new(runtime: Arc<Runtime>, events: Receiver<StreamEvent>) -> App {
        let home = Home::new(&runtime);
        App {
            runtime,
            events,
            screens: vec![Screen::Home(home)],
            modal: None,
            status: None,
            live: None,
            stream: None,
            quit: false,
        }
    }

    pub fn screen(&self) -> &Screen {
        self.screens.last().expect("the chat list is never popped")
    }

    fn screen_mut(&mut self) -> &mut Screen {
        self.screens
            .last_mut()
            .expect("the chat list is never popped")
    }

    /// The open chat.
    pub fn chat(&self) -> Option<&Chat> {
        self.screens.iter().find_map(|screen| match screen {
            Screen::Chat(chat) => Some(chat),
            _ => None,
        })
    }

    fn chat_mut(&mut self) -> Option<&mut Chat> {
        self.screens.iter_mut().find_map(|screen| match screen {
            Screen::Chat(chat) => Some(chat),
            _ => None,
        })
    }

    fn chat_id(&self) -> Result<String, String> {
        self.chat()
            .map(|chat| chat.id.clone())
            .ok_or_else(|| "No chat is open.".to_owned())
    }

    /// Re-read every screen's view but the transcript, which is patched instead, reporting the
    /// first failure.
    pub fn refresh(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        let mut failure = None;
        for screen in &mut self.screens {
            let result = match screen {
                Screen::Home(home) => {
                    home.refresh(&runtime);
                    Ok(())
                }
                Screen::Chat(chat) => chat.refresh(&runtime),
                Screen::Settings(settings) => settings.refresh(&runtime),
                Screen::Library(library) => library.refresh(&runtime),
                Screen::Inspector(_) | Screen::Itemization(_) => Ok(()),
            };
            if let Err(message) = result {
                failure.get_or_insert(message);
            }
        }
        if let Some(message) = failure {
            self.show_failure(message);
        }
    }

    /// Show `message` on the status line, and log it.
    fn show_failure(&mut self, message: String) {
        error!("{message}");
        self.status = Some(Status::Error(message));
    }

    /// Keep what changes on its own current: the transport status the settings show.
    pub fn tick(&mut self) {
        let runtime = Arc::clone(&self.runtime);
        if let Screen::Settings(settings) = self.screen_mut() {
            settings.tick(&runtime);
        }
    }

    /// Handle `key`: `Ctrl+C` quits; the modal takes it, else the top screen.
    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if let Some(modal) = self.modal.take() {
            let (modal, action) = super::modal::handle_key(modal, key);
            self.modal = modal;
            if let Some(action) = action {
                self.perform(action);
            }
            return;
        }
        let live = self.live.is_some();
        let command = match self.screen_mut() {
            Screen::Home(home) => home.handle_key(key),
            Screen::Chat(chat) => chat.handle_key(key, live),
            Screen::Settings(settings) => settings.handle_key(key),
            Screen::Library(library) => library.handle_key(key),
            Screen::Inspector(inspector) => inspector.handle_key(key),
            Screen::Itemization(itemization) => itemization.handle_key(key),
        };
        match command {
            Command::None => {}
            Command::Do(action) => self.perform(action),
            Command::Modal(modal) => self.modal = Some(modal),
            Command::Refresh => self.refresh(),
            Command::Back => self.back(),
            Command::Quit => self.quit = true,
        }
    }

    /// Leave the top screen for the one under it; leaving the chat closes it.
    fn back(&mut self) {
        if matches!(self.screen(), Screen::Chat(_)) {
            return self.perform(Action::CloseChat);
        }
        if self.screens.len() > 1 {
            self.screens.pop();
            self.refresh();
        }
    }

    /// Do `action`, patching the transcript with what it returns, then re-read the other views; a
    /// failure goes to the status line.
    pub fn perform(&mut self, action: Action) {
        self.status = None;
        match self.act(action) {
            Ok(()) => self.refresh(),
            Err(message) => {
                self.refresh();
                self.show_failure(message);
            }
        }
    }

    fn act(&mut self, action: Action) -> Outcome {
        let runtime = Arc::clone(&self.runtime);
        match action {
            Action::Status(status) => self.status = Some(status),
            Action::Search(query) => {
                if let Screen::Home(home) = self.screen_mut() {
                    home.search(query);
                }
            }
            Action::OpenChat(id) => {
                runtime.open_chat(&id).map_err(error)?;
                self.push_chat(id)?;
            }
            Action::CreateChat => self.push_chat(runtime.create_chat(None))?,
            Action::CreateTemporaryChat => self.push_chat(runtime.create_temporary_chat(None))?,
            Action::RenameChat(id, name) => {
                let open = self.chat().is_some_and(|chat| chat.id == id);
                if !open {
                    runtime.open_chat(&id).map_err(error)?;
                }
                let renamed = runtime.rename_chat(&id, &name).map_err(error);
                if !open {
                    runtime.close_chat(&id).map_err(error)?;
                }
                let renamed = renamed?;
                if let Some(chat) = self.chat_mut().filter(|chat| chat.id == id) {
                    chat.view.name = Some(renamed);
                }
            }
            Action::DeleteChat(id) => runtime.delete_chat(&id).map_err(error)?,
            Action::CloseChat => {
                runtime.close_chat(&self.chat_id()?).map_err(error)?;
                self.screens.truncate(1);
            }
            Action::Generate(generate) => {
                self.generate(generate)?;
                if matches!(self.screen(), Screen::Inspector(_)) {
                    self.screens.pop();
                }
            }
            Action::Inspect(generate) => {
                let id = self.chat_id()?;
                let inspection = match &generate {
                    Generate::Send(content) => runtime.inspect_chat_send(&id, content),
                    Generate::Swipe(turn) => runtime.inspect_chat_swipe(&id, turn),
                    Generate::Continue(turn) => runtime.inspect_chat_continue(&id, turn),
                }
                .map_err(error)?;
                let inspector = Inspector::new(&inspection, generate)?;
                self.screens.push(Screen::Inspector(inspector));
            }
            Action::Stop => {
                if let Some(live) = &mut self.live {
                    live.stopping = true;
                }
                runtime.stop_streaming(&self.chat_id()?).map_err(error)?;
            }
            Action::EditMessage(message, content) => {
                let turn = runtime
                    .edit_message(&self.chat_id()?, &message, &content)
                    .map_err(error)?;
                self.put(turn);
            }
            Action::EditReasoning(message, reasoning) => {
                let turn = runtime
                    .edit_reasoning(&self.chat_id()?, &message, &reasoning)
                    .map_err(error)?;
                self.put(turn);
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
                if let Some(chat) = self.chat_mut() {
                    chat.remove(&turn.id);
                }
            }
            Action::DeleteMessage(message) => {
                let deletion = runtime
                    .delete_message(&self.chat_id()?, &message)
                    .map_err(error)?;
                if let Some(chat) = self.chat_mut() {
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
                if let Some(chat) = self.chat_mut() {
                    for turn in &deleted {
                        chat.remove(turn);
                    }
                    chat.end_selection();
                }
            }
            Action::MoveTurn(turn, index) => {
                let turn = runtime
                    .move_turn(&self.chat_id()?, &turn, index)
                    .map_err(error)?;
                if let Some(chat) = self.chat_mut() {
                    chat.cursor = turn.index;
                    chat.put(turn);
                }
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
                self.screens
                    .push(Screen::Itemization(Itemization::new(&itemization)?));
            }
            Action::OpenSettings => {
                let settings = Settings::new(&runtime, self.chat_id()?)?;
                self.screens.push(Screen::Settings(Box::new(settings)));
            }
            Action::Set(target, value) => self.set(target, value)?,
            Action::Reset(target) => self.reset(target)?,
            Action::Select(kind, name, discard) => {
                let dirty = !discard
                    && match self.screen() {
                        Screen::Settings(settings) => settings.dirty(kind),
                        _ => false,
                    };
                if dirty {
                    let savable = match self.screen() {
                        Screen::Settings(settings) => settings.selected(kind).is_some(),
                        _ => false,
                    };
                    self.modal = Some(Modal::Switch {
                        kind,
                        name,
                        savable,
                    });
                } else {
                    self.patch(select_patch(kind, name, discard)?)?;
                }
            }
            Action::SaveThenSelect(kind, name) => {
                runtime.save_preset(&self.chat_id()?, kind).map_err(error)?;
                self.patch(select_patch(kind, name, false)?)?;
            }
            Action::SavePreset(kind) => {
                runtime.save_preset(&self.chat_id()?, kind).map_err(error)?;
                self.status = Some(Status::Info("Saved.".to_owned()));
            }
            Action::SavePresetAs(kind, name) => {
                let name = runtime
                    .save_preset_as(&self.chat_id()?, kind, &name)
                    .map_err(error)?;
                self.status = Some(Status::Info(format!("Saved as {name}.")));
            }
            Action::RenamePreset(kind, name, new_name) => {
                runtime
                    .rename_preset(kind, &name, &new_name)
                    .map_err(error)?;
                if let Screen::Library(library) = self.screen_mut() {
                    library.follow(new_name);
                }
            }
            Action::DeletePreset(kind, name) => {
                runtime.delete_preset(kind, &name).map_err(error)?;
            }
            Action::PickModel(target) => {
                let models = match &target {
                    Target::Item(_, name, _) => {
                        runtime.list_library_connection_models(Some(name), &Map::new())
                    }
                    _ => runtime
                        .adapter(&self.chat_id()?)
                        .and_then(|adapter| adapter.list_models()),
                }
                .map_err(error)?;
                if models.is_empty() {
                    return Err("No models found.".to_owned());
                }
                let options = models
                    .into_iter()
                    .map(|model| {
                        let context = model
                            .context_length
                            .map(|length| format!(" · {length} context"))
                            .unwrap_or_default();
                        let label = format!("{} · {}{context}", model.name, model.id);
                        (Value::String(model.id), label)
                    })
                    .collect();
                self.modal = Some(Modal::pick("Select model", options, target));
            }
            Action::PickModelProvider(field) => {
                let config = runtime.config();
                let provider = match &field.target {
                    Target::Item(_, name, _) => (config.connection_presets.iter())
                        .find(|preset| preset.name == *name)
                        .map(|preset| preset.provider),
                    _ => runtime
                        .with_chat(&self.chat_id()?, |chat| chat.provider(&config))
                        .map_err(error)?,
                }
                .ok_or_else(|| error(ashyo::chat::Error::NoProvider))?;
                let providers = runtime
                    .list_model_providers(config.provider(provider))
                    .map_err(error)?;
                self.modal = Some(model_provider_picker(field, providers)?);
            }
            Action::TestConnection => {
                let result = runtime.test_chat_connection(&self.chat_id()?);
                if let Screen::Settings(settings) = self.screen_mut() {
                    settings.connected = result.is_ok();
                }
                result.map_err(error)?;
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
                self.screens.push(Screen::Library(Library::new(&runtime)));
            }
            Action::NewItem(kind, name) => {
                let name = runtime
                    .save_library_object(kind, None, &name, &Map::new())
                    .map_err(error)?;
                if let Screen::Library(library) = self.screen_mut() {
                    library.follow(name);
                }
            }
            Action::ImportCard(path) => {
                let body =
                    std::fs::read(path.trim()).map_err(|e| format!("{}: {e}", path.trim()))?;
                let name = runtime.import_character_card(&body).map_err(error)?;
                if let Screen::Library(library) = self.screen_mut() {
                    library.follow(name.clone());
                }
                self.status = Some(Status::Info(format!("Imported {name}.")));
            }
        }
        Ok(())
    }

    /// Open the screen of the open chat with `id` over the chat list.
    fn push_chat(&mut self, id: String) -> Outcome {
        let chat = Chat::open(&self.runtime, id)?;
        self.screens.truncate(1);
        self.screens.push(Screen::Chat(chat));
        Ok(())
    }

    /// Put `turn` in the open chat's transcript.
    fn put(&mut self, turn: TurnView) {
        if let Some(chat) = self.chat_mut() {
            chat.put(turn);
        }
    }

    /// Apply `patch` to the open chat's settings, putting the greetings it seeded in the
    /// transcript.
    fn patch(&mut self, patch: SettingsPatch) -> Outcome {
        let seeded = self
            .runtime
            .update_chat_settings(&self.chat_id()?, &patch)
            .map_err(error)?;
        if let Some(turn) = seeded {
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
                let Screen::Settings(settings) = self.screen() else {
                    return Ok(());
                };
                let mut hidden = settings.settings.sampler_hidden_groups.clone();
                hidden.retain(|group| group != title);
                if value == Value::Bool(true) {
                    hidden.push(title.to_owned());
                }
                SettingsPatch {
                    sampler_hidden_groups: Some(hidden),
                    ..SettingsPatch::default()
                }
            }
            Target::Item(kind, name, key) => {
                self.runtime
                    .save_library_object(kind, Some(&name), &name, &one(&key, value))
                    .map_err(error)?;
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
        if let (Generate::Send(_), Some(chat)) = (&generate, self.chat_mut()) {
            chat.composer.take();
        }
        self.live = Some(Live::new(id, generate));
        let runtime = Arc::clone(&self.runtime);
        let stream = thread::Builder::new()
            .name("stream".to_owned())
            .spawn(move || runtime.stream(generation))
            .expect("failed to spawn the stream thread");
        self.stream = Some(stream);
        Ok(())
    }

    /// Apply every stream event that arrived.
    pub fn drain_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.handle_event(event);
        }
    }

    /// The open chat's screen, if its chat is the one with `chat_id`.
    fn chat_of(&mut self, chat_id: &str) -> Option<&mut Chat> {
        self.chat_mut().filter(|chat| chat.id == chat_id)
    }

    /// Apply `event`: a turn event patches the transcript or begins the live generation's turn,
    /// a delta adds to the live generation, or to the continued message, and an outcome puts
    /// its turn in place and ends it.
    pub fn handle_event(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Start { chat_id, turn } => {
                let Some(live) = self.live.as_mut().filter(|live| live.chat_id == chat_id) else {
                    return;
                };
                live.turn = Some(turn.clone());
                if matches!(live.generate, Generate::Continue(_))
                    && let Some(chat) = self.chat_of(&chat_id)
                {
                    chat.put(turn);
                }
            }
            StreamEvent::Append { chat_id, turn } => {
                if let Some(chat) = self.chat_of(&chat_id) {
                    chat.put(turn);
                }
            }
            StreamEvent::Update { chat_id, turn } => {
                if let Some(chat) = self.chat_of(&chat_id) {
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
                ..
            } => {
                let Some(live) = self.live.as_mut().filter(|live| live.chat_id == chat_id) else {
                    return;
                };
                live.content.push_str(&content);
                live.reasoning.push_str(&reasoning);
                live.content_duration = content_duration;
                live.reasoning_duration = reasoning_duration;
                live.received = true;
                if matches!(live.generate, Generate::Continue(_))
                    && let Some(chat) = self.chat_of(&chat_id)
                {
                    let durations = (content_duration, reasoning_duration);
                    chat.append_delta(&turn_id, (&content, &reasoning), durations);
                }
            }
            StreamEvent::Finished { chat_id, turn } | StreamEvent::Stopped { chat_id, turn } => {
                if let Some(chat) = self.chat_of(&chat_id) {
                    chat.put(turn);
                }
                self.finish(&chat_id);
            }
            StreamEvent::Discarded { chat_id, turn } => {
                if let (Some(turn), Some(chat)) = (turn, self.chat_of(&chat_id)) {
                    chat.put(turn);
                }
                self.finish(&chat_id);
            }
            StreamEvent::Failed { chat_id, error } => {
                self.finish(&chat_id);
                self.status = Some(Status::Error(error.to_string()));
            }
        }
    }

    /// End the live generation in the chat with `chat_id`, then re-read the views the
    /// generation may have changed, the transcript not among them.
    fn finish(&mut self, chat_id: &str) {
        if self
            .live
            .as_ref()
            .is_some_and(|live| live.chat_id == chat_id)
        {
            self.live = None;
            if let Some(stream) = self.stream.take() {
                let _ = stream.join();
            }
        }
        self.refresh();
    }
}

pub fn model_provider_picker(field: Field, providers: Vec<ModelProvider>) -> Result<Modal, String> {
    let listed: Vec<Value> = field.value.as_array().cloned().unwrap_or_default();
    let options: Vec<(Value, String)> = providers
        .into_iter()
        .filter(|provider| !listed.contains(&Value::from(provider.id.as_str())))
        .map(|provider| {
            let mut list = listed.clone();
            list.push(Value::from(provider.id.as_str()));
            let label = format!("{} · {}", provider.name, provider.id);
            (Value::Array(list), label)
        })
        .collect();
    if options.is_empty() {
        return Err("Nothing left to add.".to_owned());
    }
    Ok(Modal::pick("Add provider", options, field.target))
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
    /// Stop the generation streaming, wait for it to end, and close the open chat, leaving the
    /// chat list; a failure to close it is returned for `main` to report once the terminal is
    /// restored. Nothing is left to do after.
    pub fn shutdown(&mut self) -> Result<(), String> {
        let Some(id) = self.chat().map(|chat| chat.id.clone()) else {
            return Ok(());
        };
        if self.live.take().is_some() {
            let _ = self.runtime.stop_streaming(&id);
        }
        if let Some(stream) = self.stream.take() {
            let _ = stream.join();
        }
        self.screens.truncate(1);
        self.runtime.close_chat(&id).map_err(error)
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
