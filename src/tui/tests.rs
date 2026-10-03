use std::cell::Cell;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ashyo::chat::{HumanMessage, LABEL_LIMIT, Message, ModelMessage, Turn, parse_messages};
use ashyo::config::{Backend, ColorScheme, Kind, PromptPostProcessing, Protocol};
use ashyo::context::{
    self, Budget, Collector, Estimate, Eviction, EvictionRun, Item, ItemizationStatus, ItemizedPrompt, Method, Origin,
    Overview, OverviewCategory, OverviewChild, OverviewKey, Plan, Presentation, PromptBudget, RequestType, Snapshot,
    Tier, TreeNode, TreeNodeKind,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Role};
use ashyo::provider::ModelProvider;
use ashyo::provider::{codex, koboldcpp, openrouter};
use ashyo::runtime::{Error, Paths, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::transport::{Request, Status};
use ashyo::view::{ContextUsage, Control, EndpointView, TurnView};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use serde_json::{Map, Value, json};

use super::app::{Action, App, Focus, Generate, ListModels, Listing, Live, Report, Surface};
use super::board::{
    ACCOUNT_DELETION, ADD_ACCOUNT, Board, CANCEL_LOGIN, CARD_PATH, DELETE_ENTRY, LOG_IN_BROWSER, LOG_IN_DEVICE,
    LOG_OUT, List, Mode as BoardMode, NAME_REQUIRED, NOTHING_TO_ADD,
};
use super::chat::EDIT_HINT;
use super::clipboard;
use super::commands::{COMMANDS, Command as SlashCommand, Kind as ArgumentKind, argument_hint};
use super::completion::Source;
use super::editor::Editor;
use super::field::{Field, Target};
use super::format::{width, wrap, wrap_ranges};
use super::frame::{Layout, QUIT_QUESTION, box_areas};
use super::input::NO_CHAT;
use super::inspector::{Itemization, View as ItemizationView};
use super::keyshelp;
use super::library::{DELETE_ITEM, EMPTY, Library, NEW_ITEM};
use super::picker::{Mode, Row};
use super::popup::Popup;
use super::scroll::MARKER_WIDTH;
use super::settings::{CATEGORIES, Category, NO_ACCOUNT, PendingLogin, Settings};
use super::terminal;
use super::theme::{P, palette};
use super::tree::{Tree, View as TreeView};

fn config() -> Value {
    json!({
        "ui": {"color_scheme": "blue_graphite"},
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions", "port": 5002}
        ],
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her.", "greetings": ["Hi.", "Hello."]}]
    })
}

fn runtime_with(name: &str, config: Value) -> Arc<Runtime> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join("tui").join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        credentials_file: root.join("auth.json"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config.to_string()).unwrap();
    let runtime = Runtime::prepare(paths).unwrap();
    offline(&runtime);
    Arc::new(runtime)
}

fn offline(runtime: &Runtime) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let remote = runtime.config().providers.into_iter().filter(|provider| provider.address != "127.0.0.1");
    for mut provider in remote {
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        for endpoint in provider.endpoints.iter_mut().filter(|endpoint| endpoint.host.is_some()) {
            endpoint.host = Some(format!("127.0.0.1:{port}"));
        }
        runtime.set_provider(provider);
    }
}

fn launch(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    launch_on(runtime_with(name, config()))
}

fn launch_on(runtime: Arc<Runtime>) -> (App, mpsc::Sender<StreamEvent>) {
    super::format::set_locale(Some("en-US"));
    let (sender, receiver) = mpsc::channel();
    let from_runtime = runtime.stream_events();
    let forward = sender.clone();
    std::thread::spawn(move || {
        for event in from_runtime {
            if forward.send(event).is_err() {
                return;
            }
        }
    });
    let mut app = App::new(runtime, receiver);
    super::theme::show(app.scheme());
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = Rc::clone(&now);
    app.clock = Box::new(move || clock.get());
    app.read_clipboard = Box::new(|| Err("no tool".to_owned()));
    CLOCKS.with(|clocks| clocks.borrow_mut().push(now));
    (app, sender)
}

fn start(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    let (mut app, events) = launch(name);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    (app, events)
}

fn new_chat(app: &mut App) -> String {
    command(app, "/new");
    shown_chat(app).id.clone()
}

fn shown_chat(app: &App) -> &super::chat::Chat {
    app.chat.as_ref().expect("a chat is shown")
}

fn shown_chat_mut(app: &mut App) -> &mut super::chat::Chat {
    app.chat.as_mut().expect("a chat is shown")
}

fn set_live(app: &mut App, generate: Generate) {
    let started = app.now();
    shown_chat_mut(app).live = Some(Live::new(generate, started));
}

fn picker(app: &mut App) -> &mut super::picker::Picker {
    match app.boxes.last_mut() {
        Some(Surface::Picker(picker)) => picker,
        _ => panic!("the picker is open"),
    }
}

fn picker_rows(app: &mut App) -> Vec<String> {
    picker(app)
        .rows()
        .iter()
        .map(|row| match row {
            Row::Chat(entry) => entry.label.clone(),
            Row::Rule => "─".to_owned(),
        })
        .collect()
}

fn picker_box(app: &mut App) -> (String, Vec<String>) {
    box_at(app, 120, 30)
}

fn box_at(app: &mut App, width: u16, height: u16) -> (String, Vec<String>) {
    let buffer = draw(app, width, height);
    let (_, title, _) = box_areas(buffer.area);
    let window = app.box_content().0;
    let title = cells(&buffer, title.y, title.x, title.right()).trim_end().to_owned();
    let bar = window.right() - 1;
    let scrolls = (window.y..window.bottom()).any(|y| buffer[(bar, y)].symbol() == "█");
    let rows = (window.y..window.bottom())
        .map(|y| cells(&buffer, y, window.x, if scrolls { bar } else { window.right() }).trim_end().to_owned())
        .collect();
    (title, rows)
}

fn saved_chat(app: &App, name: &str) -> String {
    let id = app.runtime.create_chat(None);
    app.runtime.rename_chat(&id, name).unwrap();
    app.runtime.close_chat(&id).unwrap();
    id
}

thread_local! {
    static CLOCKS: std::cell::RefCell<Vec<Rc<Cell<Instant>>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn advance(millis: u64) {
    CLOCKS.with(|clocks| {
        let clocks = clocks.borrow();
        let clock = clocks.last().unwrap();
        clock.set(clock.get() + Duration::from_millis(millis));
    });
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, codes: &[KeyCode]) {
    for &code in codes {
        app.handle_key(key(code));
    }
}

fn chord(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, modifiers));
}

fn ctrl(app: &mut App, c: char) {
    chord(app, KeyCode::Char(c), KeyModifiers::CONTROL);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &[KeyCode::Char(c)]);
    }
}

fn replace(app: &mut App, text: &str) {
    ctrl(app, 'a');
    type_text(app, text);
}

fn clear(app: &mut App) {
    ctrl(app, 'a');
    press(app, &[KeyCode::Backspace]);
}

fn to_transcript(app: &mut App) {
    chord(app, KeyCode::Up, KeyModifiers::CONTROL);
}

fn command(app: &mut App, text: &str) {
    app.focus = Focus::Composer;
    replace(app, text);
    press(app, &[KeyCode::Enter]);
}

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
    app.handle_input(Event::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE }));
}

fn click(app: &mut App, x: u16, y: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
}

fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

fn drag_select(app: &mut App, from: (u16, u16), to: (u16, u16)) -> String {
    drag(app, from, to);
    app.selected_text().unwrap()
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn row(buffer: &Buffer, y: u16) -> String {
    cells(buffer, y, 0, buffer.area.width).trim_end().to_owned()
}

fn cells(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
    let wide = |x: u16| x > from && width(buffer[(x - 1, y)].symbol()) > 1;
    (from..to).filter(|&x| !wide(x)).map(|x| buffer[(x, y)].symbol()).collect()
}

fn row_of(buffer: &Buffer, text: &str) -> u16 {
    (0..buffer.area.height).find(|&y| row(buffer, y).contains(text)).unwrap_or_else(|| panic!("no row holds {text:?}"))
}

fn column_of(line: &str, text: &str) -> u16 {
    let at = (line.find(text)).unwrap_or_else(|| panic!("no {text:?} in {line:?}"));
    line[..at].chars().count() as u16
}

fn text_row(buffer: &Buffer, y: u16) -> String {
    cells(buffer, y, 0, buffer.area.width - 1).trim_end().to_owned()
}

fn rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height).map(|y| row(buffer, y)).collect()
}

fn screen(app: &mut App) -> String {
    rows(&draw(app, 160, 50)).join("\n")
}

fn assert_shows(app: &mut App, text: &str) {
    let screen = screen(app);
    assert!(screen.contains(text), "{text:?} not on screen:\n{screen}");
}

fn assert_hides(app: &mut App, text: &str) {
    let screen = screen(app);
    assert!(!screen.contains(text), "{text:?} on screen:\n{screen}");
}

fn awaiting(app: &App) -> bool {
    let picker = (app.dock.as_ref()).is_some_and(|dock| matches!(dock.source, Source::Loading(..)));
    let boxes = app.boxes.iter().any(|surface| match surface {
        Surface::Settings(settings) => {
            settings.content.testing.is_some()
                || matches!(&settings.mode, BoardMode::List(list) if list.loading.is_some())
        }
        Surface::Library(library) => {
            matches!(&library.mode, BoardMode::List(list) if list.loading.is_some())
        }
        Surface::Inspector(inspector) => inspector.loading.is_some(),
        _ => false,
    });
    picker || boxes
}

fn wait_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.drain_events();
        if done(app) {
            return;
        }
        assert!(Instant::now() < deadline, "no answer arrived");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn settle(app: &mut App) {
    wait_until(app, |app| !awaiting(app));
}

fn take_report(app: &mut App) -> Option<Report> {
    settle(app);
    if let Some(report) = app.notice.take() {
        return Some(report);
    }
    app.chat.as_mut().and_then(|chat| chat.notes.pop()).map(|note| note.report)
}

fn failure(app: &mut App) -> Option<String> {
    match take_report(app) {
        Some(Report::Failure(message)) => Some(message),
        Some(Report::Notice(message)) => panic!("a notice, {message:?}, where a failure was"),
        None => None,
    }
}

fn assert_refused(app: &mut App, why: &str) {
    assert!(failure(app).is_some(), "{why}");
}

fn refused(app: &mut App) -> Option<String> {
    assert_eq!(take_report(app), None, "a refusal next to its input is not on the status row");
    let board = match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.refusal.clone(),
        Some(Surface::Library(library)) => library.refusal.clone(),
        Some(_) => None,
        None => app.refusal.clone(),
    };
    board.or_else(|| popup(app)?.error.clone())
}

fn settings(app: &mut App) -> &mut Board<Settings> {
    match app.boxes.last_mut() {
        Some(Surface::Settings(settings)) => settings,
        _ => panic!("the settings are open"),
    }
}

fn library(app: &mut App) -> &mut Board<Library> {
    match app.boxes.last_mut() {
        Some(Surface::Library(library)) => library,
        _ => panic!("the library is open"),
    }
}

fn chat_with_greetings(app: &mut App) -> String {
    new_chat(app);
    open_settings(app, Category::Participants);
    pick(app, "Preset", 1, "Aria");
    press(app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    shown_chat(app).id.clone()
}

fn settings_category(app: &mut App) -> Category {
    CATEGORIES[settings(app).category]
}

fn select_row(app: &mut App, label: &str, nth: usize) {
    let (rows, cursor) = match app.boxes.last_mut().unwrap() {
        Surface::Settings(settings) => {
            settings.on_rows = true;
            (&settings.rows, &mut settings.cursor)
        }
        Surface::Library(library) => {
            library.on_rows = true;
            (&library.rows, &mut library.cursor)
        }
        _ => panic!("no rows"),
    };
    let found = (rows.iter().enumerate())
        .filter(|(_, row)| row.label == label && !row.is_heading())
        .nth(nth)
        .unwrap_or_else(|| panic!("no row {label:?}"))
        .0;
    *cursor = found;
}

fn set_field(app: &mut App, label: &str, nth: usize, text: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    replace(app, text);
    press(app, &[KeyCode::Enter]);
}

fn pick(app: &mut App, label: &str, nth: usize, choice: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    choose(app, choice);
}

fn open_settings(app: &mut App, category: Category) {
    command(app, "/settings");
    open_category(app, category);
}

fn open_category(app: &mut App, category: Category) {
    press(app, &[KeyCode::Left]);
    for _ in CATEGORIES {
        press(app, &[KeyCode::Up]);
    }
    for _ in CATEGORIES {
        if settings_category(app) == category {
            break;
        }
        press(app, &[KeyCode::Down]);
    }
    assert_eq!(settings_category(app), category);
    press(app, &[KeyCode::Right]);
}

fn with_row<R>(app: &mut App, label: &str, nth: usize, f: impl FnOnce(&super::field::Row) -> R) -> R {
    let rows = match app.boxes.last() {
        Some(Surface::Settings(settings)) => &settings.rows,
        Some(Surface::Library(library)) => &library.rows,
        _ => panic!("neither the settings nor the library is open"),
    };
    let row = (rows.iter().filter(|row| row.label == label && !row.is_heading()).nth(nth))
        .unwrap_or_else(|| panic!("no row {label:?}"));
    f(row)
}

fn value_of(app: &mut App, label: &str, nth: usize) -> (String, bool) {
    with_row(app, label, nth, |row| (row.value.clone().unwrap_or_default(), row.overridden))
}

fn color_of(app: &mut App, label: &str) -> Option<Color> {
    with_row(app, label, 0, |row| row.color)
}

fn board_mode(app: &mut App) -> &mut BoardMode {
    match app.boxes.last_mut() {
        Some(Surface::Settings(settings)) => &mut settings.mode,
        Some(Surface::Library(library)) => &mut library.mode,
        _ => panic!("neither the settings nor the library is open"),
    }
}

fn on_rows(app: &mut App) -> bool {
    matches!(board_mode(app), BoardMode::Rows)
}

fn box_list(app: &mut App) -> &mut List {
    settle(app);
    match board_mode(app) {
        BoardMode::List(list) => list,
        _ => panic!("no list is up"),
    }
}

fn list_labels(app: &mut App) -> Vec<String> {
    let list = box_list(app);
    list.shown().iter().map(|choice| choice.label.clone()).collect()
}

fn choose(app: &mut App, label: &str) {
    let labels = list_labels(app);
    let at = (labels.iter().position(|shown| shown == label)).unwrap_or_else(|| panic!("no {label:?} in {labels:?}"));
    while box_list(app).cursor != at {
        let code = if box_list(app).cursor < at { KeyCode::Down } else { KeyCode::Up };
        press(app, &[code]);
    }
    press(app, &[KeyCode::Enter]);
}

fn box_title(app: &mut App) -> String {
    picker_box(app).0
}

fn footer_rows(app: &mut App) -> Vec<String> {
    let buffer = draw(app, 120, 30);
    let below = app.box_content().1;
    (below.y..below.bottom()).map(|y| cells(&buffer, y, below.x, below.right()).trim_end().to_owned()).collect()
}

fn footer(app: &mut App) -> String {
    footer_rows(app).last().cloned().unwrap_or_default()
}

fn search_row(app: &mut App) -> (String, bool) {
    let buffer = draw(app, 120, 30);
    let window = app.box_content().0;
    let (x, y) = (window.y..window.bottom())
        .flat_map(|y| (window.x..window.right()).map(move |x| (x, y)))
        .find(|&(x, y)| buffer[(x, y)].symbol() == "🔍")
        .expect("a search row");
    let text = cells(&buffer, y, x, window.right()).trim_end().to_owned();
    let cursor = buffer[(x + width(&text) as u16, y)].modifier.contains(Modifier::REVERSED);
    (text, cursor)
}

fn note_row(app: &mut App) -> String {
    let rows = footer_rows(app);
    rows.get(1..rows.len().saturating_sub(1)).and_then(|notes| notes.first()).cloned().unwrap_or_default()
}

fn field_text(app: &App) -> Option<String> {
    popup(app).and_then(|popup| popup.field.as_ref()).map(|field| field.text().to_owned())
}

fn asked(app: &App) -> (Option<String>, Option<String>, Vec<String>) {
    let popup = popup(app).expect("a popup is open");
    (popup.title.clone(), popup.detail.clone(), popup.items.clone())
}

fn erase(app: &mut App) {
    while field_text(app).is_some_and(|text| !text.is_empty()) {
        press(app, &[KeyCode::Backspace]);
    }
}

fn run_act(app: &mut App, act: &str) {
    press(app, &[KeyCode::Tab]);
    assert_eq!(popup(app).map(|popup| popup.title.clone()), Some(None), "tab opens the row's actions in a menu");
    for _ in 0..12 {
        if highlighted(app).as_deref() == Some(act) {
            press(app, &[KeyCode::Enter]);
            return;
        }
        press(app, &[KeyCode::Tab]);
    }
    panic!("no action {act:?}: {:?}", popup(app));
}

fn backs_to_menu(app: &mut App, act: &str) {
    press(app, &[KeyCode::Esc]);
    assert_eq!(
        (popup(app).map(|popup| popup.title.clone()), highlighted(app).as_deref()),
        (Some(None), Some(act)),
        "esc goes back to the menu on the action"
    );
    press(app, &[KeyCode::Enter]);
}

fn acts(app: &mut App) -> Vec<String> {
    let acts = match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.actions(),
        Some(Surface::Library(library)) => library.actions(),
        _ => panic!("neither the settings nor the library is open"),
    };
    acts.iter().map(|act| act.label()).collect()
}

fn add_turn(app: &App, id: &str, message: impl FnOnce(&ashyo::chat::Chat) -> Message) -> TurnView {
    let turn = app
        .runtime
        .with_chat(id, |chat| {
            let turn = Turn::new(message(chat));
            let turn_id = turn.id.clone();
            chat.register_turn(turn);
            turn_id
        })
        .unwrap();
    app.runtime.turn_view(id, &turn).unwrap()
}

fn add_user_turn(app: &App, id: &str, content: &str) -> TurnView {
    add_turn(app, id, |chat| Message::Human(HumanMessage::new(chat, content.to_owned())))
}

fn add_model_turn(app: &App, id: &str, content: &str, reasoning: &str) -> TurnView {
    add_turn(app, id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = content.to_owned();
        message.reasoning = reasoning.to_owned();
        Message::Model(message)
    })
}

macro_rules! turn_event {
    ($variant:ident, $chat_id:expr, $turn:expr) => {
        StreamEvent::$variant { chat_id: $chat_id.to_owned(), turn: $turn }
    };
}

fn delta(chat_id: &str, turn_id: &str, content: &str) -> StreamEvent {
    StreamEvent::Delta {
        chat_id: chat_id.to_owned(),
        turn_id: turn_id.to_owned(),
        content: content.to_owned(),
        reasoning: String::new(),
        content_duration: 0.5,
        reasoning_duration: 0.0,
        reply_received_time: None,
    }
}

fn transcript(app: &App) -> Vec<String> {
    let turns = &shown_chat(app).view.turns;
    turns.iter().map(|turn| turn.message.as_ref().map_or_else(String::new, |m| m.content.clone())).collect()
}

fn chat_with_turns(app: &mut App, count: usize) -> String {
    let id = app.runtime.create_chat(None);
    for n in 0..count {
        add_user_turn(app, &id, &format!("message {n}"));
    }
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn reply_chat(app: &mut App, content: &str) -> String {
    let id = app.runtime.create_chat(None);
    add_model_turn(app, &id, content, "");
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn composer(app: &App) -> &str {
    app.composer.text()
}

fn fg_at(buffer: &Buffer, x: u16, y: u16) -> Color {
    buffer[(x, y)].fg
}

#[test]
fn editor_edits_by_key() {
    let mut editor = Editor::new("héllo");
    editor.handle_key(key(KeyCode::Backspace));
    editor.handle_key(key(KeyCode::Left));
    editor.handle_key(key(KeyCode::Left));
    editor.handle_key(key(KeyCode::Backspace));
    assert_eq!(editor.text(), "hll");
    editor.handle_key(key(KeyCode::End));
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    editor.handle_key(key(KeyCode::Char('!')));
    assert_eq!(editor.text(), "hll\n!");
    assert_eq!(editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)), None);
    assert_eq!(editor.text(), "hll\n!");
    editor.handle_key(key(KeyCode::Home));
    editor.handle_key(key(KeyCode::Up));
    assert_eq!(editor.cursor(), 0);
    assert_eq!(editor.take(), "hll\n!");
    assert_eq!(editor.text(), "");
    let masked = Editor::new("key").masked();
    assert_eq!(masked.row(0..masked.text().len(), true).to_string(), "••• ");
}

#[test]
fn field_values_parse_as_their_control_edits_them() {
    let number =
        |integer| Field::new(Target::Sampler("top_k"), Control::Number, json!(40)).integer(integer, None, None, None);
    assert_eq!(number(true).text(), "40");
    assert_eq!(number(true).parse(" 12 "), Ok(json!(12)));
    assert!(number(true).admits('-', 0, ""), "an integer no bound keeps from zero is signed");
    assert_eq!(number(true).parse(""), Ok(json!(null)));
    assert_eq!(number(true).parse("1.5"), Err("\"1.5\" is not a number.".to_owned()));
    assert_eq!(number(false).parse("1.5"), Ok(json!(1.5)));
    let list = Field::new(Target::GlobalBans, Control::BannedTokens, json!(["a", "b"]));
    assert_eq!(list.text(), "a\nb");
    assert_eq!(list.parse("a\n\n c \n"), Ok(json!(["a", "c"])));
    let order = Field::new(Target::Sampler("sampler_order"), Control::Orderable, json!([1, 0]));
    assert_eq!(order.parse("[0, 1]"), Ok(json!([0, 1])));
    assert!(order.parse("[0,").is_err());
    let secret = Field::new(Target::Connection("api_key"), Control::Secret, json!(null));
    assert_eq!(secret.text(), "");
    assert_eq!(secret.parse("k"), Ok(json!("k")));
}

#[test]
fn wrap_breaks_at_words_and_long_words() {
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
    assert_eq!(wrap("a  b", 10), ["a  b"]);
    assert_eq!(wrap(" b", 10), [" b"], "a line keeps the spaces it begins with");
    assert_eq!(wrap("a\n  b c", 4), ["a", "  b", "c"]);
    assert_eq!(wrap("   ", 2), ["  ", " "]);
    assert_eq!(wrap_ranges("one two\nthree", 4), [0..3, 4..7, 8..12, 12..13]);
}

#[test]
fn the_row_budget_is_gos_at_every_size() {
    let (mut app, _events) = start("row-budget");
    let buffer = draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!((layout.transcript, layout.body, layout.dock, layout.status_top()), (20, 1, 0, 23));
    assert_eq!(row(&buffer, 20), "─".repeat(80));
    assert_eq!(row(&buffer, 21), "❯");
    assert_eq!(row(&buffer, 22), "─".repeat(80));
    app.focus = Focus::Composer;
    for _ in 0..7 {
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    assert_eq!((app.layout.transcript, app.layout.body), (16, 5), "the composer grows into the transcript");
    draw(&mut app, 80, 12);
    assert_eq!((app.layout.transcript, app.layout.body), (5, 4), "and is capped short");
    let prompted = Layout::new(24, true, Some((2, 1)), false, 1, 0);
    assert_eq!(
        (prompted.transcript, prompted.activity, prompted.prompt, prompted.prompt_content, prompted.body),
        (15, 2, 3, 1, 1)
    );
    for (layout, prompt, prompt_content, dock, transcript) in [
        (Layout::new(20, false, Some((2, 30)), false, 1, 0), 8, 6, 0, 8),
        (Layout::new(12, true, Some((2, 30)), false, 1, 0), 2, 0, 0, 4),
        (Layout::new(24, false, None, false, 1, 4), 0, 0, 4, 16),
        (Layout::new(12, false, None, false, 1, 10), 0, 0, 3, 5),
    ] {
        assert_eq!(
            (layout.prompt, layout.prompt_content, layout.dock, layout.transcript),
            (prompt, prompt_content, dock, transcript)
        );
    }
}

#[test]
fn a_terminal_too_small_shows_the_notice_and_holds_keys() {
    let (mut app, _events) = start("resize");
    let buffer = draw(&mut app, 23, 12);
    let shown = rows(&buffer).join(" ");
    let words: Vec<&str> = shown.split_whitespace().collect();
    assert_eq!(words.join(" "), "Terminal too small: need at least 24 columns (have 23). Please resize.");
    let first = (0..12).find(|&y| !row(&buffer, y).is_empty()).unwrap();
    let x = (0..23).find(|&x| buffer[(x, first)].symbol() != " ").unwrap();
    assert_eq!(fg_at(&buffer, x, first), P.error);
    assert!(rows(&draw(&mut app, 30, 8)).join(" ").contains("need at least 12 rows (have 8)"));
    ctrl(&mut app, 's');
    assert!(app.boxes.is_empty(), "keys are held");
    draw(&mut app, 80, 24);
    ctrl(&mut app, 's');
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))));
}

#[test]
fn a_box_has_gos_border_padding_title_and_scrollbar() {
    let (mut app, _events) = start("box");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let accent = palette(ColorScheme::AshyoDark).border_accent;
    command(&mut app, "/keys");
    assert!(matches!(app.boxes.last(), Some(Surface::Keys(0))));
    let buffer = draw(&mut app, 80, 24);
    let (border, title, window) = box_areas(buffer.area);
    assert_eq!((border.x, border.y, border.width, border.height), (11, 3, 58, 18));
    assert_eq!((buffer[(11, 3)].symbol(), buffer[(68, 3)].symbol(), buffer[(11, 20)].symbol()), ("╭", "╮", "╰"));
    assert_eq!(fg_at(&buffer, 11, 3), accent);
    assert_eq!(buffer[(10, 10)].symbol(), " ", "a cell outside the border");
    assert_eq!(buffer[(12, 10)].symbol(), " ", "a cell of padding inside it");
    assert_eq!((title.x, title.y, window.y), (13, 4, 6));
    assert_eq!(cells(&buffer, 4, 11, 69), format!("│ Keys{}│", " ".repeat(51)), "the title is the box's name");
    assert!(buffer[(13, 4)].modifier.contains(Modifier::BOLD));
    assert_eq!(cells(&buffer, 5, 11, 69), format!("├{}┤", "─".repeat(56)), "a titlebar line under the title");
    assert!((11..69).all(|x| fg_at(&buffer, x, 5) == accent), "in the border's color");
    assert!(row(&buffer, 6).contains("enter"));
    let (content, below) = app.box_content();
    assert_eq!((content.bottom(), below.y, below.bottom()), (window.bottom() - 2, content.bottom(), window.bottom()));
    assert_eq!(
        [cells(&buffer, below.y, window.x, window.right()), cells(&buffer, below.y + 1, window.x, window.right())],
        ["─".repeat(54), format!("↑↓ scroll, esc: close{}", " ".repeat(33))],
        "a two-row footer: its rule and its keys"
    );
    assert_eq!((fg_at(&buffer, window.x, below.y), fg_at(&buffer, window.x, below.y + 1)), (P.border, P.muted));
    let bar = window.right() - 1;
    assert_eq!((buffer[(bar, window.y)].symbol(), fg_at(&buffer, bar, window.y)), ("█", P.accent));
    assert_eq!(
        (buffer[(bar, content.bottom() - 1)].symbol(), fg_at(&buffer, bar, content.bottom() - 1)),
        ("│", P.border)
    );
    click(&mut app, 1, 1);
    assert!(!app.boxes.is_empty(), "a click outside the box does nothing");
    type_text(&mut app, "q");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the box owns every key");
    let buffer = draw(&mut app, 200, 200);
    let (border, title, window) = box_areas(buffer.area);
    assert_eq!(cells(&buffer, title.y, border.x, border.right()).trim_end_matches(['│', ' ']), "│ Keys");
    let below = app.box_content().1;
    assert_eq!(cells(&buffer, below.y + 1, below.x, below.right()).trim_end(), "esc: close");
    assert_eq!(buffer[(window.right() - 1, window.y)].symbol(), " ", "no bar or scroll hint when it fits");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_wheel_scrolls_what_is_under_the_pointer() {
    let (mut app, _events) = start("wheel");
    for n in 0..20 {
        saved_chat(&app, &format!("Chat {n}"));
    }
    ctrl(&mut app, 's');
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 23);
    assert_eq!(
        (picker(&mut app).offset, picker(&mut app).cursor),
        (3, 3),
        "the picker scrolls, bringing its highlight"
    );
    press(&mut app, &[KeyCode::Esc]);
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    let bottom = app.transcript.top;
    assert!(app.transcript.pinned && bottom > 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    assert_eq!((app.transcript.top, app.transcript.pinned), (bottom - 3, false));
    draw(&mut app, 80, 24);
    assert_eq!(app.transcript.top, bottom - 3, "the window holds its place");
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 23);
    assert_eq!(app.transcript.top, bottom, "the status row scrolls the transcript");
    for n in 0..9 {
        type_text(&mut app, &format!("line {n}"));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    let (top, bottom) = (app.layout.composer_top(), app.transcript.top);
    assert_eq!(app.composer_offset, 5);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 2);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (app.composer_offset, app.transcript.top),
        (2, bottom),
        "the composer's window moves, the transcript stays"
    );
    assert_eq!((buffer[(79, top + 1)].symbol(), buffer[(79, top + 3)].symbol()), ("│", "█"), "the composer's bar");
    ctrl(&mut app, 'a');
    type_text(&mut app, "/");
    draw(&mut app, 80, 12);
    assert_eq!(app.layout.dock, 3);
    let dock_top = app.layout.dock_top();
    mouse(&mut app, MouseEventKind::ScrollDown, 5, dock_top);
    let open = app.dock.as_ref().unwrap();
    assert_eq!((open.offset, open.cursor), (3, 3), "the dock scrolls, bringing the highlight");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/keys");
    mouse(&mut app, MouseEventKind::ScrollDown, 0, 0);
    assert!(matches!(app.boxes.last(), Some(Surface::Keys(3))), "a box scrolls wherever the pointer is");
}

#[test]
fn focus_moves_by_chord_and_by_click() {
    let (mut app, _events) = start("focus");
    chat_with_turns(&mut app, 2);
    assert_eq!(app.focus, Focus::Composer);
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.composer_top();
    assert_eq!((buffer[(0, top + 1)].symbol(), fg_at(&buffer, 0, top + 1)), ("❯", P.accent), "the focused prompt");
    assert!((0..top).all(|y| buffer[(0, y)].symbol() != "┃"));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Composer, "nothing past the bottom");
    to_transcript(&mut app);
    to_transcript(&mut app);
    assert_eq!(app.focus, Focus::Transcript, "nothing past the top");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, 0, top + 1), P.muted, "the prompt off focus");
    assert_eq!((0..top).filter(|&y| buffer[(0, y)].symbol() == "┃").count(), 2, "the selected message's rows marked");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((app.focus, app.menu.is_some()), (Focus::Transcript, true), "tab opens the menu, taking no focus");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((app.focus, app.menu.is_some()), (Focus::Transcript, false), "ctrl+down never lands on it");
    for (x, y, focus, why) in [
        (10, top + 1, Focus::Composer, "the composer"),
        (10, 2, Focus::Transcript, "the transcript"),
        (10, 23, Focus::Transcript, "the status row focuses nothing"),
    ] {
        click(&mut app, x, y);
        assert_eq!(app.focus, focus, "{why}");
    }
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert_eq!(app.focus, Focus::Prompt);
    draw(&mut app, 80, 24);
    let (composer_y, prompt_y) = (app.layout.composer_top() + 1, app.layout.prompt_top() + 1);
    click(&mut app, 10, composer_y);
    assert_eq!(app.focus, Focus::Composer);
    click(&mut app, 10, prompt_y);
    assert_eq!(app.focus, Focus::Prompt);
}

#[test]
fn the_composer_edits_undoes_and_redoes_as_gos() {
    let (mut app, _events) = start("composer-keys");
    app.focus = Focus::Composer;
    type_text(&mut app, "  hi");
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(row(&buffer, app.layout.composer_top() + 1), "❯   hi", "the spaces a line begins with are drawn");
    replace(&mut app, "hello there world");
    for (code, modifiers, text, cursor) in [
        (KeyCode::Left, KeyModifiers::CONTROL, "hello there world", 12),
        (KeyCode::Backspace, KeyModifiers::CONTROL, "hello world", 6),
        (KeyCode::Home, KeyModifiers::NONE, "hello world", 0),
        (KeyCode::Delete, KeyModifiers::CONTROL, " world", 0),
        (KeyCode::End, KeyModifiers::NONE, " world", 6),
    ] {
        chord(&mut app, code, modifiers);
        assert_eq!((composer(&app), app.composer.editor.cursor()), (text, cursor), "{code:?} {modifiers:?}");
    }
    ctrl(&mut app, 'a');
    assert_eq!(app.composer.editor.selected_text(), Some(" world"));
    press(&mut app, &[KeyCode::End]);
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.composer.editor.selected_text(), Some("world"));
    for (code, modifiers) in [
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        press(&mut app, &[KeyCode::End]);
        chord(&mut app, code, modifiers);
    }
    assert_eq!(composer(&app), " world\n\n\n", "three ways to break a line");

    let (mut app, _events) = start("composer-undo");
    app.focus = Focus::Composer;
    type_text(&mut app, "hello world");
    for (c, text, why) in [
        ('u', "hello ", "a word a step"),
        ('u', "", ""),
        ('u', "", "nothing left to undo"),
        ('r', "hello ", ""),
        ('r', "hello world", ""),
        ('r', "hello world", "nothing left to redo"),
    ] {
        ctrl(&mut app, c);
        assert_eq!(composer(&app), text, "{why}");
    }
    ctrl(&mut app, 'u');
    type_text(&mut app, "there");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "hello there", "an edit after an undo drops the redo");
    replace(&mut app, "abc");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "abc", "a run of deletions is one step");
    app.handle_input(Event::Paste("def".to_owned()));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "abc", "a paste is one step");
    press(&mut app, &[KeyCode::Left]);
    type_text(&mut app, "X");
    ctrl(&mut app, 'u');
    assert_eq!((composer(&app), app.composer.editor.cursor()), ("abc", 2), "the cursor goes back too");
    replace(&mut app, "/settings/sub/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), "/settings/", "a word delete stops at the slash");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(composer(&app), "/");
}

#[test]
fn a_drag_selection_copies_unwrapped_and_a_click_clears_it() {
    let (mut app, _events) = start("selection");
    let id = app.runtime.create_chat(None);
    let said = "The quick brown fox jumps over the lazy dog and keeps running far away";
    add_user_turn(&app, &id, said);
    app.perform(Action::OpenChat(id));
    let buffer = draw(&mut app, 40, 20);
    let first = row_of(&buffer, "The quick");
    assert_eq!(row(&buffer, first), "     The quick brown fox jumps over");
    assert_eq!(row(&buffer, first + 2), "     far away");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 9, first);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 31, first + 2);
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(buffer[(9, first)].bg, P.selection, "the band shows under the drag before the release");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 31, first + 2);
    assert!(app.selection.on);
    let copied = app.selected_text().unwrap();
    assert_eq!(copied, &said["The ".len()..], "unwrapped");
    let buffer = draw(&mut app, 40, 20);
    assert!(
        buffer[(9, first)].bg == P.selection && buffer[(8, first)].bg != P.selection,
        "the band starts at the drag"
    );
    ctrl(&mut app, 'c');
    assert_eq!(app.output, [clipboard::copy(&copied)]);
    assert!(!app.selection.on && !app.quit);
    drag(&mut app, (9, first), (14, first));
    assert_eq!(app.selected_text().as_deref(), Some("quick "));
    click(&mut app, 3, first);
    assert!(!app.selection.on, "a click takes it down and selects nothing");
    assert_eq!(app.focus, Focus::Transcript);
    draw(&mut app, 40, 20);
    let y = app.layout.composer_top() + 1;
    click(&mut app, 3, y);
    type_text(&mut app, "cut this out");
    drag(&mut app, (5, y), (10, y));
    assert_eq!(app.composer.editor.selected_text(), Some(" this"));
    ctrl(&mut app, 'x');
    assert_eq!((composer(&app), app.output.last()), ("cut out", Some(&clipboard::copy(" this"))));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "cut this out", "a cut is a step");
}

#[test]
fn the_dock_lists_narrows_completes_runs_and_closes() {
    let (mut app, _events) = start("dock");
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    let names = |app: &App| -> Vec<String> {
        let dock = app.dock.as_ref().unwrap();
        dock.rows.iter().map(|row| row.value.clone()).collect()
    };
    assert_eq!(
        names(&app),
        [
            "/chat",
            "/close",
            "/delete",
            "/inspector",
            "/keys",
            "/library",
            "/model",
            "/new",
            "/quit",
            "/rename",
            "/settings",
            "/tree"
        ]
    );
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(app.layout.dock, 10);
    assert_eq!(text_row(&buffer, top), "❯ chat       Open a chat, or start a temporary one");
    assert_eq!(text_row(&buffer, top + 3), "  inspector  Inspector: off");
    assert_eq!(
        (buffer[(0, top)].fg, buffer[(10, top)].bg, fg_at(&buffer, 13, top + 1)),
        (P.accent, P.selected_bg, P.muted),
        "the highlight's chevron and band, and a row's description muted"
    );
    assert_eq!(row(&buffer, app.layout.composer_top() + 1), "❯ /");
    press(&mut app, &[KeyCode::Down; 13]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 11, "the highlight stops at the end");
    type_text(&mut app, "s");
    assert_eq!(names(&app), ["/settings"], "typing narrows");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((composer(&app), names(&app)), ("/settings", vec!["/settings".to_owned()]), "tab completes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/settings", "esc closes and keeps the text");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(names(&app), ["/settings"], "an edit derives the dock again");
    replace(&mut app, "/k");
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Keys(0))) && composer(&app).is_empty(), "enter runs the command");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "/nope");
    assert!(app.dock.is_none());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /nope"));
    type_text(&mut app, "hello /k");
    assert!(app.dock.is_none(), "a command starts the message");
    replace(&mut app, "/chat ");
    assert_eq!(names(&app), ["temp"], "an argument's values");
    assert!(app.dock.as_ref().unwrap().untouched());
    assert_eq!(row(&draw(&mut app, 80, 24), app.layout.dock_top()), "❯ temp");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        matches!(app.boxes.last(), Some(Surface::Picker(_))),
        "enter on the values untouched sends the command as typed"
    );
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "/chat T");
    assert_eq!(names(&app), ["temp"], "narrowed ignoring case");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "/chat temp");
    for (typed, why) in [("/chat x", "no value matches"), ("/rename ", "free text offers nothing")] {
        replace(&mut app, typed);
        assert!(app.dock.is_none(), "{why}");
    }
    replace(&mut app, "/chat te");
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).view.temporary, "enter takes the value and sends");
}

#[test]
fn a_commands_argument_hint_follows_its_name() {
    let table = [SlashCommand {
        name: "/rename",
        argument: Some("[<title>]"),
        kind: ArgumentKind::Text,
        description: "Rename the chat",
    }];
    assert_eq!(argument_hint(&table, "/rename ").as_deref(), Some("<title>"));
    assert_eq!(argument_hint(&table, "  /rename ").as_deref(), Some("<title>"));
    assert_eq!(argument_hint(&table, "/rename"), None);
    assert_eq!(argument_hint(&table, "/rename x"), None);
    assert_eq!(argument_hint(COMMANDS, "/keys "), None);
}

#[test]
fn the_key_help_lists_every_binding_and_every_command() {
    let (mut app, _events) = start("keys");
    let shown = |app: &mut App| -> String {
        command(app, "/keys");
        let mut shown = Vec::new();
        for _ in 0..40 {
            shown.extend(box_at(app, 200, 40).1);
            press(app, &[KeyCode::PageDown]);
        }
        press(app, &[KeyCode::Esc]);
        shown.join("\n")
    };
    let text = shown(&mut app);
    for command in COMMANDS {
        assert!(text.contains(command.name), "{} not listed", command.name);
        assert!(text.contains(command.description), "{}:\n{text}", command.description);
    }
    for (keys, _) in keyshelp::entries(true, false) {
        assert!(text.contains(&keys), "{keys:?} not listed:\n{text}");
    }
    let entries = keyshelp::entries(true, false);
    let row = |keys: &str| entries.iter().find(|(k, _)| k == keys).map(|(_, d)| d.clone()).unwrap_or_default();
    assert_eq!(
        row("tab (picker open)"),
        "open the highlighted chat's actions in a menu at its row: details and delete; delete asks first"
    );
    assert_eq!(
        row("tab (settings open)"),
        "open the highlighted row's actions in a menu at the row: a preset's save, save as, rename, and delete, the samplers' reset all and neutralize, a changed value's reset, a model provider's removal; save as and rename ask for the name in the menu's place, delete asks first"
    );
    assert_eq!(
        row("tab (library open)"),
        "open the item row's actions in a menu at the row: new, import card on the characters, rename, and delete, and a model provider's removal on its field; new and rename ask for the name and import card for the card's path in the menu's place, delete asks first"
    );
    assert_eq!(
        row("tab / enter / esc (unsaved changes)"),
        "switching a preset holding unsaved changes asks first in a menu at the row: discard and switch, save then switch, and cancel"
    );
    assert_eq!(
        row("pageup / pagedown"),
        "scroll by a page: the completion dock, the focused settings or library list, the prompt inspector or prompt itemization box, the composer once it holds more rows than it shows, or the focused pane"
    );
    assert!(row("enter (settings open)").contains("not yet listed; the connection's Test row runs the test; any"));
    assert_eq!(
        row("up / down (editing a number)"),
        "step the number by its step size, within its limits; enter saves, esc puts it back"
    );
    assert_eq!(
        row("tab (transcript focused)"),
        "open the marked message's actions in a menu at its header: enable or disable, delete, move up or down, edit, edit reasoning, itemization, and on the last reply delete swipe and continue"
    );
    assert_eq!(row("up / down (menu open)"), "move the highlight between the menu's items");
    assert_eq!(
        row("esc"),
        "close the search, take down a selection, dismiss a refused command's message, dismiss the completion dock, close a box, leave the selecting of messages, otherwise stop the generation, or with nothing to stop and an empty composer open the turn tree"
    );
    assert_eq!(row("ctrl+a (prompt as sent)"), "select the whole prompt as sent");
    assert_eq!(
        row("mouse drag"),
        "select text on the transcript or the composer, or the prompt as sent in the itemization box; a click takes a selection down"
    );
    assert_eq!(
        row("ctrl+c (selection)"),
        "copy the selection, the way it was said rather than the way it wrapped, and take it down; not a press of the quit pair; the prompt as sent is copied exactly, whitespace and all"
    );
    let at = |keys: &str| entries.iter().position(|(k, _)| k == keys);
    assert_eq!(
        row("tab / shift+tab (prompt itemization)"),
        "the next / previous view: overview, breakdown, prompt as sent; up / down and enter move through and open the breakdown's items"
    );
    assert_eq!(at("ctrl+a (prompt as sent)"), at("tab / shift+tab (prompt itemization)").map(|at| at + 1));
    assert_eq!(at("up / down (editing a number)"), at("enter (settings open)").map(|at| at + 1));
    assert_eq!(
        row("tab / enter / esc (menu open)"),
        "highlight the next item / choose the highlighted one / go back: from a question to its menu, from a menu to what opened it; a delete asks first, keep or delete"
    );
    for (keys, description) in [
        (
            "enter (tree open)",
            "make the highlighted turn the last of the active branch, so the next message branches from it; on the chat row, start the chat over with the character's greetings",
        ),
        (
            "typing (tree open)",
            "narrow the turn tree to the turns whose text or label says it; backspace widens, esc clears",
        ),
        (
            "ctrl+l (tree open)",
            "label the highlighted turn, so it is found again by name, in a popup holding its label; enter saves it, an empty label clears it, esc cancels",
        ),
        (
            "ctrl+f (tree open)",
            "fork the path through the highlighted turn into a chat of its own and carry on in it; the original is left where it was",
        ),
        ("home / end (tree open)", "move the turn tree's highlight to its first / last row"),
        (
            "tab / shift+tab (tree open)",
            "switch the turn tree between all and the active branch; the chat remembers which",
        ),
        (
            "left / right (tree open)",
            "on a ▶ / ▼ row, show / hide the branches that split there; nothing on other rows",
        ),
    ] {
        assert_eq!(row(keys), description, "{keys}");
    }
    assert!(!text.contains("Inspector: on"));
    new_chat(&mut app);
    command(&mut app, "/inspector");
    let text = shown(&mut app);
    assert!(
        text.lines().any(|row| row.contains("/inspector") && row.contains("Inspector: on")),
        "the help reads the inspector's state"
    );
    assert_eq!(keyshelp::entries(false, false).len(), keyshelp::entries(true, false).len());
    assert!(keyshelp::entries(false, false)[1].1.contains("does not distinguish"));
    assert!(!keyshelp::entries(true, false)[1].1.contains("does not distinguish"));
    assert_eq!(keyshelp::lines(30, true, false)[..2], ["enter", "  send composer message"]);
}

#[test]
fn ctrl_c_twice_quits_asks_while_streaming_or_copies_text() {
    let (mut app, _events) = start("quit-pair");
    ctrl(&mut app, 'c');
    assert!(!app.quit, "a single press does nothing");
    advance(600);
    ctrl(&mut app, 'c');
    assert!(!app.quit, "a press outside the window arms it again");
    advance(400);
    ctrl(&mut app, 'c');
    assert!(app.quit);

    let (mut app, _events) = start("quit-prompt");
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit && app.focus == Focus::Prompt);
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.prompt_top();
    assert_eq!(row(&buffer, top), "─".repeat(80));
    assert_eq!(row(&buffer, top + 1), QUIT_QUESTION);
    assert_eq!(row(&buffer, top + 2), "  y: quit   n / esc: keep working");
    press(&mut app, &[KeyCode::Enter, KeyCode::Char('Y'), KeyCode::Char('x')]);
    ctrl(&mut app, 'c');
    assert!(!app.quit && app.quit_prompt.is_some(), "the prompt owns every key");
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(app.quit_prompt.is_none() && app.focus == Focus::Composer, "n keeps working, focus goes back");
    assert!(app.live().is_some(), "the generation keeps running");
    command(&mut app, "/quit");
    assert!(app.quit_prompt.is_some());
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.quit_prompt.is_none());
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    press(&mut app, &[KeyCode::Char('y')]);
    assert!(app.quit);

    let (mut app, _events) = start("quit-copy");
    app.focus = Focus::Composer;
    type_text(&mut app, "copy me");
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'c');
    assert_eq!(app.output, [clipboard::copy("copy me")]);
    assert!(app.composer.editor.selection().is_none());
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the copy is no press of the pair");
    command(&mut app, "/quit");
    assert!(app.quit);
}

#[test]
fn esc_closes_one_thing_a_press_in_order() {
    let (mut app, _events) = start("esc");
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/keys");
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    assert!(app.dock.is_some() && app.composer.editor.selection().is_some());
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.composer.editor.selection().is_none() && app.dock.is_some(), "a selection first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/keys", "then the dock");
    press(&mut app, &[KeyCode::Enter]);
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then a box");
    assert_eq!(take_report(&mut app), None);
    press(&mut app, &[KeyCode::Esc]);
    assert_refused(&mut app, "then the generation, which the runtime refuses to stop");
    shown_chat_mut(&mut app).live = None;
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        matches!(app.boxes.last(), Some(Surface::Tree(_))),
        "nothing to close or stop and an empty composer: the turn tree"
    );
    advance(100);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    type_text(&mut app, "draft");
    press(&mut app, &[KeyCode::Esc]);
    advance(600);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "draft", "a second press outside the window");
    advance(300);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "", "two presses within the window clear it");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "draft", "the clear is a step");
}

#[test]
fn the_status_line_reads_the_chat_model_and_context() {
    let (mut app, _events) = start("status");
    let id = new_chat(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 23), fg_at(&buffer, 0, 23)), ("User / Assistant".to_owned(), P.user));
    let connection = json!({"model": "z-ai/glm-4.6", "context_size": 8192}).as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    shown_chat_mut(&mut app).view.name = Some("Picnic".to_owned());
    app.refresh();
    assert_eq!(shown_chat(&app).status.usage, Some(ContextUsage { used: None, size: Some(8192) }));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "Picnic · openrouter/z-ai/glm-4.6", "no gauge until both exist");
    assert_eq!(fg_at(&buffer, 9, 23), P.accent, "the model in the accent");
    shown_chat_mut(&mut app).status.usage = Some(ContextUsage { used: Some(3100), size: Some(8192) });
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    assert!(
        line.starts_with("Picnic · openrouter/z-ai/glm-4.6  ") && line.ends_with("  3.1k / 8.2k (37%)"),
        "{line:?}"
    );
    assert_eq!(line.chars().count(), 80);
    assert_eq!(fg_at(&buffer, column_of(&line, "█"), 23), P.success);
    assert_eq!(buffer[(column_of(&line, "░"), 23)].bg, P.selected_bg);
    assert_eq!(line.chars().filter(|c| "█▏▎▍▌▋▊▉░".contains(*c)).count(), 24, "the bar takes at most 24 cells");
    assert_eq!(
        row(&draw(&mut app, 24, 24), 23),
        "Picnic",
        "the gauge goes first, then the left's pieces from the right"
    );
    shown_chat_mut(&mut app).status.usage = Some(ContextUsage { used: Some(7000), size: Some(8192) });
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, 23), "█"), 23), P.error, "the bar reddens near the limit");
    command(&mut app, "/chat temp");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "User / Assistant (temp)");
    assert_eq!(
        (fg_at(&buffer, 15, 23), fg_at(&buffer, 18, 23)),
        (P.user, P.text),
        "the annotation in the line's own style"
    );
    command(&mut app, "/close");
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Picnic · openrouter/z-ai/glm-4.6", "the chat shown before");
}

#[test]
fn the_status_line_shows_inspect_while_the_inspector_is_on() {
    let (mut app, _events) = start("status-inspect");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let id = new_chat(&mut app);
    let connection = json!({"model": "z-ai/glm-4.6"}).as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    shown_chat_mut(&mut app).view.name = Some("Picnic".to_owned());
    app.refresh();
    command(&mut app, "/inspector");
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    assert_eq!(line, "Picnic · openrouter/z-ai/glm-4.6 · inspect");
    assert_eq!(fg_at(&buffer, column_of(&line, "inspect"), 23), palette(ColorScheme::AshyoDark).warning);
    assert_eq!(row(&draw(&mut app, 30, 24), 23), "Picnic · inspect", "the model goes first");
    command(&mut app, "/inspector");
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Picnic · openrouter/z-ai/glm-4.6");
}

#[test]
fn failures_show_in_the_transcript_or_else_the_status_row() {
    let (mut app, _events) = start("reports");
    draw(&mut app, 80, 24);
    ctrl(&mut app, 'p');
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (row(&buffer, 23), fg_at(&buffer, 1, 23)),
        (format!(" {NO_CHAT}"), P.error),
        "a refusal, as every refusal is shown"
    );
    press(&mut app, &[KeyCode::End]);
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "", "until the next action");
    new_chat(&mut app);
    assert_shows(&mut app, "No messages yet.");
    type_text(&mut app, "Hello there");
    assert_shows(&mut app, "❯ Hello there");
    press(&mut app, &[KeyCode::Enter]);
    let buffer = draw(&mut app, 80, 24);
    let at = (0..24)
        .find(|&y| row(&buffer, y).starts_with("  error: "))
        .unwrap_or_else(|| panic!("no failure row:\n{}", rows(&buffer).join("\n")));
    assert_eq!(fg_at(&buffer, 2, at), P.error);
    assert_eq!(row(&buffer, 23), "User / Assistant", "not on the status row");
    assert_eq!(composer(&app), "Hello there", "a refused send keeps its text");
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    let refused =
        ashyo::transport::Error::EndpointRefused { label: "KoboldCPP".to_owned(), cause: None, message: None };
    let text = refused.to_string();
    app.handle_event(StreamEvent::Failed { chat_id: shown_chat(&app).id.clone(), error: Error::Transport(refused) });
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1", "a network failure is no refusal by the editor");
    let buffer = draw(&mut app, 200, 24);
    let status = row(&buffer, 23);
    assert!(status.ends_with(&format!(" {text}")), "{status:?}");
    assert_eq!(fg_at(&buffer, column_of(&status, &text), 23), P.error);
    assert_eq!(failure(&mut app), Some(text), "with a box up, on the status row");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(shown_chat(&app).notes.len(), 1, "and not in the transcript");
}

#[test]
fn the_clipboard_pastes_from_the_tool_or_the_terminal() {
    let (mut app, _events) = start("paste");
    to_transcript(&mut app);
    app.read_clipboard = Box::new(|| Ok("from the tool".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!((composer(&app), app.focus), ("from the tool", Focus::Composer));
    clear(&mut app);
    app.handle_input(Event::Paste("one\rtwo\r\nthree".to_owned()));
    assert_eq!(composer(&app), "one\ntwo\nthree", "the terminal's CR line feeds are line breaks");
    clear(&mut app);
    app.read_clipboard = Box::new(|| Ok("from the tool".to_owned()));
    to_transcript(&mut app);
    ctrl(&mut app, 'v');
    app.read_clipboard = Box::new(|| Err("none".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(app.output, [clipboard::QUERY]);
    chord(&mut app, KeyCode::Char(']'), KeyModifiers::ALT);
    let reply = clipboard::copy(", and the terminal");
    let reply = reply.trim_start_matches("\x1b]").trim_end_matches('\x07');
    for c in reply.chars() {
        let modifiers = if c.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
        chord(&mut app, KeyCode::Char(c), modifiers);
    }
    ctrl(&mut app, 'g');
    assert_eq!(composer(&app), "from the tool, and the terminal");
    assert_eq!(clipboard::answer("52;c;"), Some(String::new()));
    assert_eq!(clipboard::answer("51;c;aGk="), None);
    new_chat(&mut app);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    app.handle_input(Event::Paste("tea".to_owned()));
    app.read_clipboard = Box::new(|| Ok(" pot".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(app.search.as_ref().unwrap().text(), "tea pot", "the search prompt takes the paste");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    run_act(&mut app, "Import card");
    app.handle_input(Event::Paste("my\ncard".to_owned()));
    app.read_clipboard = Box::new(|| Ok(".png".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(field_text(&app).as_deref(), Some("my card.png"), "the name field takes the paste, a newline a space");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc, KeyCode::Esc]);
    command(&mut app, "/keys");
    app.handle_input(Event::Paste("lost".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(!composer(&app).contains("lost"), "nothing lands while a box is up");
}

#[test]
fn the_mouse_is_taken_and_released_even_on_a_panic() {
    let mut out = Vec::new();
    terminal::enter(&mut out, false).unwrap();
    let entered = String::from_utf8(out).unwrap();
    assert!(entered.contains(terminal::MOUSE_ON) && entered.contains("\x1b[?1049h") && entered.contains("\x1b[?2004h"));
    let mut out = Vec::new();
    terminal::leave(&mut out, true).unwrap();
    let left = String::from_utf8(out).unwrap();
    assert!(left.contains(terminal::MOUSE_OFF) && left.contains("\x1b[?1049l") && left.contains("\x1b[<1u"));
    let released = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::new(Mutex::new(false));
    let _hook = crate::PANIC_HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let original = panic::take_hook();
    panic::set_hook(terminal::release_on_panic(
        {
            let released = Arc::clone(&released);
            move || terminal::leave(&mut *released.lock().unwrap(), false).unwrap()
        },
        {
            let reported = Arc::clone(&reported);
            let released = Arc::clone(&released);
            Box::new(move |_| {
                assert!(!released.lock().unwrap().is_empty(), "released before the report");
                *reported.lock().unwrap() = true;
            })
        },
    ));
    let panicked = std::thread::spawn(|| panic!("the interface panicked on purpose")).join();
    panic::set_hook(original);
    assert!(panicked.is_err());
    assert!(String::from_utf8(released.lock().unwrap().clone()).unwrap().contains(terminal::MOUSE_OFF));
    assert!(*reported.lock().unwrap());
}

#[test]
fn a_generation_shows_its_activity_and_deltas_until_it_ends() {
    let (mut app, events) = start("streaming");
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let buffer = draw(&mut app, 80, 24);
    let activity = app.layout.transcript + 1;
    assert_eq!(app.layout.activity, 2);
    assert_eq!(row(&buffer, activity), "⠋ Generating… 0s");
    assert_eq!(
        (fg_at(&buffer, 0, activity), fg_at(&buffer, 2, activity)),
        (P.accent, P.muted),
        "the spinner in the accent, its words muted"
    );
    assert_shows(&mut app, "#1 Assistant");
    assert_hides(&mut app, "Waiting");
    for (millis, label, time) in [
        (3000, "  Waiting for model... (3s)", "3s"),
        (5000, "  Still waiting for first response... (8s)", "8s"),
        (22_000, "  Provider is taking unusually long... (30s)", "30s"),
    ] {
        advance(millis);
        let activity = row(&draw(&mut app, 80, 24), app.layout.transcript + 1);
        assert!(activity.ends_with(&format!("Generating… {time}")), "{activity}");
        assert_shows(&mut app, label);
    }
    let reply = add_model_turn(&app, &id, "", "");
    events.send(turn_event!(Start, &id, reply.clone())).unwrap();
    for content in ["Once upon", " a time"] {
        events.send(delta(&id, &reply.id, content)).unwrap();
    }
    app.drain_events();
    assert_hides(&mut app, "Provider is taking");
    assert_shows(&mut app, "  Once upon a time");
    advance(35_000);
    let activity = row(&draw(&mut app, 80, 24), app.layout.transcript + 1);
    assert!(activity.ends_with(" Generating… 1m 05s"), "{activity}");
    press(&mut app, &[KeyCode::Esc]);
    assert_refused(&mut app, "esc asks the runtime to stop, which refuses since nothing streams there");
    app.show(Report::Failure("Busy.".to_owned()));
    events.send(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired }).unwrap();
    app.drain_events();
    assert!(app.live().is_none());
    assert_eq!(failure(&mut app).as_deref(), Some("API key is required."), "the failure is reported");
    assert_hides(&mut app, "Once upon a time");
    assert_hides(&mut app, "Generating");
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Discarded, &id, None));
    assert!(app.live().is_none());
    assert_shows(&mut app, "No messages yet.");
    set_live(&mut app, Generate::Send("Again.".to_owned()));
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "Again.")));
    let buffer = draw(&mut app, 80, 24);
    assert!(row_of(&buffer, "  error: Busy.") < row_of(&buffer, "  Again."), "a failed reply's note stays put");
}

#[test]
fn a_sent_reply_is_patched_in_from_its_events_alone() {
    let (mut app, events) = start("send-events");
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    let sent = add_user_turn(&app, &id, "Hi.");
    events.send(turn_event!(Append, &id, sent.clone())).unwrap();
    app.drain_events();
    assert_eq!(transcript(&app), ["Hi."]);
    add_user_turn(&app, &id, "Unseen.");
    app.refresh();
    assert_hides(&mut app, "Unseen.");
    let mut reply = add_model_turn(&app, &id, "", "");
    let mut start = reply.clone();
    start.index = 1;
    app.handle_event(turn_event!(Start, &id, start));
    for content in ["Once upon", " a time."] {
        app.handle_event(delta(&id, &reply.id, content));
    }
    assert_shows(&mut app, "#2 Assistant");
    assert_shows(&mut app, "  Once upon a time.");
    assert_eq!(transcript(&app), ["Hi."]);
    app.show(Report::Failure("Busy.".to_owned()));
    let under = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        let reply = row_of(&buffer, "  Once upon a time.");
        let error = row_of(&buffer, "  error: Busy.");
        assert!(row_of(&buffer, "  Hi.") < reply && reply < error);
        rows(&buffer)[error as usize - 1..][..2].to_vec()
    };
    let streaming = under(&mut app);
    assert_eq!(streaming, ["", "  error: Busy."], "a failure while a reply streams is drawn after it");
    reply.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(turn_event!(Finished, &id, reply));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Hi.", "Once upon a time."]);
    assert_eq!(under(&mut app), streaming, "and stays after the reply kept");
    assert_eq!(shown_chat(&app).view.turns[1].index, 1);
    assert_hides(&mut app, "Unseen.");
}

#[test]
fn a_swipe_previews_until_its_outcome_turn_takes_its_place() {
    let (mut app, _events) = start("swipe-events");
    let id = chat_with_greetings(&mut app);
    let greetings = shown_chat(&app).view.turns[0].clone();
    let mut preview = greetings.clone();
    preview.message_count = 3;
    preview.active_message = Some(2);
    preview.message.as_mut().unwrap().content = String::new();
    set_live(&mut app, Generate::Swipe(greetings.id.clone()));
    assert_shows(&mut app, "‹ 3/3 ›");
    app.handle_event(turn_event!(Start, &id, preview.clone()));
    app.handle_event(delta(&id, &greetings.id, "Howdy."));
    assert_shows(&mut app, "  Howdy.");
    assert_shows(&mut app, "‹ 3/3 ›");
    assert_eq!(transcript(&app), ["Hi."]);
    app.handle_event(turn_event!(Discarded, &id, Some(greetings.clone())));
    assert!(app.live().is_none());
    assert_shows(&mut app, "‹ 1/2 ›");
    assert_hides(&mut app, "Howdy.");
    set_live(&mut app, Generate::Swipe(greetings.id.clone()));
    app.handle_event(turn_event!(Start, &id, preview.clone()));
    app.handle_event(delta(&id, &greetings.id, "Howdy."));
    let mut kept = preview;
    kept.message.as_mut().unwrap().content = "Howdy.".to_owned();
    app.handle_event(turn_event!(Stopped, &id, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Howdy."]);
    assert_shows(&mut app, "‹ 3/3 ›");
}

#[test]
fn a_continue_appends_its_deltas_to_the_shown_message() {
    let (mut app, _events) = start("continue-events");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Go on.");
    let continued = add_model_turn(&app, &id, "  It was late.  ", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    set_live(&mut app, Generate::Continue(continued.id.clone()));
    let mut start = continued.clone();
    start.message.as_mut().unwrap().content = "It was late.".to_owned();
    app.handle_event(turn_event!(Start, &id, start));
    for content in [" The dawn", " lingered."] {
        app.handle_event(delta(&id, &continued.id, content));
    }
    assert_eq!(transcript(&app), ["Go on.", "It was late. The dawn lingered."]);
    let model = shown_chat(&app).view.turns[1].message.clone().unwrap();
    assert_eq!(model.model.unwrap().content_duration, 0.5);
    assert_shows(&mut app, "  It was late. The dawn lingered.");
}

fn mark(app: &mut App, index: usize) {
    shown_chat_mut(app).set_mark(index);
}

fn popup(app: &App) -> Option<&Popup> {
    match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.popup(),
        Some(Surface::Library(library)) => library.popup(),
        Some(Surface::Picker(picker)) => picker.popup(),
        Some(Surface::Tree(tree)) => tree.popup(),
        _ => app.menu.as_ref().map(|menu| &menu.popup),
    }
}

fn highlighted(app: &App) -> Option<String> {
    popup(app).and_then(|popup| popup.items.get(popup.cursor).cloned())
}

fn offered(app: &mut App) -> Vec<String> {
    app.focus = Focus::Transcript;
    press(app, &[KeyCode::Tab]);
    let items = popup(app).map(|popup| popup.items.clone()).unwrap_or_default();
    press(app, &[KeyCode::Esc]);
    items
}

fn act(app: &mut App, label: &str) {
    app.focus = Focus::Transcript;
    press(app, &[KeyCode::Tab]);
    for _ in 0..12 {
        if highlighted(app).as_deref() == Some(label) {
            break;
        }
        press(app, &[KeyCode::Tab]);
    }
    assert_eq!(highlighted(app).as_deref(), Some(label), "{label} is offered");
    press(app, &[KeyCode::Enter]);
}

fn connect(app: &mut App, id: &str) {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let patch = settings_patch!(
        connection_preset: Some(Some("Local".to_owned())),
        connection_overrides: Map::from_iter([("port".to_owned(), json!(port))]),
    );
    app.runtime.update_chat_settings(id, &patch).unwrap();
    app.refresh();
}

#[test]
fn the_mark_jumps_between_messages_and_the_window_follows() {
    let (mut app, _events) = start("mark");
    chat_with_turns(&mut app, 30);
    let buffer = draw(&mut app, 80, 24);
    assert!((0..app.layout.transcript).all(|y| buffer[(0, y)].symbol() != "┃"), "no mark without focus");
    to_transcript(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let newest = usize::from(row_of(&buffer, "message 29"));
    for y in [newest - 1, newest] {
        assert_eq!(
            (buffer[(0, y as u16)].symbol(), fg_at(&buffer, 0, y as u16)),
            ("┃", P.accent),
            "the mark on the card's rows"
        );
    }
    assert_eq!(text_row(&buffer, newest as u16 - 2), "", "a blank between cards");
    assert_eq!(shown_chat(&app).marked(), Some(29));
    let blocks = &app.transcript.blocks;
    let starts: Vec<usize> = (0..blocks.len()).map(|at| blocks.start(at)).collect();
    let last = blocks.total() - usize::from(app.layout.transcript);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!((shown_chat(&app).marked(), app.transcript.top), (Some(28), starts[28].min(last)));
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).mark, None, "the newest is followed");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(
        (app.focus, shown_chat(&app).marked(), app.transcript.top),
        (Focus::Composer, Some(0), 0),
        "from any focus"
    );
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!((shown_chat(&app).marked(), app.transcript.top), (Some(2), starts[2]), "its first row at the top");
    assert!(row(&draw(&mut app, 80, 24), 0).contains("#3 User"));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    type_text(&mut app, "ab");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert!(shown_chat(&app).marked() == Some(2) && app.composer.editor.selection().is_some(), "the composer's");
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    for (code, pinned) in [(KeyCode::Char('G'), true), (KeyCode::Char('g'), false)] {
        press(&mut app, &[code]);
        draw(&mut app, 80, 24);
        assert_eq!(
            (app.transcript.pinned, app.transcript.top == 0, shown_chat(&app).marked()),
            (pinned, !pinned, Some(2)),
            "{code:?} scrolls only"
        );
    }
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Up]);
    assert_eq!(app.transcript.top, 1, "down and up scroll a row");
    press(&mut app, &[KeyCode::End]);
    draw(&mut app, 80, 24);
    let top = app.transcript.top;
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    let marked = shown_chat(&app).marked().unwrap();
    assert!(marked > 20 && app.transcript.top <= top, "off screen, the jump counts from the window's top: {marked}");
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert!(shown_chat(&app).mark.is_none() && app.transcript.pinned);
}

#[test]
fn slash_searches_the_transcript_and_n_steps_through_its_matches() {
    let (mut app, _events) = start("search");
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "MESSAGE 1");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 23), fg_at(&buffer, 0, 23)), ("find / MESSAGE 1".to_owned(), P.accent));
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.search.is_none());
    let (blocks, turns) = (&app.transcript.blocks, shown_chat(&app).turns());
    let block = |message: &str| {
        let turn = turns.iter().find(|turn| turn.message.as_ref().unwrap().id == message).unwrap();
        blocks.start(blocks.position(&super::chat::Key::Turn(turn.id.clone())).unwrap())
    };
    let found: Vec<usize> = app.transcript.matches.iter().map(|(message, line)| block(message) + 1 + line).collect();
    assert_eq!(found.len(), 11, "message 1 and message 10 to 19, whatever the case");
    assert_eq!(app.transcript.top, found[0]);
    let buffer = draw(&mut app, 80, 24);
    let y = (found[0] - app.transcript.top) as u16;
    assert_eq!(text_row(&buffer, y), "      message 1", "at the card column of #30");
    assert_eq!((buffer[(6, y)].bg, buffer[(6, y)].fg), (P.accent, P.base), "the match the search is on, inverted");
    assert!(buffer[(6, y)].modifier.contains(Modifier::BOLD));
    assert_eq!((buffer[(5, y)].bg, buffer[(15, y)].bg), (P.base, P.base), "only the run that matches");
    if let Some(&next) = found.iter().find(|&&at| at > found[0] && at - app.transcript.top < 20) {
        let y = (next - app.transcript.top) as u16;
        let search = Color::Rgb(0x44, 0x7b, 0xa7);
        assert_eq!(
            (buffer[(6, y)].bg, buffer[(6, y)].fg),
            (search, P.text),
            "every other match on the accent 70% to black"
        );
    }
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!((app.transcript.current, app.transcript.top), (1, found[1]));
    press(&mut app, &[KeyCode::Char('N'), KeyCode::Char('N')]);
    assert_eq!(app.transcript.current, 10, "wrapping");
    assert_eq!(app.transcript.top, found[10].min(app.transcript.blocks.total() - 20));
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "zebra");
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        app.search.is_none() && app.transcript.query == "MESSAGE 1",
        "esc closes the prompt, the search it had stands"
    );
    press(&mut app, &[KeyCode::Char('/'), KeyCode::Enter]);
    let buffer = draw(&mut app, 80, 24);
    assert!(app.transcript.matches.is_empty(), "a search for nothing");
    assert!(
        (0..20).all(|y| (0..80).all(|x| ![P.accent, P.search].contains(&buffer[(x, y)].bg))),
        "clears the highlights"
    );
}

fn asks_delete(app: &mut App, title: &str, detail: Option<&str>) {
    let question = popup(app).expect("the question is open");
    assert_eq!(
        (question.title.as_deref(), question.detail.as_deref(), &question.items[..], highlighted(app).as_deref()),
        (Some(title), detail, &["Keep".to_owned(), "Delete".to_owned()][..], Some("Keep"))
    );
    press(app, &[KeyCode::Char('y'), KeyCode::Char('n')]);
    assert_eq!(highlighted(app).as_deref(), Some("Keep"), "y and n do nothing");
}

#[test]
fn the_marked_messages_actions_open_in_a_menu_and_run() {
    let (mut app, _events) = start("actions");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "first");
    add_user_turn(&app, &id, "second");
    add_model_turn(&app, &id, "Answer.", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    let menu = popup(&app).expect("tab opens the menu");
    assert_eq!(
        (menu.title.as_deref(), menu.detail.as_deref(), highlighted(&app).as_deref()),
        (None, None, Some("Disable"))
    );
    assert_eq!(offered(&mut app), ["Disable", "Delete", "Move up", "Edit", "Edit reasoning", "Itemization"]);
    press(&mut app, &[KeyCode::Tab]);
    for (keys, label, why) in [
        (&[KeyCode::Tab][..], "Delete", "tab moves the highlight"),
        (&[KeyCode::Down], "Move up", "down moves it too"),
        (&[KeyCode::Up, KeyCode::Up], "Disable", "and up"),
        (&[KeyCode::Up], "Itemization", "wrapping"),
        (&[KeyCode::Tab], "Disable", "both ways"),
        (&[KeyCode::Char('j'), KeyCode::Right, KeyCode::BackTab], "Disable", "every other key does nothing"),
    ] {
        press(&mut app, keys);
        assert_eq!(highlighted(&app).as_deref(), Some(label), "{why}");
    }
    draw(&mut app, 80, 30);
    let (top, composer_y) = (app.transcript.top, app.layout.composer_top() + 1);
    app.handle_input(Event::Paste("pasted".to_owned()));
    click(&mut app, 10, composer_y);
    assert_eq!(
        (composer(&app), app.transcript.top, app.focus),
        ("", top, Focus::Transcript),
        "paste and click do nothing"
    );
    assert_eq!((draw(&mut app, 80, 30), app.layout.prompt).1, 0, "nothing docks");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.menu.is_none() && app.focus == Focus::Transcript, "esc closes it");
    mark(&mut app, 0);
    assert_eq!(offered(&mut app), ["Disable", "Delete", "Move down", "Edit"]);
    mark(&mut app, 1);
    assert_eq!(offered(&mut app), ["Disable", "Delete", "Move up", "Move down", "Edit"]);
    connect(&mut app, &id);
    mark(&mut app, 2);
    assert_eq!(offered(&mut app).last().map(String::as_str), Some("Continue"), "a connection that continues a message");
    mark(&mut app, 0);
    act(&mut app, "Disable");
    assert!(app.menu.is_none() && app.focus == Focus::Transcript, "enter runs it and closes the menu");
    assert_shows(&mut app, "· Disabled");
    assert!(!shown_chat(&app).view.turns[0].enabled, "the transcript patched from the action's return");
    act(&mut app, "Enable");
    assert_hides(&mut app, "· Disabled");
    act(&mut app, "Move down");
    assert_eq!(
        (transcript(&app), shown_chat(&app).marked()),
        (vec!["second".to_owned(), "first".to_owned(), "Answer.".to_owned()], Some(1)),
        "the mark goes along"
    );
    mark(&mut app, 0);
    act(&mut app, "Delete");
    asks_delete(&mut app, "Delete?", None);
    assert_eq!((draw(&mut app, 80, 30), app.layout.prompt).1, 0, "the question docks nothing");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        (popup(&app).unwrap().title.as_deref(), highlighted(&app).as_deref()),
        (None, Some("Delete")),
        "esc goes back"
    );
    press(&mut app, &[KeyCode::Enter, KeyCode::Enter]);
    assert!(app.menu.is_none() && transcript(&app).len() == 3, "keep closes it");
    act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!((transcript(&app), app.focus), (vec!["first".to_owned(), "Answer.".to_owned()], Focus::Transcript));
    assert!(app.menu.is_none());
    mark(&mut app, 1);
    act(&mut app, "Itemization");
    assert!(matches!(app.boxes.last(), Some(Surface::Itemization(_))));
    press(&mut app, &[KeyCode::Esc]);
    press(&mut app, &[KeyCode::Tab]);
    set_live(&mut app, Generate::Send(String::new()));
    app.refresh();
    assert!(app.menu.is_none(), "it closes once the message has no actions");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.menu.is_none(), "none while a generation streams");
    shown_chat_mut(&mut app).live = None;
    press(&mut app, &[KeyCode::Tab]);
    app.start_selecting();
    assert!(app.menu.is_none(), "selecting closes it");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.menu.is_none(), "none while selecting");
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab]);
    app.perform(Action::CreateChat(None));
    assert!(app.menu.is_none(), "another chat closes it");
    app.perform(Action::OpenChat(id));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(app.quit, "the quit pair still quits");

    let (mut app, _events) = start("actions-swipes");
    chat_with_greetings(&mut app);
    assert_eq!(offered(&mut app), ["Disable", "Delete", "Edit", "Itemization", "Delete swipe"]);
    assert_shows(&mut app, "‹ 1/2 ›");
    act(&mut app, "Delete swipe");
    asks_delete(&mut app, "Delete?", None);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(highlighted(&app).as_deref(), Some("Delete swipe"), "esc goes back to the menu on it");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.menu.is_none() && transcript(&app) == ["Hi."], "esc keeps the swipe");
    act(&mut app, "Delete swipe");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(transcript(&app), ["Hello."]);
    assert_hides(&mut app, "‹ 1/2 ›");
    assert!(!offered(&mut app).contains(&"Delete swipe".to_owned()));
}

#[test]
fn the_message_menu_opens_at_the_header_inside_the_transcript() {
    let (mut app, _events) = start("menu-place");
    chat_with_turns(&mut app, 2);
    to_transcript(&mut app);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    let header = row_of(&buffer, "#1 User");
    let lines: Vec<String> = (header + 1..header + 7).map(|y| cells(&buffer, y, 2, 17)).collect();
    assert_eq!(
        lines,
        [
            "╭─────────────╮",
            "│ ❯ Disable   │",
            "│   Delete    │",
            "│   Move down │",
            "│   Edit      │",
            "╰─────────────╯"
        ],
        "below the header, at the text column"
    );
    assert_eq!((fg_at(&buffer, 2, header + 1), buffer[(4, header + 2)].bg), (P.border_accent, P.selected_bg));
    let narrow = draw(&mut app, 24, 12);
    assert_eq!(
        cells(&narrow, header + 2, 2, 14),
        "│ ❯ Disab… │",
        "capped at half the screen's width, longer labels cut"
    );

    let (mut app, _events) = start("menu-flip");
    chat_with_turns(&mut app, 30);
    to_transcript(&mut app);
    let closed = draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    let header = row_of(&buffer, "#30 User");
    assert_eq!(
        (cells(&buffer, header - 6, 2, 3), cells(&buffer, header - 1, 2, 3), row(&buffer, header)),
        ("╭".to_owned(), "╰".to_owned(), row(&closed, header)),
        "flipped above near the bottom"
    );
    let below = app.layout.transcript;
    assert_eq!(rows(&buffer)[usize::from(below)..], rows(&closed)[usize::from(below)..], "nothing past the transcript");
    press(&mut app, &[KeyCode::Esc]);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Down, KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (text_row(&buffer, 0), cells(&buffer, 1, 2, 3)),
        ("┃     message 1".to_owned(), "╭".to_owned()),
        "on the first visible row with the header scrolled off"
    );
    let top = app.transcript.top;
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    assert_eq!(app.transcript.top, top, "the wheel does nothing");
    press(&mut app, &[KeyCode::Esc, KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 0).contains("#2 User") && cells(&buffer, 1, 2, 3) == "╭", "scrolled to the mark");
}

#[test]
fn a_popup_is_shifted_capped_and_scrolled_to_fit_its_container() {
    let (mut app, _events) = start("menu-tight");
    chat_with_turns(&mut app, 30);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Up, KeyCode::Tab]);
    let menu = |app: &mut App| -> Vec<String> {
        let buffer = draw(app, 80, 12);
        (4..8).map(|y| cells(&buffer, y, 2, 19)).collect()
    };
    assert_eq!(
        menu(&mut app),
        ["╭───────────────╮", "│ ❯ Disable   █ │", "│   Delete    │ │", "╰───────────────╯"],
        "capped in height to the room below, the bar widening it"
    );
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(
        menu(&mut app)[1..3],
        ["│   Move down │ │", "│ ❯ Edit      █ │"],
        "the list scrolls to keep the highlight in view"
    );
    let area = Rect::new(0, 0, 40, 10);
    let detail = Some("Gone for good, every one of them.".to_owned());
    let mut question = Popup::confirm("Delete everything?", detail);
    let mut buffer = Buffer::empty(area);
    question.draw(&mut buffer, area, (36, 0));
    assert_eq!(
        rows(&buffer)[1..6],
        [
            "                    ╭─ Delete everyt… ─╮",
            "                    │ Gone for good,   │",
            "                    │ every one of th… │",
            "                    │ ❯ Keep           │",
            "                    │   Delete         │",
        ],
        "shifted left inside the container, its title and detail cut"
    );
    assert_eq!((fg_at(&buffer, 22, 2), buffer[(23, 1)].modifier), (P.muted, Modifier::BOLD));
    let mut buffer = Buffer::empty(Rect { height: 4, ..area });
    question.draw(&mut buffer, Rect { height: 4, ..area }, (36, 1));
    assert_eq!(
        rows(&buffer)[1..],
        [
            "                    ╭─ Delete everyt… ─╮",
            "                    │ ❯ Keep         █ │",
            "                    ╰──────────────────╯"
        ],
        "with no room on either side it covers the anchor row, the detail giving way first"
    );
}

#[test]
fn a_message_and_its_reasoning_are_edited_in_the_card() {
    let (mut app, _events) = start("edit-in-place");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "first");
    add_model_turn(&app, &id, "Answer.", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    mark(&mut app, 0);
    act(&mut app, "Edit");
    assert!(app.focus == Focus::Transcript && app.menu.is_none());
    assert_shows(&mut app, "  editing (enter: save, esc: cancel)");
    type_text(&mut app, " edited");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.menu.is_none(), "tab is swallowed");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "line");
    assert_shows(&mut app, "  first edited");
    assert_shows(&mut app, "  line");
    assert_eq!(transcript(&app), ["first", "Answer."], "not saved while it is typed");
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "editing (enter");
    assert_eq!(transcript(&app), ["first edited\nline", "Answer."], "saved, the transcript patched from the return");
    assert!(header(&app).ends_with(" · edited"), "the header's last piece once edited");
    app.ui.show_message_timestamps = false;
    assert!(header(&app).ends_with(" · edited"), "timestamps hidden or not");
    act(&mut app, "Edit");
    replace(&mut app, "The quick brown fox jumps over the lazy dog");
    let buffer = draw(&mut app, 40, 24);
    let y = row_of(&buffer, "The quick");
    assert_eq!(
        (y..y + 3).map(|y| text_row(&buffer, y)).collect::<Vec<_>>(),
        ["┃    The quick brown fox jumps over", "┃    the lazy dog", "┃    editing (enter: save, esc: cancel"],
        "the field at the card column, wrapped at the width right of it"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "lazy dog");
    assert_eq!(transcript(&app)[0], "first edited\nline", "esc puts the text back");
    mark(&mut app, 1);
    act(&mut app, "Edit reasoning");
    let rows = card_rows(&app);
    let field = rows.iter().position(|row| row == "   ▼ Thinking...").map(|at| &rows[at + 1..at + 3]);
    assert_eq!(field, Some(&["     Hmm. ".to_owned(), format!("     {EDIT_HINT}")][..]), "2 in from the card column");
    replace(&mut app, "Thought it through.");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    ctrl(&mut app, 'o');
    assert_shows(&mut app, "    Thought it through.");
}

#[test]
fn the_arrows_swipe_the_tail_turn_with_no_text_typed() {
    let (mut app, _events) = start("swipe-arrows");
    chat_with_greetings(&mut app);
    assert_shows(&mut app, "  Hi.");
    assert_shows(&mut app, "‹ 1/2 ›");
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&mut app, "  Hello.");
    assert_shows(&mut app, "‹ 2/2 ›");
    press(&mut app, &[KeyCode::Left]);
    assert_shows(&mut app, "‹ 1/2 ›");
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&mut app, "‹ 1/2 ›");
    app.composer.take();
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Right, KeyCode::Right]);
    assert_shows(&mut app, "‹ 2/2 ›");
    assert_refused(&mut app, "past the last it generates");
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Left]);
    shown_chat_mut(&mut app).live = None;
    assert_shows(&mut app, "‹ 2/2 ›");
}

#[test]
fn delete_selects_messages_by_tick_and_range_and_deletes_them() {
    let (mut app, _events) = start("selecting");
    for text in ["/delete", "hello"] {
        command(&mut app, text);
        assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty(), "{text}");
    }
    chat_with_turns(&mut app, 5);
    command(&mut app, "/delete extra");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /delete"));
    let buffer = draw(&mut app, 80, 24);
    let above = app.layout.composer_top() - 1;
    assert_eq!((row(&buffer, above), fg_at(&buffer, 2, above)), ("  usage: /delete".to_owned(), P.error));
    assert_eq!((row(&buffer, above + 1), app.layout.transcript), ("─".repeat(80), 19), "a row from the transcript");
    press(&mut app, &[KeyCode::Esc]);
    assert!(refused(&mut app).is_none() && app.boxes.is_empty(), "esc clears it and does nothing else");
    command(&mut app, "/delete");
    assert_eq!(app.focus, Focus::Transcript);
    let buffer = draw(&mut app, 80, 24);
    let body = app.layout.composer_top() + 1;
    assert_eq!(row(&buffer, body), "  0 selected.");
    assert_eq!(row(&buffer, body + 1), "  enter: Delete 0 messages   esc: Cancel");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(transcript(&app).len(), 5, "nothing ticked, nothing deleted");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_shows(&mut app, "✔ #5 User");
    assert_shows(&mut app, "  #4 User");
    assert_shows(&mut app, "enter: Delete 1 message ");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, 2, row_of(&buffer, "✔ #5")), P.success);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_shows(&mut app, "3 selected.");
    assert_shows(&mut app, "✔ #3 User");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_shows(&mut app, "2 selected.");
    assert_shows(&mut app, "  #3 User");
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).selecting.is_none());
    assert_eq!(transcript(&app), ["message 0", "message 1", "message 2"]);
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Char(' ')]);
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).selecting.is_none() && transcript(&app).len() == 3, "esc leaves it");
    assert_hides(&mut app, "selected.");
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/delete");
    assert!(shown_chat(&app).selecting.is_none(), "not while a generation streams");
}

#[test]
fn the_inspector_shows_each_generation_before_it_sends_it() {
    let (mut app, _events) = start("inspector-toggle");
    new_chat(&mut app);
    type_text(&mut app, "/insp");
    assert_eq!(app.dock.as_ref().unwrap().rows[0].description, "Inspector: off");
    command(&mut app, "/inspector");
    assert!(shown_chat(&app).inspector);
    type_text(&mut app, "/insp");
    assert_eq!(app.dock.as_ref().unwrap().rows[0].description, "Inspector: on");

    for path in ["send", "swipe", "continue"] {
        let (mut app, _events) = start(&format!("inspector-{path}"));
        let id = app.runtime.create_chat(None);
        add_user_turn(&app, &id, "Go on.");
        let tail = add_model_turn(&app, &id, "It was late.", "");
        app.perform(Action::OpenChat(id.clone()));
        connect(&mut app, &id);
        let model = settings_patch!(connection_overrides: Map::from_iter([("model".to_owned(), json!("tiny"))]));
        app.runtime.update_chat_settings(&id, &model).unwrap();
        app.refresh();
        command(&mut app, "/inspector");
        let generate = match path {
            "send" => Generate::Send("Hi".to_owned()),
            "swipe" => Generate::Swipe(tail.id.clone()),
            _ => Generate::Continue(tail.id.clone()),
        };
        let open = |app: &mut App| match path {
            "send" => {
                app.focus = Focus::Composer;
                if composer(app).is_empty() {
                    type_text(app, "Hi");
                }
                press(app, &[KeyCode::Enter]);
            }
            "swipe" => {
                app.focus = Focus::Transcript;
                press(app, &[KeyCode::Right]);
            }
            _ => act(app, "Continue"),
        };
        open(&mut app);
        assert_eq!(failure(&mut app), None, "{path}");
        let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("{path} opens the inspector") };
        assert_eq!(inspector.generate, generate);
        let (title, window) = box_at(&mut app, 120, 40);
        assert_eq!(title, "Prompt inspector");
        let rule = "─".repeat(usize::from(app.box_content().1.width));
        assert_eq!(footer_rows(&mut app), [rule, "enter: send, esc: cancel".to_owned()], "the rule and the keys");
        assert!(window.iter().any(|row| row.contains("Go on.")), "{window:?}");
        press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
        assert!(app.boxes.is_empty() && app.live().is_none(), "esc cancels");
        if path == "send" {
            assert_eq!(composer(&app), "Hi", "the text stays");
        }
        open(&mut app);
        settle(&mut app);
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.boxes.is_empty(), "enter sends");
        assert_eq!(app.live().map(|live| &live.generate), Some(&generate));
        if path == "send" {
            assert_eq!(composer(&app), "");
        }
    }
}

fn synthetic_prompt() -> ItemizedPrompt {
    let candidate = |kind, content: &str, tokens| {
        let mut candidate = Candidate::new(kind, Role::User, content.to_owned(), 0, Collector::Transcript);
        candidate.estimate = Estimate::estimated(tokens, Method::ByteClasses);
        candidate
    };
    let presentation = |header: &str, origin, eviction| Presentation {
        category: context::Category::ChatHistory,
        origin,
        eviction,
        header: header.to_owned(),
    };
    let inputs = Inputs {
        provider: koboldcpp::KEY,
        model: Some("tiny".to_owned()),
        protocol: Protocol::TextCompletions,
        samplers: Vec::new(),
        routing: Vec::new(),
        instruct_template: None,
        instruct: None,
        rows: Vec::new(),
        example_separator: String::new(),
        chat_start: String::new(),
        squash_system_messages: false,
        prompt_post_processing: PromptPostProcessing::None,
        persona: String::new(),
        character: String::new(),
    };
    let mut snapshot = Snapshot::from_plan(Plan::new(Vec::new()), inputs, None, RequestType::Completion, None);
    snapshot.plan.rejected = vec![EvictionRun { count: 2, estimate_sum: 1500, ..EvictionRun::default() }];
    let category = |key, total, count, children| OverviewCategory {
        key,
        total,
        tier: Tier::Estimated,
        count: Some(count),
        children,
    };
    ItemizedPrompt {
        snapshot,
        artifact: "the prompt".to_owned(),
        tree: TreeNode {
            kind: TreeNodeKind::Root { description: None },
            total: 1200,
            method: Method::ByteClasses,
            tier: Tier::Estimated,
            confidence: 0.5,
            children: Vec::new(),
        },
        overview: Overview {
            total: 1200,
            tier: Tier::Estimated,
            categories: vec![
                category(OverviewKey::Category(context::Category::ChatHistory), 1000, 3, Vec::new()),
                category(
                    OverviewKey::Category(context::Category::Injections),
                    200,
                    1,
                    vec![OverviewChild { kind: CandidateKind::Persona, total: 200 }],
                ),
            ],
        },
        budget: Some(PromptBudget { budget: Budget::new(4512, 512, 0), used: 1200, remaining: 2800, over: false }),
        items: vec![
            Item {
                candidate: candidate(CandidateKind::ChatMessage, "Hello there", 4),
                presentation: presentation("Chat Message", Origin::ChatHistory, Eviction::Overflow),
            },
            Item {
                candidate: candidate(CandidateKind::SystemPrompt, "Be kind.", 3),
                presentation: presentation("System prompt", Origin::ContextTemplate, Eviction::Never),
            },
            Item {
                candidate: candidate(CandidateKind::ChatMessage, &"A long reply. ".repeat(20), 40),
                presentation: presentation(
                    "Chat Message · Turn 3 · Assistant · Tuesday, 29 September 2026",
                    Origin::ChatHistory,
                    Eviction::Overflow,
                ),
            },
        ],
    }
}

#[test]
fn the_itemization_cycles_its_three_views_by_tab() {
    let (mut app, _events) = start("itemization");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Answer.", "");
    app.perform(Action::OpenChat(id));
    act(&mut app, "Itemization");
    assert_eq!(box_title(&mut app), "Prompt itemization");
    assert_eq!(footer(&mut app), "esc: close");
    assert_shows(&mut app, "Not recorded");
    assert_shows(&mut app, "Nothing to show for this message.");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "no views");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    let itemization = context::Itemization {
        status: ItemizationStatus::Recorded,
        message_id: String::new(),
        turn_id: None,
        prompt: Some(synthetic_prompt()),
        moved: false,
    };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    assert_eq!(footer(&mut app), "esc: close");
    for text in [
        "Recorded",
        "Request: Send",
        "Chat history (3): 1,000 tokens (83%)",
        "  Persona description: 200",
        "Total tokens in prompt: 1,200",
        "Remaining: 2,800",
        "Evicted messages (2): 1,500 tokens",
        "  Evicted oldest-first to fit the context budget.",
    ] {
        assert_shows(&mut app, text);
    }
    let bar = rows(&draw(&mut app, 160, 50)).into_iter().find(|line| line.contains('█')).unwrap();
    assert!(bar.trim_end_matches(['│', ' ']).ends_with(" 30%") && !bar.contains("Used:"), "{bar:?}");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((view(&mut app), footer(&mut app)), (ItemizationView::Breakdown, "enter: open, esc: close".to_owned()));
    assert_shows(&mut app, "▶ Chat Message Hello there ");
    assert_shows(&mut app, "▶ System prompt Be kind. ");
    assert_shows(&mut app, "A long reply. A long r");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_shows(&mut app, "▼ System prompt ");
    assert_shows(&mut app, "Context Template · Eviction: Never · Always included");
    assert_shows(&mut app, "  Be kind.");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((view(&mut app), footer(&mut app)), (ItemizationView::Prompt, "esc: close".to_owned()));
    assert_shows(&mut app, "the prompt");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "tab cycles");
    let (breakdown, overview, prompt) =
        (ItemizationView::Breakdown, ItemizationView::Overview, ItemizationView::Prompt);
    for (shown, why) in [
        (prompt, "shift+tab from the overview: the last view"),
        (breakdown, "back"),
        (overview, "back again"),
        (prompt, "wrapping"),
    ] {
        chord(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(view(&mut app), shown, "{why}");
    }
    let mut prompt = synthetic_prompt();
    prompt.artifact.clear();
    let status = ItemizationStatus::Recorded;
    let itemization =
        context::Itemization { status, message_id: String::new(), turn_id: None, prompt: Some(prompt), moved: false };
    app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    for shown in [breakdown, overview, breakdown] {
        press(&mut app, &[KeyCode::BackTab]);
        assert_eq!(view(&mut app), shown, "no prompt artifact: two views");
    }
}

fn tab_bar(app: &mut App, width: u16, height: u16) -> (String, String) {
    let buffer = draw(app, width, height);
    let window = app.box_content().0;
    let p = palette(app.ui.color_scheme);
    let band: Vec<u16> = (window.x..window.right()).filter(|&x| buffer[(x, window.y)].bg == p.accent).collect();
    for &x in &band {
        let cell = &buffer[(x, window.y)];
        assert!(cell.fg == p.on_accent && cell.modifier.contains(Modifier::BOLD), "the current tab bold on the accent");
    }
    let row = cells(&buffer, window.y, window.x, window.right()).trim_end().to_owned();
    (row, band.iter().map(|&x| buffer[(x, window.y)].symbol()).collect())
}

#[test]
fn the_itemization_shows_its_views_as_tabs_atop_the_window() {
    let (mut app, _events) = start("itemization-tabs");
    app.ui.color_scheme = ColorScheme::VioletMist;
    let p = palette(ColorScheme::VioletMist);
    let open = |app: &mut App, artifact: &str| {
        let mut prompt = synthetic_prompt();
        prompt.artifact = artifact.to_owned();
        let (status, prompt) = (ItemizationStatus::Recorded, Some(prompt));
        let itemization =
            context::Itemization { status, message_id: String::new(), turn_id: None, prompt, moved: false };
        app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    };
    open(&mut app, "the prompt");
    let bar = |band: &str| (" Overview   Breakdown   Prompt as sent".to_owned(), band.to_owned());
    assert_eq!(tab_bar(&mut app, 120, 30), bar(" Overview "), "the first content row, the current on the accent");
    assert_eq!(box_at(&mut app, 120, 30).1[1], "Recorded", "the view beneath it");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tab_bar(&mut app, 120, 30), bar(" Breakdown "), "tab moves the band");
    press(&mut app, &[KeyCode::Tab]);
    ctrl(&mut app, 'a');
    assert_eq!(
        tab_bar(&mut app, 30, 20),
        (" Prompt as sent".to_owned(), " Prompt as sent ".to_owned()),
        "kept in view"
    );
    let buffer = draw(&mut app, 120, 30);
    let window = app.box_content().0;
    let tabs = cells(&buffer, window.y, window.x, window.right());
    click(&mut app, window.x + column_of(&tabs, "Breakdown"), window.y);
    assert_eq!(view(&mut app), ItemizationView::Breakdown, "a click on Breakdown switches to it");
    assert!(app.selected_text().is_none(), "and takes the prompt's selection down");
    open(&mut app, "");
    let buffer = draw(&mut app, 120, 30);
    let colors = ["Overview", "Breakdown", "Prompt as sent"]
        .map(|label| fg_at(&buffer, window.x + column_of(&tabs, label), window.y));
    assert_eq!(colors, [p.on_accent, p.dim, p.muted], "with no artifact, Prompt as sent unavailable");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "and skipped by tab");
}

fn view(app: &mut App) -> ItemizationView {
    match app.boxes.last() {
        Some(Surface::Itemization(itemization)) => itemization.view,
        _ => panic!("the itemization is open"),
    }
}

#[test]
fn an_itemization_breakdown_row_right_aligns_its_count() {
    let (mut app, _events) = start("itemization-breakdown");
    let status = ItemizationStatus::Recorded;
    let prompt = Some(synthetic_prompt());
    let itemization = context::Itemization { status, message_id: String::new(), turn_id: None, prompt, moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    press(&mut app, &[KeyCode::Tab]);
    let width = usize::from(box_areas(Rect::new(0, 0, 120, 40)).2.width);
    let padded = |rows: &[String], lead: &str, count: &str| {
        let row = rows.iter().find(|row| row.starts_with(lead)).unwrap_or_else(|| panic!("no row {lead:?}"));
        let gap = row.strip_prefix(lead).and_then(|rest| rest.strip_suffix(count));
        assert!(
            gap.is_some_and(|gap| !gap.is_empty() && gap.trim().is_empty()),
            "{row:?}: {lead:?}, spaces, {count:?}"
        );
        row.chars().count()
    };
    let rows = box_at(&mut app, 120, 40).1;
    assert_eq!(padded(&rows, "▶ Chat Message Hello there", "4 tokens"), width, "a short preview's count ends the row");
    let long = rows.iter().find(|row| row.starts_with("▶ Chat Message · Turn 3")).unwrap();
    assert!(long.ends_with("… 40 tokens"), "the cut, one space, the count: {long:?}");
    assert_eq!(long.chars().count(), width, "counts end in the same column");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let rows = box_at(&mut app, 120, 40).1;
    assert_eq!(padded(&rows, "▼ System prompt", "3 tokens"), width, "an open row: header and count, no preview");
}

#[test]
fn a_moved_replys_itemization_notes_its_context_is_from_before_the_move() {
    const NOTE: &str = "Moved after it was generated. This is the context it was generated from, not its context now.";
    let (mut app, _events) = start("itemization-moved");
    let open = |app: &mut App, moved| {
        let status = ItemizationStatus::Recorded;
        let prompt = Some(synthetic_prompt());
        let itemization = context::Itemization { status, message_id: String::new(), turn_id: None, prompt, moved };
        app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    };
    open(&mut app, false);
    assert_hides(&mut app, "Moved after it was generated.");
    open(&mut app, true);
    let buffer = draw(&mut app, 160, 50);
    let (_, _, window) = box_areas(buffer.area);
    let note = row_of(&buffer, NOTE);
    assert!(row(&buffer, note - 1).contains(ItemizationStatus::Recorded.description()), "under the status description");
    assert_eq!(cells(&buffer, note + 1, window.x, window.right()).trim(), "", "before the blank row");
    assert_eq!(fg_at(&buffer, window.x, note), P.muted);
}

#[test]
fn the_prompt_as_sent_selects_and_copies_exactly() {
    let (mut app, _events) = start("itemization-copy");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let selection = palette(ColorScheme::AshyoDark).selection;
    let artifact = "  Leading spaces.\n\nA line long enough to wrap across the box at its width.\nEnd.";
    let mut prompt = synthetic_prompt();
    prompt.artifact = artifact.to_owned();
    let status = ItemizationStatus::Recorded;
    let itemization =
        context::Itemization { status, message_id: String::new(), turn_id: None, prompt: Some(prompt), moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    ctrl(&mut app, 'a');
    let buffer = draw(&mut app, 60, 24);
    let window = box_areas(buffer.area).2;
    let (lead, long) = (row_of(&buffer, "  Leading spaces."), row_of(&buffer, "A line long"));
    let band = |buffer: &Buffer, y: u16| {
        let x: Vec<u16> = (0..buffer.area.width).filter(|&x| buffer[(x, y)].bg == selection).collect();
        x.first().map(|&from| (from, x.len() as u16))
    };
    let shown = cells(&buffer, long, window.x, window.right()).trim_end().to_owned();
    assert_eq!(
        (band(&buffer, lead), band(&buffer, lead + 1), band(&buffer, long), band(&buffer, lead - 1)),
        (Some((window.x, 17)), None, Some((window.x, shown.chars().count() as u16)), None),
        "the leading spaces and the text banded, the padding, the blank row, and the status lines bare"
    );
    ctrl(&mut app, 'c');
    assert_eq!(app.output.last(), Some(&clipboard::copy(artifact)), "the whole artifact, byte for byte");
    assert!(app.selected_text().is_none() && app.boxes.len() == 1);
    let next = cells(&buffer, long + 1, window.x, window.right()).trim_end().to_owned();
    let (from, to) = (artifact.find("long").unwrap(), artifact.find(next.as_str()).unwrap() + 3);
    assert_eq!(&artifact[to - 4..to - 3], " ", "the wrap consumed a space");
    let start = column_of(&row(&buffer, long), "long");
    let backward = drag_select(&mut app, (window.x + 2, long + 1), (start, long));
    assert_eq!(backward, &artifact[from..to], "both ends' characters, whichever comes first");
    assert_eq!(drag_select(&mut app, (start, long), (window.x + 2, long + 1)), &artifact[from..to]);
    draw(&mut app, 90, 30);
    assert_eq!(app.selected_text().as_deref(), Some(&artifact[from..to]), "a resize keeps the text");
    ctrl(&mut app, 'c');
    assert_eq!(app.output.last(), Some(&clipboard::copy(&artifact[from..to])));
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.selected_text().is_none(), "another view takes it down");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.selected_text().is_none() && app.boxes.len() == 1, "the first esc takes it down");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "the next closes the box");
}

#[test]
fn the_settings_box_draws_its_lists_over_the_settings_rows() {
    let (mut app, _events) = start("settings-box");
    new_chat(&mut app);
    command(&mut app, "/settings");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "Settings");
    assert!(rows[0].starts_with("❯ Appearance    │  ") && rows[1].starts_with("  Connection    │"), "{rows:?}");
    let theme = rows[0].split('│').nth(1).unwrap().trim_end();
    assert!(
        theme.starts_with("  Theme colors ") && theme.ends_with(" Blue Graphite"),
        "the name left, the value right, no chevron off focus: {theme:?}"
    );
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Choose the color scheme.", "← →: switch pane, esc: close"],
        "the row's note between the rule and the keys"
    );
    let lists = app.box_content().0.height;
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = box_areas(buffer.area);
    let below = app.box_content().1;
    assert!(
        (below.y..below.bottom()).all(|y| below.x == window.x && buffer[(window.x, y)].symbol() != " "),
        "every footer row starts at the window's left edge, flush with the keys"
    );
    assert_eq!(fg_at(&buffer, window.x + 2, window.y + 2), P.muted, "Samplers inert without a protocol");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(settings_category(&mut app), Category::Prompt, "the highlight steps over the inert Samplers");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(settings_category(&mut app), Category::Connection);
    let (_, rows) = picker_box(&mut app);
    assert!(
        rows[0].contains("│  No unsaved changes.") && rows[1].ends_with('│') && rows[2].contains("│  Preset"),
        "the status, a blank line, and the heading: {rows:?}"
    );
    assert!(rows[3].contains("  Preset") && rows[3].ends_with("None"));
    press(&mut app, &[KeyCode::Right]);
    let rows = picker_box(&mut app).1;
    assert!(
        rows[1].starts_with("  Connection    │") && rows[3].contains("│❯   Preset"),
        "the chevron moved to the rows: {rows:?}"
    );
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["enter: change, tab: actions, esc: close"],
        "a row with no note: the rule and the keys alone"
    );
    assert_eq!(app.box_content().0.height, lists + 1, "the lists grow into the note's row");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(settings(&mut app).current().unwrap().label, "Connection", "headings are stepped over");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(settings(&mut app).current().unwrap().label, "Connection", "the last row stops");
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let buffer = draw(&mut app, 80, 24);
    let (_, _, window) = box_areas(buffer.area);
    assert!(settings(&mut app).rows.len() + 2 > usize::from(app.box_content().0.height), "the rows overflow");
    let cursor = settings(&mut app).cursor;
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 80, 24);
    assert!(settings(&mut app).cursor == cursor && settings(&mut app).offset > 0, "a page leaves the highlight");
    press(&mut app, &[KeyCode::PageUp]);
    draw(&mut app, 80, 24);
    assert_eq!(settings(&mut app).offset, 0);
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 20, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(settings(&mut app).offset, 3, "the wheel scrolls the rows under it");
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 1, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(
        (settings(&mut app).offset, settings(&mut app).category_offset),
        (3, 0),
        "the categories fit and do not scroll"
    );
    let bar = cells(&buffer, window.y, window.right() - 1, window.right());
    assert!(bar == "█" || bar == "│", "the rows' bar: {bar:?}");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_settings_rows_edit_values_and_manage_presets_in_place() {
    let (mut app, _events) = start("settings");
    let refused_in_footer = |app: &mut App, reason: &str| {
        assert_eq!(refused(app).as_deref(), Some(reason), "not on the status row");
        let buffer = draw(app, 120, 30);
        let below = app.box_content().1;
        let note = (below.y..below.bottom())
            .find(|&y| cells(&buffer, y, below.x, below.right()).trim_end() == reason)
            .unwrap_or_else(|| panic!("{reason:?} not in the footer's note rows"));
        assert_eq!(fg_at(&buffer, below.x, note), P.error);
        assert!(matches!(board_mode(app), BoardMode::Edit(_)), "the editor stays open");
    };
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Provider", 0).0, "No provider selected");
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["None", "Local · KoboldCPP · Text Completions"],
        "the options in place of the rows"
    );
    assert_eq!(box_list(&mut app).cursor, 0, "on the current one");
    choose(&mut app, "Local · KoboldCPP · Text Completions");
    assert!(failure(&mut app).is_none() && on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false), "the rows read the selection");
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["min 1 · max 65535 · step 1", "enter: save, esc: cancel"],
        "the row's note and the keys"
    );
    replace(&mut app, "70000");
    press(&mut app, &[KeyCode::Enter]);
    let range = "Port must be between 1 and 65535.";
    refused_in_footer(&mut app, range);
    type_text(&mut app, "1");
    assert_eq!(note_row(&mut app), range, "typing keeps it");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1", "esc clears it");
    set_field(&mut app, "Port", 0, "5003");
    assert_eq!(value_of(&mut app, "Port", 0), ("5003".to_owned(), true));
    assert_shows(&mut app, "∗ Port");
    assert_shows(&mut app, "Inherits: 5002");
    assert_shows(&mut app, "1 unsaved change.");
    assert_eq!(acts(&mut app), ["Reset"]);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Inherits: 5002 · min 1 · max 65535 · step 1", "↑↓: move, enter: choose, esc: back"],
        "the row's note kept under its menu, the keys the menu's"
    );
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert!(on_rows(&mut app), "an action that acts closes the menu");
    assert_shows(&mut app, "No unsaved changes.");
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false));
    open_category(&mut app, Category::Samplers);
    assert_shows(&mut app, "Preset (Text Completions)");
    set_field(&mut app, "Top P", 0, "9");
    assert!(refused(&mut app).is_some(), "out of range, as the runtime says");
    let BoardMode::Edit(editor) = &settings(&mut app).mode else { panic!("the refused value stays in the field") };
    assert_eq!(editor.text(), "9");
    press(&mut app, &[KeyCode::Esc]);
    set_field(&mut app, "Temperature", 0, "1..2");
    refused_in_footer(&mut app, "\"1..2\" is not a number.");
    press(&mut app, &[KeyCode::Esc]);
    set_field(&mut app, "Temperature", 0, "0.7");
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), true));
    assert_shows(&mut app, "Default: 1.0");
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Reset all", "Neutralize"],
        "no Save, Rename, or Delete with nothing selected"
    );
    run_act(&mut app, "Save as");
    assert_eq!(asked(&app), (Some("Save as".to_owned()), None, Vec::new()), "a name field");
    assert_eq!((field_text(&app).as_deref(), box_title(&mut app).as_str()), (Some("Untitled"), "Settings"));
    assert_eq!(footer(&mut app), "enter: save, esc: back", "the field's keys");
    backs_to_menu(&mut app, "Save as");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "My ");
    chord(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
    type_text(&mut app, "!");
    assert_eq!(field_text(&app).as_deref(), Some("My Untitled!"), "the composer's keys move and edit");
    ctrl(&mut app, 'u');
    assert_eq!(field_text(&app).as_deref(), Some("My Untitled"), "undo");
    ctrl(&mut app, 'r');
    for (code, modifiers) in [
        (KeyCode::Tab, KeyModifiers::NONE),
        (KeyCode::BackTab, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        chord(&mut app, code, modifiers);
    }
    assert_eq!(
        field_text(&app).as_deref(),
        Some("My Untitled!"),
        "redo, and tab and the newline chords insert nothing"
    );
    erase(&mut app);
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED), "a name is required");
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ {NAME_REQUIRED}"));
    assert!(row(&buffer, at - 2).contains("╭─ Save as"), "under the field:\n{}", rows(&buffer).join("\n"));
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, at), NAME_REQUIRED), at), P.error);
    assert_eq!(field_text(&app).as_deref(), Some(" "), "the field stays open with its text");
    erase(&mut app);
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.notice, Some(Report::Notice("Saved as Warm.".to_owned())));
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warm");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), false));
    set_field(&mut app, "Temperature", 0, "1.2");
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete", "Reset all", "Neutralize"]);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "None");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(highlighted(&app).as_deref(), Some("Save then switch"));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No unsaved changes.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Warm".to_owned())));
    type_text(&mut app, " with a much longer name");
    assert_eq!(box_at(&mut app, 80, 24).0, "Settings", "the title row never shows the typed name");
    erase(&mut app);
    type_text(&mut app, "Warmer");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warmer");
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete preset?", None);
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the confirmation's keys");
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == "Warmer", "enter on keep keeps it");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No saved presets.");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn each_control_edits_its_value_in_its_row() {
    let (mut app, _events) = start("settings-controls");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let before = value_of(&mut app, "Auto-update on connect", 0).0;
    select_row(&mut app, "Auto-update on connect", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_ne!(value_of(&mut app, "Auto-update on connect", 0).0, before, "a boolean flips");
    select_row(&mut app, "Address", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(footer(&mut app), "enter: save, esc: cancel");
    replace(&mut app, "127.0.0.2");
    assert!(
        picker_box(&mut app).1.iter().any(|row| row.contains("│❯   Address  127.0.0.2")),
        "the value edits in its row"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Address", 0).0, "127.0.0.1", "esc puts the value back");
    set_field(&mut app, "Address", 0, "127.0.0.2");
    assert_eq!(value_of(&mut app, "Address", 0), ("127.0.0.2".to_owned(), true), "a text saved");
    select_row(&mut app, "Protocol", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Text Completions"], "an enum's options, read on enter");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Banned tokens/strings", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "two");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Banned tokens/strings", 0).0, "one, two", "a list, one entry a line");
    set_field(&mut app, "Logit bias", 0, "{\"1\":");
    let refusal = refused(&mut app).unwrap();
    assert!(refusal.starts_with("Invalid JSON: "), "{refusal}");
    replace(&mut app, "{\"1\": -1}");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "JSON");
    open_category(&mut app, Category::Prompt);
    select_row(&mut app, "System prompt", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Be terse.");
    chord(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL);
    type_text(&mut app, "Be kind.");
    let (_, rows) = picker_box(&mut app);
    let at = (rows.iter().position(|row| row.contains("System prompt  Be terse.")))
        .unwrap_or_else(|| panic!("no field:\n{}", rows.join("\n")));
    assert!(rows[at + 1].contains("Be kind."), "the field grows for a line more");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(settings(&mut app).content.settings.system_prompt.as_deref(), Some("Be terse.\nBe kind."));
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Provider", 0, "OpenRouter");
    assert_eq!(value_of(&mut app, "Protocol", 0).0, "Chat Completions", "the provider's protocol follows");
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Reasoning effort", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Unset", "none", "minimal", "low", "medium", "high", "xhigh"],
        "a nullable sampler's options, Unset first"
    );
    choose(&mut app, "high");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "high");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(box_list(&mut app).cursor, 5, "the highlight on the value");
    choose(&mut app, "Unset");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "None");
}

#[test]
fn each_sampler_group_is_its_heading_over_its_fields() {
    let (mut app, _events) = start("settings-sampler-groups");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    let (_, rows) = picker_box(&mut app);
    let rows: Vec<&str> = rows.iter().map(|row| row.split('│').nth(1).unwrap_or_default().trim()).collect();
    let at = rows.iter().position(|row| *row == "Output").unwrap_or_else(|| panic!("no heading: {rows:?}"));
    let labels: Vec<&str> = rows[at + 1..at + 3].iter().map(|row| row.split("  ").next().unwrap()).collect();
    assert_eq!(labels, ["Max length", "Seed"], "{rows:?}");
    assert_eq!(rows[at + 4], "Sampling", "{rows:?}");
    assert!(rows[at + 5].starts_with("Temperature"), "{rows:?}");
    assert!(!rows.iter().any(|row| row.contains(" fields")), "no row counts a group's fields: {rows:?}");
}

#[test]
fn a_number_field_filters_its_keys_and_takes_no_paste() {
    let (mut app, _events) = start("settings-numbers");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let edited = |app: &mut App| match board_mode(app) {
        BoardMode::Edit(editor) => editor.text().to_owned(),
        _ => panic!("no field is edited"),
    };
    let paste = |app: &mut App| app.handle_input(Event::Paste("7".to_owned()));
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    let port = edited(&mut app);
    type_text(&mut app, "a.x-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-");
    paste(&mut app);
    assert_eq!(edited(&mut app), port, "no letter, fraction, or sign, leading or not, when unsigned, and no paste");
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Address", 0);
    press(&mut app, &[KeyCode::Enter]);
    paste(&mut app);
    assert_eq!(edited(&mut app), "127.0.0.17", "a text field takes the paste");
    press(&mut app, &[KeyCode::Esc]);
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Max length", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "300.5-");
    paste(&mut app);
    assert_eq!(edited(&mut app), "3005");
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Seed", 0);
    press(&mut app, &[KeyCode::Enter]);
    clear(&mut app);
    type_text(&mut app, "--1-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-2");
    assert_eq!(edited(&mut app), "-1", "a signed field's one leading sign, and no digit before it");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Seed", 0).0, "-1");
    select_row(&mut app, "Temperature", 0);
    press(&mut app, &[KeyCode::Enter]);
    clear(&mut app);
    paste(&mut app);
    type_text(&mut app, "2");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Temperature", 0).0, "2.0", "a float takes an integer, and no paste");
}

#[test]
fn up_and_down_step_a_number_within_its_limits() {
    let (mut app, _events) = start("settings-number-steps");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let step = |app: &mut App, code: KeyCode| {
        press(app, &[code]);
        match board_mode(app) {
            BoardMode::Edit(editor) => {
                assert_eq!(editor.cursor(), editor.text().len(), "the cursor at the end");
                editor.text().to_owned()
            }
            _ => panic!("no field is edited"),
        }
    };
    let saved = value_of(&mut app, "Port", 0);
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "40");
    assert_eq!([KeyCode::Up, KeyCode::Down].map(|code| step(&mut app, code)), ["41", "40"]);
    replace(&mut app, "65535");
    assert_eq!(step(&mut app, KeyCode::Up), "65535", "an integer stops at its max");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(value_of(&mut app, "Port", 0), saved, "esc puts the saved value back");
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Top P", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "0.7");
    assert_eq!(step(&mut app, KeyCode::Up), "0.71");
    for (code, snapped) in [(KeyCode::Up, "0.71"), (KeyCode::Down, "0.70")] {
        replace(&mut app, "0.705");
        assert_eq!(step(&mut app, code), snapped, "off the grid snaps to it");
    }
    replace(&mut app, "0.005");
    assert_eq!(
        [KeyCode::Down, KeyCode::Down].map(|code| step(&mut app, code)),
        ["0.00", "0.00"],
        "a real stops at its min"
    );
    for text in ["", "abc"] {
        if text.is_empty() {
            clear(&mut app);
        } else {
            replace(&mut app, text);
        }
        assert_eq!(
            [KeyCode::Up, KeyCode::Down].map(|code| step(&mut app, code)),
            [text, text],
            "{text:?} is left alone"
        );
    }
}

#[test]
fn the_participant_and_prompt_rows_offer_their_actions() {
    let (mut app, _events) = start("participants");
    chat_with_greetings(&mut app);
    open_settings(&mut app, Category::Participants);
    assert_eq!(value_of(&mut app, "Preset", 1).0, "Aria");
    set_field(&mut app, "Description", 1, "Her, today.");
    assert_eq!(value_of(&mut app, "Description", 1), ("Her, today.".to_owned(), true));
    assert_shows(&mut app, "Preset: Her.");
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete"]);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete Aria?", Some("Chats using this character will switch to Assistant."));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(on_rows(&mut app));
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Rename"], "the default persona is not deleted, and unchanged is not saved");
    open_category(&mut app, Category::Prompt);
    assert_shows(&mut app, "Context template");
    assert_hides(&mut app, "Instruct template");
    set_field(&mut app, "System prompt", 0, "Be terse.");
    assert_shows(&mut app, "1 unsaved change.");
    run_act(&mut app, "Reset");
    assert_hides(&mut app, "Be terse.");
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save as", "Rename", "Delete"], "a template is never saved in place");
    select_row(&mut app, "Trim spaces", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "a template field edits the library item");
}

#[test]
fn a_changed_row_is_marked_in_the_warning_role_until_reset() {
    let (mut app, _events) = start("settings-changed-mark");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    open_settings(&mut app, Category::Samplers);
    set_field(&mut app, "Temperature", 0, "0.7");
    let buffer = draw(&mut app, 120, 40);
    let y = row_of(&buffer, "∗ Temperature");
    let x = column_of(&row(&buffer, y), "∗ Temperature");
    assert_eq!(
        (buffer[(x, y)].symbol(), fg_at(&buffer, x, y), column_of(&row(&buffer, y), "Temperature")),
        ("∗", palette(ColorScheme::AshyoDark).warning, x + 2),
        "the mark in the warning role, the label two columns past it"
    );
    run_act(&mut app, "Reset");
    assert_hides(&mut app, "∗ Temperature");
}

#[test]
fn the_title_row_runs_the_samplers_and_connection_actions() {
    let (mut app, _events) = start("settings-actions");
    let warm = json!({"temperature": 0.5}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::ChatCompletions, None, "Warm", &warm).unwrap();
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    open_settings(&mut app, Category::Samplers);
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Neutralize"], "no changes to reset");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.5".to_owned(), false));
    let reached = |app: &App| -> Vec<String> {
        app.runtime.transport_view().endpoints.into_iter().map(|endpoint| endpoint.label).collect()
    };
    wait_until(&mut app, |app| !reached(app).is_empty());
    let reached = reached(&app);
    assert!(reached.iter().all(|label| label.starts_with("127.0.0.1:")), "past the loopback: {reached:?}");
    set_field(&mut app, "Temperature", 0, "0.9");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Reset all");
    assert!(!value_of(&mut app, "Temperature", 0).1, "reset all");
    assert_shows(&mut app, "No unsaved changes.");
    run_act(&mut app, "Neutralize");
    let changes = settings(&mut app).content.changes_in(Category::Samplers).unwrap();
    assert!(changes > 0, "every sampler set to its default");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), true));
    set_field(&mut app, "Top P", 0, "0.5");
    let status = format!("{} unsaved changes.", changes + 1);
    let buffer = draw(&mut app, 120, 40);
    let (_, _, window) = box_areas(buffer.area);
    let x = (window.x..window.right())
        .find(|&x| cells(&buffer, window.y, x, window.right()).starts_with(&status))
        .unwrap_or_else(|| panic!("{status:?} not on the status row"));
    assert_eq!(fg_at(&buffer, x, window.y), P.warning, "in the warning role");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save");
    assert_eq!(app.notice, Some(Report::Notice("Saved.".to_owned())));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), false), "saved into the preset");
    open_category(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as"], "no test among the preset's actions");
    let live = |app: &mut App| {
        let (value, color) = (value_of(app, "Connection", 0).0, color_of(app, "Connection"));
        let refused = value == "Disconnected — connection refused" || value == "Disconnected — not yet checked";
        (refused && color == Some(P.error)) || (value == "Connecting" && color == Some(P.warning))
    };
    assert!(live(&mut app), "the closed endpoint's live status before a test");
    select_row(&mut app, "Connection", 0);
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Tab]);
    assert!(on_rows(&mut app), "tab offers nothing");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "nothing on the status row or in the transcript");
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        (format!("Disconnected — {}", Error::ApiKeyRequired), Some(P.error)),
        "in the error role"
    );
    settings(&mut app).content.verdict = Some(Ok(()));
    app.refresh();
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        ("Connected".to_owned(), Some(P.success)),
        "in the success role"
    );
    app.perform(Action::Set(Target::Connection("model"), json!("test/other")));
    assert!(live(&mut app), "live again on a change");
}

#[test]
fn each_request_returns_at_once_and_answers_in_its_surface() {
    let (mut app, _events) = start("never-blocks-picker");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    assert!(held.holding(), "the key returned with the listing unanswered");
    assert_eq!(held.arrived(), "/api/v1/models");
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(
        (row(&buffer, top), fg_at(&buffer, 2, top)),
        ("  Loading models...".to_owned(), P.muted),
        "the loading row"
    );
    type_text(&mut app, "model-");
    assert!(composer(&app) == "model-" && held.holding(), "keys are taken meanwhile");
    held.release();
    assert_eq!(
        dock_values(&mut app),
        ["test/model-1", "test/model-3"],
        "the rows replace it, narrowed by what was typed"
    );

    let (mut app, _events) = start("never-blocks-settings-lists");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    let gate = Gate::default();
    let providers = gate.clone();
    app.list_model_providers = Arc::new(move |_, _| {
        providers.pass();
        Ok(listed_providers())
    });
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding());
    held.arrived();
    assert_shows(&mut app, "Loading models...");
    type_text(&mut app, "three");
    held.release();
    assert_eq!(list_labels(&mut app), ["Model Three •"], "the models replace it, narrowed by what was typed");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    select_row(&mut app, "Model providers", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Loading...");
    assert_hides(&mut app, NOTHING_TO_ADD);
    gate.open();
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);

    let (mut app, _events) = start("never-blocks-test");
    let held = serve_held(koboldcpp_backend);
    new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding(), "the key returned with the test unanswered");
    assert_eq!(held.arrived(), "/api/extra/generate/stream");
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        ("Connecting".to_owned(), Some(P.warning))
    );
    press(&mut app, &[KeyCode::Up]);
    assert_ne!(settings(&mut app).current().unwrap().label, "Connection", "keys are taken meanwhile");
    held.release();
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");

    let (mut app, _events) = start("never-blocks-inspector");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspector");
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding(), "the send returned with the prompt's counts unanswered");
    assert_eq!(held.arrived(), "/api/extra/tokencount");
    let buffer = draw(&mut app, 120, 40);
    let (_, title, window) = box_areas(buffer.area);
    assert_eq!(cells(&buffer, title.y, title.x, title.right()).trim_end(), "Prompt inspector");
    assert_eq!(footer(&mut app), "esc: cancel", "no protocol while it loads");
    assert_eq!(cells(&buffer, window.y, window.x, window.right()).trim_end(), "Loading...", "the loading row");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.live().is_none(), "enter sends nothing before the prompt is there");
    held.release();
    settle(&mut app);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector stays up") };
    assert!(inspector.artifact.contains("Hi"), "{:?}", inspector.artifact);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.live().is_some(), "enter sends once it is there");

    let (mut app, _events) = start("never-blocks-open");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    command(&mut app, "/close");
    app.perform(Action::OpenChat(id.clone()));
    assert!(held.holding(), "the chat opened with its metadata unanswered");
    assert_eq!(held.arrived(), "/api/extra/true_max_context_length");
    let size = |app: &App| app.chat.as_ref().and_then(|chat| chat.status.usage).and_then(|usage| usage.size);
    assert!(shown_chat(&app).id == id && size(&app).is_none());
    type_text(&mut app, "hello");
    assert!(composer(&app) == "hello" && held.holding(), "keys are taken meanwhile");
    held.release();
    wait_until(&mut app, |app| size(app) == Some(13312));
}

#[test]
fn a_closed_surface_drops_its_answer_and_failures_are_reported() {
    let (mut app, events) = start("never-blocks-dropped");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    let id = new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    let Some(Source::Loading(request, _)) = app.dock.as_ref().map(|dock| dock.source.clone()) else {
        panic!("the picker is loading")
    };
    press(&mut app, &[KeyCode::Esc]);
    let listed =
        vec![ashyo::provider::Model { id: "late/model".to_owned(), name: "Late".to_owned(), context_length: None }];
    events.send(StreamEvent::Answered { request, answer: ashyo::runtime::Answer::Models(listed) }).unwrap();
    app.drain_events();
    assert!(app.dock.is_none() && take_report(&mut app).is_none(), "an answer for a closed dock is dropped");
    held.release();
    app.list_models = Arc::new(|_, _| panic!("a listing panicked on purpose"));
    ctrl(&mut app, 'p');
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("The model listing panicked."),
        "a panicking worker is a failed listing"
    );
    assert!(app.dock.is_none());
    assert_hides(&mut app, "Loading models...");
    command(&mut app, "/close");
    events.send(StreamEvent::Refreshed { chat_id: id.clone() }).unwrap();
    events.send(StreamEvent::RefreshFailed { chat_id: id.clone(), error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(take_report(&mut app), None, "nothing applied to a closed chat");
    let id = new_chat(&mut app);
    events.send(StreamEvent::RefreshFailed { chat_id: id, error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(
        failure(&mut app).as_deref(),
        Some(Error::ChatNotLoaded.to_string().as_str()),
        "a refresh that fails is reported on its chat"
    );

    let (mut app, events) = start("never-blocks-inspector-dropped");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspector");
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens at once") };
    let request = inspector.loading.expect("loading");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && composer(&app) == "Hi", "esc closes it meanwhile, the text stays");
    events
        .send(StreamEvent::Answered {
            request,
            answer: ashyo::runtime::Answer::Inspection(Box::new(synthetic_prompt())),
        })
        .unwrap();
    app.drain_events();
    assert!(app.boxes.is_empty(), "an answer for a closed inspector is dropped");
    held.release();
    settle(&mut app);
    let held = serve_held(|path| {
        if path.ends_with("tokencount") { (200, r#"{"value":5000}"#.to_owned()) } else { koboldcpp_backend(path) }
    });
    on_koboldcpp(&mut app, held.port);
    let tiny = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(64))]));
    app.runtime.update_chat_settings(&id, &tiny).unwrap();
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Inspector(_))));
    held.release();
    let reported = failure(&mut app);
    assert!(app.boxes.is_empty() && reported.is_some(), "a failed inspection closes the inspector and is reported");
}

#[test]
fn stopping_a_generation_returns_before_the_backend_answers_its_abort() {
    let (mut app, _events) = start("never-blocks-abort");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let request =
        Request::new(&Backend::default(), "Stub", "http://127.0.0.1:1", Vec::new(), String::new(), |_| String::new());
    let request = Some(Arc::new(request));
    app.runtime.with_chat(&id, |chat| (chat.streaming, chat.active_request) = (true, request)).unwrap();
    set_live(&mut app, Generate::Send("Hi".to_owned()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(held.holding(), "esc returned with the abort unanswered");
    while held.arrived() != "/api/extra/abort" {}
    assert_eq!(take_report(&mut app), None, "the stop was taken");
    press(&mut app, &[KeyCode::Up]);
    draw(&mut app, 80, 24);
    assert!(held.holding());
    held.release();
}

#[test]
fn a_test_learning_the_context_size_keeps_its_verdict() {
    let (mut app, _events) = start("test-learns-size");
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let answering = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicUsize::new(0));
    let (switch, count) = (Arc::clone(&answering), Arc::clone(&asked));
    let port = serve_paths(move |path| {
        if path.is_empty() {
            return (200, String::new());
        }
        if path.ends_with("true_max_context_length") {
            count.fetch_add(1, SeqCst);
            if switch.load(SeqCst) { (200, r#"{"value":13312}"#.to_owned()) } else { (500, String::new()) }
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    new_chat(&mut app);
    on_koboldcpp(&mut app, port);
    app.perform(Action::Set(Target::Connection("context_size_auto_update"), json!(false)));
    wait_until(&mut app, |_| asked.load(SeqCst) >= 1);
    answering.store(true, SeqCst);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Context size", 0).0, "None");
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Context size", 0).0, "13312", "the test learned it");
    assert_eq!(value_of(&mut app, "Connection", 0), ("Connected".to_owned(), false));
    std::thread::sleep(Duration::from_millis(300));
    app.drain_events();
    app.tick();
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected", "and keeps it past every later re-read");
}

#[test]
fn the_model_and_model_provider_rows_list_in_place() {
    let (mut app, _events) = start("settings-model-lists");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    app.list_model_providers = Arc::new(|_, _| Ok(listed_providers()));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Model One", "Auto Router", "Model Three •"], "as the model picker lists them");
    assert_eq!(box_list(&mut app).cursor, 2, "on the chat's");
    let rows = picker_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: set, esc: back");
    assert!(
        rows.iter().any(|row| row.contains("Model One  test/model-1") && row.contains("262144 context")),
        "{}",
        rows.join("\n")
    );
    type_text(&mut app, "AUTO");
    assert_eq!(list_labels(&mut app), ["Auto Router"], "typing narrows");
    assert_eq!(footer(&mut app), "enter: set, esc: clear");
    assert_eq!(search_row(&mut app), ("🔍 AUTO".to_owned(), true), "the search atop the rows pane");
    let shown = picker_box(&mut app).1;
    assert!(
        shown[0].starts_with("  Appearance    │🔍 AUTO") && shown[1].contains("│❯ Auto Router"),
        "the categories untouched, the match below:\n{}",
        shown.join("\n")
    );
    type_text(&mut app, "x");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "no model matches");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "openrouter/auto");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("openrouter/auto"));
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(list_labels(&mut app).len(), 3, "esc clears the text first");
    assert!(picker_box(&mut app).1[0].contains("│  Model One"), "and the search row goes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    app.list_models = loopback_models(serve(500, String::new()));
    press(&mut app, &[KeyCode::Enter]);
    assert_refused(&mut app, "a failed listing is reported");
    assert!(on_rows(&mut app));
    select_row(&mut app, "Model providers", 0);
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);
    assert_eq!(footer(&mut app), "enter: add, esc: back");
    choose(&mut app, "Chutes · chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "nameless"], "those not yet listed");
    choose(&mut app, "nameless");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "chutes, nameless");
    assert_eq!(acts(&mut app), ["Reset", "Remove chutes", "Remove nameless"]);
    run_act(&mut app, "Remove chutes");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "nameless");
    for provider in ["AtlasCloud · atlas-cloud", "Chutes · chutes"] {
        press(&mut app, &[KeyCode::Enter]);
        choose(&mut app, provider);
    }
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "Nothing left to add.");
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

#[test]
fn a_box_popup_opens_under_its_row_or_above_it_near_the_window_s_bottom() {
    let (mut app, _events) = start("box-popup");
    new_chat(&mut app);
    open_settings(&mut app, Category::Participants);
    select_row(&mut app, "Preset", 1);
    press(&mut app, &[KeyCode::Tab]);
    for (height, edge, below) in [(30, "╭", true), (20, "╰", false)] {
        let buffer = draw(&mut app, 80, height);
        let window = box_areas(buffer.area).2;
        let marker = (window.y..window.bottom())
            .flat_map(|y| (window.x..window.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| buffer[(x, y)].symbol() == "❯")
            .min_by_key(|&(x, _)| x);
        let (x, y) = marker.expect("the highlighted row's marker");
        assert!(row(&buffer, y).contains("Preset"), "{}", rows(&buffer).join("\n"));
        let border = if below { y + 1 } else { y - 1 };
        assert_eq!(
            buffer[(x + MARKER_WIDTH, border)].symbol(),
            edge,
            "at the row's text start, {} it:\n{}",
            if below { "under" } else { "above" },
            rows(&buffer).join("\n")
        );
    }
}

#[test]
fn a_switch_over_unsaved_changes_asks_in_a_popup() {
    let (mut app, _events) = start("settings-switch");
    app.runtime.save_library_object(Kind::SystemPrompt, None, "Terse", &Map::new()).unwrap();
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    let edit = |app: &mut App, text: &str| {
        set_field(app, "System prompt", 0, text);
        select_row(app, "Preset", 0);
    };
    let selected = value_of(&mut app, "Preset", 0).0;
    edit(&mut app, "Changed.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    assert!(on_rows(&mut app), "the selection again asks nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    let answers = ["Discard and switch", "Save then switch", "Cancel"].map(str::to_owned).to_vec();
    let detail = "Switching to Terse will discard the current changes unless you save them first.";
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(detail.to_owned()), answers));
    assert_eq!(highlighted(&app).as_deref(), Some("Discard and switch"));
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the popup's title is no subtitle");
    assert!(!note_row(&mut app).contains("Switching"), "the note describes the row");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "cancel keeps it");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "esc cancels it");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Terse");
    assert_eq!(settings(&mut app).content.settings.system_prompt, None, "discard and switch");
    edit(&mut app, "Saved first.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, selected, "save then switch");
    let cold = json!({"temperature": 0.2}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &cold).unwrap();
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    set_field(&mut app, "Temperature", 0, "0.3");
    pick(&mut app, "Preset", 0, "Cold");
    assert_eq!(
        asked(&app),
        (
            Some("Unsaved changes".to_owned()),
            Some("Switching to Cold will discard the current changes. No selected item to save into.".to_owned()),
            vec!["Discard and switch".to_owned(), "Cancel".to_owned()]
        ),
        "so no Save then switch"
    );
    press(&mut app, &[KeyCode::Tab]);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Cold");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.2".to_owned(), false));
}

#[test]
fn with_no_chat_open_the_settings_edit_the_chat_defaults() {
    let (mut app, _events) = start("settings-defaults");
    command(&mut app, "/settings");
    assert!(matches!(app.boxes.last(), Some(Surface::Settings(_))));
    assert_eq!(settings(&mut app).content.chat_id, None);
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    assert_eq!(failure(&mut app), None);
    set_field(&mut app, "Port", 0, "5009");
    assert_eq!(value_of(&mut app, "Port", 0), ("5009".to_owned(), true));
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save as");
    erase(&mut app);
    type_text(&mut app, "Nine");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.notice, Some(Report::Notice("Saved as Nine.".to_owned())));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Nine");
    press(&mut app, &[KeyCode::Esc]);
    let id = new_chat(&mut app);
    command(&mut app, "/settings");
    assert_eq!(settings(&mut app).content.chat_id, Some(id), "with a chat shown, the chat's own");
}

#[test]
fn the_appearance_rows_edit_the_preferences_in_place() {
    let (mut app, _events) = start("settings-appearance");
    reply_chat(&mut app, "Hello.");
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Right]);
    let labels: Vec<String> = (settings(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert_eq!(
        labels,
        [
            "Theme colors",
            "Reading format",
            "Show message timestamps",
            "Show message indices",
            "Show message token count",
            "Show message duration",
            "Message timing",
            "Render markdown",
            "Reasoning display",
            "Highlight dialogue",
            "Code block syntax highlighting",
        ]
    );
    assert!(settings(&mut app).content.changes_in(Category::Appearance).is_none(), "no status row");
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[x]");
    select_row(&mut app, "Show message timestamps", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[ ]", "a boolean flips on enter");
    select_row(&mut app, "Reasoning display", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Always expanded", "Always collapsed", "Only last expanded"]);
    assert_eq!(box_list(&mut app).cursor, 1);
    choose(&mut app, "Only last expanded");
    assert_eq!(value_of(&mut app, "Reasoning display", 0).0, "Only last expanded");
    select_row(&mut app, "Reading format", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Full width", "Narrow (45)", "Classic (66)", "Accessible (80)", "Fast (100)"]);
    choose(&mut app, "Classic (66)");
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 160, 40);
    assert_eq!(column_of(&row(&buffer, row_of(&buffer, "Hello.")), "Hello."), 47, "the transcript re-laid out");
}

#[test]
fn the_test_row_reads_its_endpoint_s_live_status_each_tick() {
    let (mut app, _events) = start("settings-test-row-live");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Disconnected — not yet checked", "no endpoint");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    on_koboldcpp(&mut app, port);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Disconnected — not yet checked", "never contacted");
    let label = format!("127.0.0.1:{port}");
    let _ = app.runtime.claim_endpoint(&format!("http://{label}/"), ashyo::runtime::Gate::Immediate);
    let deadline = Instant::now() + Duration::from_secs(10);
    while value_of(&mut app, "Connection", 0).0 != "Disconnected — connection refused" {
        assert!(Instant::now() < deadline, "the refusal never arrived");
        std::thread::sleep(Duration::from_millis(2));
        app.tick();
    }
    assert_eq!(color_of(&mut app, "Connection"), Some(P.error));
    let rows = &settings(&mut app).rows;
    assert_eq!(rows.last().unwrap().label, "Connection", "the category ends at the Test row");
    assert!(rows.iter().all(|row| row.label != "Endpoints" && row.label != label), "no Endpoints rows");
    for (status, read, color) in
        [(Status::Probing, "Connecting", P.warning), (Status::Connected, "Connected", P.success)]
    {
        settings(&mut app).content.transport.endpoints =
            vec![EndpointView { label: label.clone(), status, cause: None }];
        settings(&mut app).rebuild();
        assert_eq!(
            (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
            (read.to_owned(), Some(color))
        );
    }
}

fn highlight_kind(app: &mut App, kind: Kind) {
    let highlighted = |app: &mut App| {
        let library = library(app);
        library.content.kinds[library.category].key
    };
    press(app, &[KeyCode::Left]);
    for _ in 0..8 {
        press(app, &[KeyCode::Up]);
    }
    for _ in 0..8 {
        if highlighted(app) == kind {
            break;
        }
        press(app, &[KeyCode::Down]);
    }
    assert_eq!(highlighted(app), kind);
    press(app, &[KeyCode::Right]);
}

fn shown(app: &mut App) -> String {
    let library = library(app);
    library.content.shown[library.category].clone().unwrap_or_default()
}

fn right_rows(app: &mut App) -> Vec<String> {
    (picker_box(app).1.iter()).filter_map(|row| row.split('│').nth(1).map(|right| right.replace('❯', " "))).collect()
}

fn section_columns(rows: &[String], top: &str, heading: &str) -> (u16, u16, u16, bool) {
    let at = rows.iter().position(|row| row.trim() == heading).unwrap_or_else(|| panic!("no {heading:?}: {rows:?}"));
    let top_row = rows.iter().find(|row| row.trim_start().starts_with(top)).unwrap();
    let child = (rows[at + 1].chars()).position(|c| c != ' ' && c != '∗').unwrap() as u16;
    (column_of(top_row, top), column_of(&rows[at], heading), child, rows[at - 1].is_empty())
}

#[test]
fn the_settings_and_library_boxes_lay_out_sections_alike() {
    let (mut app, _events) = start("tabbed-box-sections");
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    command(&mut app, "/library");
    let library = section_columns(&right_rows(&mut app), "Connection preset", "Route");
    assert_eq!(library, (2, 2, 4, true), "the item row and the heading after the chevron, a child two in");
    press(&mut app, &[KeyCode::Esc]);
    open_settings(&mut app, Category::Appearance);
    let mut rows = right_rows(&mut app);
    open_category(&mut app, Category::Connection);
    rows.extend(right_rows(&mut app));
    let settings = section_columns(&rows, "Theme colors", "Route");
    assert_eq!(settings, library, "the settings box laid out as the library: {rows:?}");
    let provider = rows.iter().find(|row| row.contains("Provider")).unwrap();
    assert_eq!(
        (column_of(provider, "∗ "), column_of(provider, "Provider")),
        (settings.1, settings.2),
        "the override marker in an overridden child's two columns: {provider:?}"
    );
    for category in CATEGORIES.into_iter().filter(|&category| category != Category::Appearance) {
        open_category(&mut app, category);
        let rows = right_rows(&mut app);
        assert!(rows[0].contains("unsaved change") && rows[1].is_empty(), "a blank line under the status: {rows:?}");
    }
}

#[test]
fn the_chosen_tab_keeps_its_band_when_focus_leaves_it() {
    let (mut app, _events) = start("tab-stays-marked");
    for open in ["/settings", "/library"] {
        command(&mut app, open);
        for (key, on_rows) in [(KeyCode::Right, true), (KeyCode::Left, false)] {
            press(&mut app, &[key]);
            let buffer = draw(&mut app, 120, 30);
            let (_, _, window) = box_areas(buffer.area);
            let divider = (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│").unwrap();
            let tab = &buffer[(window.x, window.y)];
            let tab = (tab.symbol(), tab.bg);
            let rows = window.y..window.bottom();
            let marked: Vec<u16> = rows.clone().filter(|&y| buffer[(divider + 1, y)].symbol() == "❯").collect();
            let banded: Vec<u16> = rows.filter(|&y| buffer[(divider + 1, y)].bg == P.selected_bg).collect();
            if on_rows {
                assert_eq!(tab, (" ", P.selected_bg), "{open}: the chosen tab keeps its band, not the chevron");
                assert!(
                    marked.len() == 1 && marked == banded,
                    "{open}: the rows pane's row has both: {marked:?} {banded:?}"
                );
            } else {
                assert_eq!(tab, ("❯", P.selected_bg), "{open}: the chosen tab has both, as before");
                assert!(marked.is_empty() && banded.is_empty(), "{open}: the rows pane's row has neither");
            }
        }
        press(&mut app, &[KeyCode::Esc]);
        assert!(app.boxes.is_empty());
    }
}

#[test]
fn the_library_lists_the_kinds_over_the_item_s_rows() {
    let (mut app, _events) = start("library-box");
    command(&mut app, "/library");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "Library");
    let kinds: Vec<&str> =
        (rows.iter().take(8)).map(|row| row.split('│').next().unwrap().trim_start_matches('❯').trim()).collect();
    assert_eq!(
        kinds,
        [
            "Connection presets",
            "Sampler presets (chat)",
            "Sampler presets (text)",
            "System prompts",
            "Context templates",
            "Instruct templates",
            "Personas",
            "Characters",
        ],
        "the kinds in order"
    );
    let right: Vec<&str> = (rows.iter()).filter_map(|row| row.split('│').nth(1)).collect();
    assert!(
        right[0].starts_with("  Connection preset ") && right[0].ends_with(" Local"),
        "the row naming the item shown, where a heading's text starts: {:?}",
        right[0]
    );
    assert_eq!(right[1..3], ["", "  Route"], "a blank line under the item row, then a group heading");
    assert!(
        right[3].starts_with("    Provider ") && right[3].ends_with(" KoboldCPP"),
        "the item's fields, each its display text, two blanks in from a heading:\n{}",
        right.join("\n")
    );
    let blank = 4 + (right[4..].iter()).position(|row| row.is_empty()).unwrap();
    let next = right[blank + 1].strip_prefix("  ").unwrap();
    assert!(
        !next.starts_with(' ') && right[blank + 2].starts_with("    ") && !right[blank + 2].starts_with("     "),
        "a blank line over the next group's heading, its rows two blanks in:\n{}",
        right.join("\n")
    );
    press(&mut app, &[KeyCode::Right]);
    assert!(drawn_rows(&mut app)[0].starts_with("❯ Connection preset "), "the chevron's blank alone");
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    let labels: Vec<String> = (library(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert!(
        labels.contains(&"Account".to_owned()) && !labels.iter().any(|row| row == "API key" || row == "Credential"),
        "an account row, no key or credential row"
    );
    select_row(&mut app, "Port", 0);
    assert!(drawn_rows(&mut app).iter().any(|row| row.starts_with("❯   Port ")), "a group member highlighted");
    assert!(note_row(&mut app).starts_with("min 1 · max 65535"), "the field's note in the description rows");
    let before = (library(&mut app).category, library(&mut app).cursor);
    for c in "qhjklnirxm".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(on_rows(&mut app), "{c} asks nothing");
    }
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))), "q closes nothing");
    assert_eq!((library(&mut app).category, library(&mut app).cursor), before, "no letter moves");
    highlight_kind(&mut app, Kind::Persona);
    press(&mut app, &[KeyCode::Down]);
    let drawn = drawn_rows(&mut app);
    assert!(drawn[0].starts_with("  Persona ") && drawn[1].is_empty(), "{}", drawn.join("\n"));
    assert!(
        drawn[2].starts_with("❯ ") && !drawn[2].starts_with("❯  "),
        "↓ skips the blank line to a sibling in the item row's column:\n{}",
        drawn.join("\n")
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_item_row_chooses_the_item_shown_in_place() {
    let (mut app, _events) = start("library-items");
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    (app.runtime).save_library_object(Kind::Connection, None, "Router", values.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(library(&mut app).current().unwrap().label, "Connection preset");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Local", "Router"]);
    assert_eq!(box_list(&mut app).cursor, 0, "on the item shown");
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Local", "esc chooses nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Router");
    assert!(on_rows(&mut app) && shown(&mut app) == "Router");
    assert!((library(&mut app).rows.iter()).any(|row| row.label == "Model"), "the chosen item's fields");
    press(&mut app, &[KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right]);
    assert_eq!(shown(&mut app), "Router", "each kind keeps the item it shows");
}

#[test]
fn the_library_refuses_a_value_as_the_settings_box_does() {
    let (mut app, _events) = start("library-refusal");
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &Map::new()).unwrap();
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    set_field(&mut app, "Top A", 0, "5");
    let settings = refused(&mut app).expect("the settings box refuses it");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::TextCompletions);
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(shown(&mut app), "Cold");
    set_field(&mut app, "Top A", 0, "5");
    assert_eq!(refused(&mut app), Some(settings), "the library row's refusal");
}

#[test]
fn a_list_reads_the_same_in_every_row_and_note() {
    let router = json!({"name": "Router", "provider": "openrouter", "protocol": "chat_completions",
        "model_providers": ["cerebras", "stepfun"]});
    let (mut app, _events) = launch_on(runtime_with("list-display", json!({"connection_presets": [router]})));
    press(&mut app, &[KeyCode::Esc]);
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Router · OpenRouter · Chat Completions");
    let shown = "cerebras, stepfun";
    assert_eq!(value_of(&mut app, "Model providers", 0), (shown.to_owned(), false));
    select_row(&mut app, "Model providers", 0);
    run_act(&mut app, "Remove cerebras");
    run_act(&mut app, "Remove stepfun");
    assert_eq!(value_of(&mut app, "Model providers", 0), ("Any provider".to_owned(), true));
    let note = with_row(&mut app, "Model providers", 0, |row| row.note.clone());
    assert_eq!(note, Some(format!("Inherits: {shown}")), "the inherited list");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/library");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, shown, "the library row");
    select_row(&mut app, "Model providers", 0);
    run_act(&mut app, "Remove cerebras");
    assert!(on_rows(&mut app), "a removal closes the menu");
    run_act(&mut app, "Remove stepfun");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

#[test]
fn the_item_row_s_actions_open_in_a_popup() {
    let (mut app, _events) = start("library-toolbar");
    errors_naming("");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    assert_eq!(acts(&mut app), ["New", "Rename", "Delete"], "no Import card but on the characters");
    run_act(&mut app, "New");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("New persona".to_owned()), Some(String::new())));
    assert_eq!(footer(&mut app), "enter: save, esc: back");
    type_text(&mut app, "Ada");
    press(&mut app, &[KeyCode::Enter]);
    assert!(refused(&mut app).is_some(), "the name is taken");
    assert_eq!(field_text(&app).as_deref(), Some("Ada"), "the field stays open until a name is taken");
    erase(&mut app);
    type_text(&mut app, "Bob");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && on_rows(&mut app) && shown(&mut app) == "Bob", "the new item shown");
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Bob".to_owned())), "the name");
    erase(&mut app);
    type_text(&mut app, "Robert");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Robert");
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ITEM, Some("Robert"));
    assert_ne!(note_row(&mut app), "Robert", "the line lives in the popup");
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Robert", "enter on keep keeps it");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) != "Robert", "the first item shown");
    highlight_kind(&mut app, Kind::Character);
    assert_eq!(acts(&mut app), ["New", "Import card", "Rename", "Delete"]);
    run_act(&mut app, "Import card");
    assert_eq!(asked(&app), (Some("Import card".to_owned()), Some(CARD_PATH.to_owned()), Vec::new()));
    assert_eq!(footer(&mut app), "enter: give, esc: back");
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!((failure(&mut app), field_text(&app)), (None, Some(" ".to_owned())), "an empty path does nothing");
    erase(&mut app);
    let card = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/library-toolbar/card.json");
    let directory = card.parent().unwrap().to_str().unwrap().to_owned();
    for path in ["/nonexistent/card.png", &directory] {
        type_text(&mut app, path);
        press(&mut app, &[KeyCode::Enter]);
        let refusal = format!("No card file at {path}.");
        assert_eq!(refused(&mut app), Some(refusal.clone()), "a path naming no file is the user's to fix");
        assert_eq!(errors_naming(&refusal), 0, "a refusal is not logged");
        assert_eq!(field_text(&app).as_deref(), Some(path), "the field stays open with its text");
        erase(&mut app);
    }
    fs::write(&card, "{}").unwrap();
    fs::set_permissions(&card, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    type_text(&mut app, card.to_str().unwrap());
    press(&mut app, &[KeyCode::Enter]);
    let unreadable = failure(&mut app).expect("a file that cannot be read fails");
    assert!(unreadable.starts_with(card.to_str().unwrap()), "{unreadable}");
    assert_eq!(errors_naming(&unreadable), 1, "a failure is logged once");
    fs::remove_file(&card).unwrap();
    fs::write(&card, r#"{"name": "Nova", "description": "A star."}"#).unwrap();
    erase(&mut app);
    type_text(&mut app, card.to_str().unwrap());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(take_report(&mut app), None, "no success is reported");
    assert!(on_rows(&mut app) && shown(&mut app) == "Nova", "the imported card shown");
}

#[test]
fn an_empty_kind_reads_two_lines_over_its_new_item() {
    let (mut app, _events) = start("library-empty");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::ChatCompletions);
    let (_, rows) = picker_box(&mut app);
    let right: Vec<&str> = (rows.iter().take(4)).map(|row| row.split('│').nth(1).unwrap().trim_end()).collect();
    let (heading, empty) = ("  No sampler presets (chat)", format!("  {EMPTY}"));
    assert_eq!(
        right,
        [heading, &empty, "", &format!("❯ {NEW_ITEM}")],
        "New item in the heading column, after a blank line"
    );
    assert_eq!(acts(&mut app), ["New"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).0.as_deref(), Some("New sampler preset"), "enter runs the only action");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes a field with no menu behind it");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Warm");
    assert_eq!(
        library(&mut app).current().unwrap().label,
        "Sampler preset",
        "the item row, the highlight kept on the first row"
    );
    assert_hides(&mut app, EMPTY);
}

fn listed_providers() -> Vec<ModelProvider> {
    [("atlas-cloud", "AtlasCloud"), ("chutes", "Chutes"), ("nameless", "nameless")]
        .into_iter()
        .map(|(id, name)| ModelProvider { id: id.to_owned(), name: name.to_owned() })
        .collect()
}

#[test]
fn shutdown_closes_the_open_chat_or_reports_the_failure() {
    let (mut app, _events) = start("quit");
    let id = new_chat(&mut app);
    let runtime = Arc::clone(&app.runtime);
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(app.quit);
    drop(app);
    assert!(runtime.catalog().contains_key(&id));
    assert!(matches!(runtime.chat_view(&id), Err(Error::ChatNotLoaded)), "closed on the way out");
    let (mut app, _events) = start("shutdown-failure");
    let id = new_chat(&mut app);
    let chats = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/shutdown-failure/chats");
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.contains(&id) && app.chat.is_none(), "{message}");
    assert_eq!(app.shutdown(), Ok(()));
}

#[test]
fn quitting_while_a_send_gathers_its_metadata_exits_at_once() {
    let (mut app, _events) = start("quit-gathering");
    new_chat(&mut app);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut _filling = Vec::new();
    while let Ok(stream) = std::net::TcpStream::connect_timeout(&address, Duration::from_millis(200)) {
        _filling.push(stream);
    }
    on_koboldcpp(&mut app, address.port());
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    command(&mut app, "/quit");
    press(&mut app, &[KeyCode::Char('y')]);
    assert!(app.quit);
    let started = Instant::now();
    assert_eq!(app.shutdown(), Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1), "shut down in {:?}", started.elapsed());
}

#[test]
fn the_activity_row_focuses_the_transcript_and_selects_nothing() {
    let (mut app, _events) = start("activity-click");
    chat_with_turns(&mut app, 30);
    set_live(&mut app, Generate::Send(String::new()));
    draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(layout.activity, 2);
    for y in [layout.transcript, layout.transcript + 1] {
        app.focus = Focus::Composer;
        drag(&mut app, (10, y), (20, y));
        assert!(app.focus == Focus::Transcript && !app.selection.on && app.selected_text().is_none());
    }
    drag(&mut app, (4, 0), (10, layout.transcript + 1));
    let (_, head) = app.selection_bounds().unwrap();
    assert!(
        app.transcript.blocks.start(head.0) + head.1 < app.transcript.top + usize::from(layout.transcript),
        "the drag stays on the transcript's drawn rows"
    );
}

#[test]
fn a_persona_rename_reaches_the_built_name_of_a_parked_chat() {
    let (mut app, _events) = start("persona-rename-parked");
    let persona = settings_patch!(persona: Some("Ada".to_owned()));
    for name in [None, Some("Own")] {
        let id = new_chat(&mut app);
        app.runtime.update_chat_settings(&id, &persona).unwrap();
        if let Some(name) = name {
            app.perform(Action::RenameChat(name.to_owned()));
        }
    }
    new_chat(&mut app);
    app.perform(Action::RenamePreset(Kind::Persona, "Ada".to_owned(), "Ida".to_owned()));
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "Own", "Ida / Assistant"]);
}

#[test]
fn the_picker_opens_or_creates_chats_and_runs_their_actions() {
    let (mut app, _events) = launch("picker");
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.focus == Focus::Composer, "up at start");
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 23).is_empty() && (0..3).all(|y| row(&buffer, y).is_empty()), "with no chat only messages");
    assert_eq!(picker_box(&mut app).1[0], "  (no known chats)");
    type_text(&mut app, "q");
    assert!(!app.quit, "the box owns the keys");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Enter]);
    assert!(app.chat.is_none() && !app.boxes.is_empty(), "nothing with nothing");
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.chat.is_none(), "blanks name nothing");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "Book  club");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    let book = shown_chat(&app).id.clone();
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Book club", "created by the name, collapsed");
    command(&mut app, "/close");
    press(&mut app, &[KeyCode::Esc]);
    for name in ["Tea party", "Picnic", "Garden tea"] {
        saved_chat(&app, name);
    }
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Shall we  have\ntea?");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    ctrl(&mut app, 's');
    assert_eq!(
        picker_rows(&mut app),
        ["Tea party", "Garden tea", "Picnic", "Tea party", "Book club"],
        "newest modified first"
    );
    let (title, rows) = picker_box(&mut app);
    assert_eq!((title.as_str(), footer(&mut app).as_str()), ("Chats", "enter: open, tab: actions, esc: close"));
    assert_eq!(rows[..3], ["❯ Tea party", "  Garden tea", "  Picnic"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(
        shown_chat(&app).name() == "Garden tea" && app.boxes.is_empty() && app.focus == Focus::Composer,
        "enter opens the highlighted chat and takes the picker down"
    );
    command(&mut app, "/new");
    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    command(&mut app, "/chat");
    assert_eq!(
        picker_rows(&mut app)[..3],
        ["User / Assistant", "Garden tea", "─"],
        "the open chats pinned, the one shown last first, a temporary chat never listed"
    );
    assert!(picker(&mut app).rows().iter().all(|row| !matches!(row, Row::Chat(entry) if entry.id == temporary)));
    assert_eq!(picker_box(&mut app).1[2], format!("  {}", "─".repeat(82)));
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).cursor, 3, "the rule is stepped over");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(picker(&mut app).cursor, 1);
    type_text(&mut app, "tea");
    assert_eq!(picker_rows(&mut app), ["Garden tea", "─", "Tea party", "Tea party"], "narrowed ignoring case");
    assert_eq!(picker(&mut app).chosen().unwrap().label, "Garden tea", "the highlight stays on its chat");
    assert_eq!(footer(&mut app), "enter: open, esc: clear");
    assert_eq!(search_row(&mut app), ("🔍 tea".to_owned(), true), "the search, the cursor after it");
    assert_eq!(
        picker_box(&mut app).1[1..3],
        ["❯ Garden tea".to_owned(), format!("  {}", "─".repeat(82))],
        "the matches below"
    );
    type_text(&mut app, " x");
    assert!(picker_rows(&mut app).is_empty());
    let rows = picker_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: create, esc: clear");
    assert_eq!(rows[1], "  (nothing here says \"tea x\" — enter creates it, esc clears it)");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    assert_eq!(picker_rows(&mut app).len(), 4, "backspace widens");
    press(&mut app, &[KeyCode::Esc]);
    assert!(picker(&mut app).text.is_empty() && picker_rows(&mut app).len() == 7, "esc clears the text first");
    assert_eq!(picker_box(&mut app).1[0], "  User / Assistant", "and the search row goes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then closes");
    ctrl(&mut app, 's');
    ctrl(&mut app, 's');
    assert!(app.boxes.is_empty(), "ctrl+s closes what it opened");

    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "a chat never saved has no actions");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).chosen().unwrap().id, id, "past the rule");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, vec!["Details".to_owned(), "Delete".to_owned()]), "tab opens a menu");
    assert_eq!(picker_box(&mut app).0, "Chats", "the title reads the box's name alone");
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the menu's keys");
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).text, "", "the menu owns the keys");
    let (cursor, offset) = (picker(&mut app).cursor, picker(&mut app).offset);
    app.handle_input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 10,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!((picker(&mut app).cursor, picker(&mut app).offset), (cursor, offset), "the wheel does nothing");
    press(&mut app, &[KeyCode::Enter]);
    let rows = picker_box(&mut app).1;
    assert_eq!(footer(&mut app), "esc: back");
    let entry = &app.runtime.catalog()[&id];
    assert_eq!(
        rows[..10],
        [
            "Tea party".to_owned(),
            "Shall we have tea?".to_owned(),
            String::new(),
            "Persona: User".to_owned(),
            "Character: Assistant".to_owned(),
            "Turns: 1".to_owned(),
            format!("Size: {}", super::format::size(entry.file_size)),
            format!("Created: {}", super::format::time(entry.meta.time_created)),
            format!("Modified: {}", super::format::maybe_time(entry.meta.time_modified)),
            "Duration: —".to_owned(),
        ]
    );
    assert_eq!(super::format::duration(3903), "     1h  5m  3s", "fixed-width units");
    assert_eq!(super::format::duration(42), "            42s");
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        picker(&mut app).mode == Mode::Rows && picker(&mut app).chosen().unwrap().id == id,
        "esc returns to the rows"
    );
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    asks_delete(&mut app, "Delete Tea party?", None);
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 7, "enter on keep keeps it");
    press(&mut app, &[KeyCode::Tab, KeyCode::Esc]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "esc closes the menu");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter, KeyCode::Tab, KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 6, "enter on delete deletes it");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/close");
    let doomed = saved_chat(&app, "Doomed");
    let shown = shown_chat(&app).id.clone();
    app.perform(Action::OpenChat(doomed.clone()));
    add_user_turn(&app, &doomed, "Not saved yet");
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(
        picker_box(&mut app).1.contains(&"Turns: 1".to_owned()) && app.runtime.catalog()[&doomed].meta.turn_count == 0,
        "an open chat's details are its own, ahead of its last save"
    );
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab, KeyCode::Tab, KeyCode::Enter, KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, shown, "the shown chat deleted, the one shown before it is shown");
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))), "the picker stays up");
    assert!(app.parked.iter().all(|(chat, _)| chat.id != doomed));
    press(&mut app, &[KeyCode::Esc]);
    while app.chat.is_some() {
        command(&mut app, "/close");
    }
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.focus == Focus::Composer, "the last close opens it");
    let _ = book;
}

#[test]
fn the_chat_commands_manage_the_open_and_temporary_chats() {
    let (mut app, _events) = start("chat-commands");
    for text in ["/close", "/rename Tea"] {
        command(&mut app, text);
        assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty(), "{text}");
    }
    let first = new_chat(&mut app);
    assert!(app.boxes.is_empty() && shown_chat(&app).view.name.is_none(), "unnamed");
    for (text, usage) in
        [("/new now", "usage: /new"), ("/close now", "usage: /close"), ("/chat nope", "usage: /chat [temp]")]
    {
        command(&mut app, text);
        assert_eq!(refused(&mut app).as_deref(), Some(usage));
    }
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(refused(&mut app), None);
    assert_eq!(shown_chat(&app).view.name.as_deref(), Some("Tea time"), "collapsed, and the transcript patched");
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Tea time");
    command(&mut app, "/rename    ");
    assert!(refused(&mut app).is_some(), "a name is required");
    let second = new_chat(&mut app);
    assert!(second != first && app.parked[0].0.id == first, "the first left as it is");
    app.runtime.with_chat(&second, |chat| chat.streaming = true).unwrap();
    command(&mut app, "/close");
    assert!(refused(&mut app).is_some(), "streaming");
    assert_eq!(shown_chat(&app).id, second);
    app.runtime.with_chat(&second, |chat| chat.streaming = false).unwrap();
    command(&mut app, "/close");
    assert_eq!(shown_chat(&app).id, first, "the one shown before");

    command(&mut app, "/chat temp");
    assert!(shown_chat(&app).view.temporary);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    assert!(
        app.dock.as_ref().unwrap().rows.iter().all(|row| row.value != "/rename"),
        "the dock leaves /rename out on a temporary chat"
    );
    type_text(&mut app, "rename Tea");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        composer(&app).is_empty() && take_report(&mut app).is_none() && shown_chat(&app).view.name.is_none(),
        "typed anyway it runs nothing"
    );
    command(&mut app, "/close");
    assert!(shown_chat(&app).id == first && app.parked.is_empty(), "closed, it is gone");
    command(&mut app, "/chat temp");
    let id = new_chat(&mut app);
    assert_eq!(app.parked.len(), 1, "switching away discards it");
    assert_eq!(app.parked[0].0.id, first);

    let long = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    let offset = app.transcript.top;
    command(&mut app, "/inspector");
    set_live(&mut app, Generate::Send(String::new()));
    app.perform(Action::OpenChat(id.clone()));
    assert!(app.live().is_none());
    draw(&mut app, 80, 24);
    assert_eq!(app.layout.activity, 0, "the activity row is the shown chat's");
    let reply = add_model_turn(&app, &long, "", "");
    app.handle_event(turn_event!(Start, &long, reply.clone()));
    app.handle_event(delta(&long, &reply.id, "Once upon"));
    let parked = app.parked.iter().find(|(chat, _)| chat.id == long).unwrap();
    assert_eq!(parked.0.live.as_ref().unwrap().content, "Once upon", "it goes on");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit && app.quit_prompt.is_some(), "a generation in any chat asks");
    press(&mut app, &[KeyCode::Char('n')]);
    app.handle_event(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired });
    app.perform(Action::OpenChat(long.clone()));
    let chat = shown_chat(&app);
    assert!(chat.id == long && chat.inspector, "its state kept");
    assert!(app.transcript.top == offset && !app.transcript.pinned, "its window kept");
    assert_shows(&mut app, "  Once upon");
    let parked = app.parked.iter().find(|(chat, _)| chat.id == id).unwrap();
    assert_eq!(
        parked.0.notes.last().map(|note| &note.report),
        Some(&Report::Failure("API key is required.".to_owned())),
        "a failure in a parked chat is its transcript's row"
    );
    let mut kept = reply;
    kept.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(turn_event!(Finished, &long, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app).last().unwrap(), "Once upon a time.");
}

fn ago(app: &App, seconds: i64) -> jiff::Timestamp {
    app.wall_now() - jiff::SignedDuration::from_secs(seconds)
}

fn send_all(app: &mut App, texts: &[&str]) {
    for text in texts {
        command(app, text);
    }
}

fn alt_h(app: &mut App) {
    chord(app, KeyCode::Char('h'), KeyModifiers::ALT);
}

fn dock_rows(app: &mut App) -> Vec<String> {
    settle(app);
    let buffer = draw(app, 80, 24);
    let top = app.layout.dock_top();
    (top..top + app.layout.dock).map(|y| row(&buffer, y)).collect()
}

fn dock_values(app: &mut App) -> Vec<String> {
    settle(app);
    let dock = app.dock.as_ref().expect("the dock is up");
    dock.rows.iter().map(|row| row.value.clone()).collect()
}

#[test]
fn the_history_lists_each_text_once_newest_first_with_ages() {
    let (mut app, _events) = start("history");
    send_all(&mut app, &["hello", "/keys"]);
    press(&mut app, &[KeyCode::Esc]);
    send_all(&mut app, &["  hello  ", "/nope", "   "]);
    let held: Vec<&str> = app.history.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(held, ["/nope", "hello", "/keys"], "one per text, trimmed, blanks skipped");
    let age = |seconds: i64| super::completion::entry_age(ago(&app, seconds), app.wall_now());
    assert_eq!(
        [age(0), age(9), age(10), age(59), age(60), age(3599), age(3600), age(86_399), age(86_400), age(365 * 86_400)],
        ["now", "now", "10s", "59s", "1m", "59m", "1h", "23h", "1d", "1y"]
    );
}

#[test]
fn a_history_failure_is_reported_once_until_a_write_succeeds() {
    let (mut app, _events) = start("history-failure");
    errors_naming("");
    new_chat(&mut app);
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/history-failure/history.jsonl");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let reports = |app: &App| shown_chat(app).notes.iter().map(|note| note.report.clone()).collect::<Vec<_>>();
    command(&mut app, "/inspector");
    let [Report::Failure(text)] = &reports(&app)[..] else { panic!("the failure is shown: {:?}", reports(&app)) };
    let text = text.clone();
    assert!(text.starts_with("input history: "), "{text}");
    assert_eq!(errors_naming(&text), 1, "and logged");
    command(&mut app, "/inspector");
    assert_eq!((reports(&app).len(), errors_naming(&text)), (1, 1), "a repeat is dropped");
    fs::remove_dir(&file).unwrap();
    command(&mut app, "/inspector");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    command(&mut app, "/inspector");
    assert_eq!((reports(&app).len(), errors_naming(&text)), (2, 2), "a write that succeeded clears it");
}

#[test]
fn up_and_down_walk_the_history_from_an_empty_composer() {
    let (mut app, _events) = start("history-walk");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "", "nothing to recall");
    send_all(&mut app, &["first", "second\nline", "third"]);
    for (keys, text, why) in [
        (&[KeyCode::Up][..], "third", "up recalls the newest"),
        (
            &[KeyCode::Up, KeyCode::Up, KeyCode::Up],
            "first",
            "an entry recalled whole; the oldest takes the press and stays",
        ),
        (&[KeyCode::Down, KeyCode::Down], "third", "down walks back"),
        (&[KeyCode::Down, KeyCode::Down], "", "past the newest empties the composer, and stays empty"),
    ] {
        press(&mut app, keys);
        assert_eq!(composer(&app), text, "{why}");
    }
    assert_eq!(app.recall, None, "once emptied, the walk ended");
    press(&mut app, &[KeyCode::Up]);
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "", "a recall is a step");
    press(&mut app, &[KeyCode::Up]);
    type_text(&mut app, "!");
    press(&mut app, &[KeyCode::Up]);
    assert!(composer(&app) == "third!" && app.recall.is_none(), "an edit ends the walk");
    command(&mut app, "fourth");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "fourth", "a send ends the walk and leads it");
    to_transcript(&mut app);
    app.composer.take();
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "", "only with the composer focused");
}

#[test]
fn alt_h_opens_the_history_dock_filtered_by_the_composer() {
    let (mut app, _events) = start("history-dock");
    alt_h(&mut app);
    assert!(app.dock.is_none(), "no entry, no dock");
    let history = app.runtime.history();
    for (text, seconds) in [
        ("an old one", 400 * 86_400),
        ("two\nlines", 3 * 86_400),
        ("hours", 7 * 3600),
        ("minutes", 180),
        ("seconds", 42),
        ("just now", 2),
    ] {
        history.append(text, ago(&app, seconds), 1000).unwrap();
    }
    to_transcript(&mut app);
    alt_h(&mut app);
    assert!(app.dock.is_none(), "only with the composer focused");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    alt_h(&mut app);
    assert_eq!(
        dock_rows(&mut app),
        [
            "❯ just now                                                                 now",
            "  seconds                                                                  42s",
            "  minutes                                                                   3m",
            "  hours                                                                     7h",
            "  two lines                                                                 3d",
            "  an old one                                                                1y",
        ],
        "read again from the file, newest first, each on one line with its age"
    );
    type_text(&mut app, "ES");
    assert_eq!(dock_values(&mut app), ["minutes", "two\nlines"], "a substring, any case");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Down]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 1);
    press(&mut app, &[KeyCode::Enter]);
    assert!(composer(&app) == "two\nlines" && app.dock.is_none(), "enter puts the entry in the composer");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "ES", "a step");
    alt_h(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "minutes", "tab takes the row and keeps the dock");
    assert_eq!(dock_values(&mut app), ["minutes"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "minutes");
    replace(&mut app, "zzz");
    alt_h(&mut app);
    assert!(app.dock.is_none(), "nothing holds the text");
}

fn serve(status: u16, body: String) -> u16 {
    serve_paths(move |_| (status, body.clone()))
}

fn serve_paths(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let answer = Arc::clone(&answer);
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(&stream);
                let mut line = String::new();
                let _ = std::io::BufRead::read_line(&mut reader, &mut line);
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                let mut length = 0;
                loop {
                    line.clear();
                    let read = std::io::BufRead::read_line(&mut reader, &mut line).unwrap_or(0);
                    if read == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let (status, body) = answer(&path);
                let head =
                    format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = std::io::Write::write_all(&mut stream, head.as_bytes());
                let _ = std::io::Write::write_all(&mut stream, body.as_bytes());
            });
        }
    });
    port
}

#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Gate {
    fn pass(&self) -> bool {
        let (open, opened) = &*self.0;
        let open = open.lock().unwrap();
        let (open, _) = opened.wait_timeout_while(open, Duration::from_secs(5), |open| !*open).unwrap();
        *open
    }

    fn open(&self) {
        let (open, opened) = &*self.0;
        *open.lock().unwrap() = true;
        opened.notify_all();
    }
}

struct Held {
    port: u16,
    gate: Gate,
    arrivals: mpsc::Receiver<String>,
    waited_out: Arc<std::sync::atomic::AtomicBool>,
}

impl Held {
    fn arrived(&self) -> String {
        self.arrivals.recv_timeout(Duration::from_secs(10)).expect("a request arrives")
    }

    fn holding(&self) -> bool {
        !self.waited_out.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn release(&self) {
        self.gate.open();
    }
}

fn serve_held(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Held {
    let gate = Gate::default();
    let (arrive, arrivals) = mpsc::channel();
    let arrive = Mutex::new(arrive);
    let waited_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (held, flag) = (gate.clone(), Arc::clone(&waited_out));
    let port = serve_paths(move |path| {
        if path.is_empty() {
            return (200, String::new());
        }
        let _ = arrive.lock().unwrap().send(path.to_owned());
        if !held.pass() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        answer(path)
    });
    Held { port, gate, arrivals, waited_out }
}

fn koboldcpp_backend(path: &str) -> (u16, String) {
    if path.ends_with("true_max_context_length") {
        (200, r#"{"value":13312}"#.to_owned())
    } else {
        (200, "data: [DONE]\n\n".to_owned())
    }
}

fn on_koboldcpp(app: &mut App, port: u16) {
    let id = shown_chat(app).id.clone();
    let connection = json!({"address": "127.0.0.1", "port": port});
    let patch = settings_patch!(
        connection_preset: Some(Some("Local".to_owned())),
        connection_overrides: connection.as_object().unwrap().clone(),
    );
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
}

fn loopback_models(port: u16) -> ListModels {
    Arc::new(move |runtime, listing| {
        let mut config = runtime.config();
        let provider = (config.providers.iter_mut()).find(|provider| provider.key == openrouter::KEY).unwrap();
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        let chat = match listing {
            Listing::Chat(id) => runtime.with_chat(id, |chat| chat.clone())?,
            Listing::Defaults => {
                let mut chat = ashyo::chat::Chat::new(None);
                chat.state = config.defaults.clone();
                chat
            }
            Listing::Preset(name) => {
                let mut chat = ashyo::chat::Chat::new(None);
                let patch = settings_patch!(connection_preset: Some(Some(name.clone())));
                chat.update_settings(&mut config.clone(), &patch)?;
                chat
            }
        };
        ashyo::runtime::Connection::new(runtime, &chat, &config)?.list_models()
    })
}

const MODELS: &str = r#"{"data":[
    {"id":"test/model-1","name":"Model One","context_length":1000000,"top_provider":{"context_length":262144}},
    {"id":"openrouter/auto","name":"Auto Router"},
    {"id":"test/model-3","name":"Model Three","context_length":8192}
]}"#;

const STUB_ACCOUNT: &str = "Stub";

fn on_openrouter(app: &mut App, model: &str) {
    let id = shown_chat(app).id.clone();
    let credential = json!({"type": "api_key", "api_key": "stub-key"});
    app.runtime.set_credential(openrouter::KEY, STUB_ACCOUNT, credential).unwrap();
    let connection = json!({"model": model, "account": STUB_ACCOUNT}).as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
}

#[test]
fn the_model_picker_lists_narrows_and_sets_the_chats_model() {
    let (mut app, _events) = start("model-picker");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    assert_eq!(
        dock_rows(&mut app),
        [
            "❯ Model One      test/model-1                                   262144 context",
            "  Auto Router    openrouter/auto",
            "  Model Three •  test/model-3                                     8192 context",
        ],
        "the name, the chat's marked, its id, and its context when known"
    );
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "", "tab takes no model");
    for (typed, listed, why) in [
        ("AUTO", vec!["openrouter/auto"], "by name or id, any case"),
        ("model-", vec!["test/model-1", "test/model-3"], "narrowed"),
    ] {
        replace(&mut app, typed);
        assert_eq!(dock_values(&mut app), listed, "{why}");
    }
    type_text(&mut app, "x");
    assert_eq!(dock_rows(&mut app), ["  no model matches"], "up with no row");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Down, KeyCode::Enter]);
    assert!(app.dock.is_none() && composer(&app).is_empty(), "enter sets the model and empties the composer");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-3"));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "model-", "the emptying a step");
    clear(&mut app);
    command(&mut app, "/model");
    assert_eq!(dock_values(&mut app).len(), 3, "a bare /model opens it too");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(app.dock.is_none() && shown_chat(&app).status.model.as_deref() == Some("test/model-3"), "esc closes it");
    type_text(&mut app, "draft");
    ctrl(&mut app, 'p');
    assert!(app.dock.is_none(), "ctrl+p only from an empty composer");
    app.composer.take();
    to_transcript(&mut app);
    ctrl(&mut app, 'p');
    assert!(app.dock.is_none(), "and with the composer focused");
    command(&mut app, "/model");
    settle(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-1"));
    assert_eq!(app.history[0].text, "/model", "the command is recorded; the chord is not");
    command(&mut app, "/model some/unlisted-model");
    assert!(app.dock.is_none() && composer(&app).is_empty());
    assert_eq!(
        row(&draw(&mut app, 80, 24), 23),
        "User / Assistant · openrouter/some/unlisted-model",
        "a model named is set outright"
    );
    command(&mut app, "/model two words");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /model <id>"));
}

struct Errors(Mutex<Vec<String>>);

static ERRORS: Errors = Errors(Mutex::new(Vec::new()));

impl log::Log for Errors {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() == log::Level::Error
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn errors_naming(text: &str) -> usize {
    if log::set_logger(&ERRORS).is_ok() {
        log::set_max_level(log::LevelFilter::Error);
    }
    ERRORS.0.lock().unwrap().iter().filter(|entry| entry.contains(text)).count()
}

#[test]
fn a_refusal_is_shown_unlogged_and_a_failure_logged_once() {
    let (mut app, _events) = start("failure-classification");
    errors_naming("");
    ctrl(&mut app, 'p');
    assert_eq!(failure(&mut app).as_deref(), Some(NO_CHAT));
    for text in ["/model", "/model test/model-1"] {
        command(&mut app, text);
        assert_eq!(refused(&mut app).as_deref(), Some(NO_CHAT));
    }
    let id = new_chat(&mut app);
    let send = |app: &mut App| {
        command(app, "Hi");
        wait_until(app, |app| app.live().is_none());
    };
    let inspect = |app: &mut App| {
        command(app, "/inspector");
        command(app, "Hi");
        settle(app);
        command(app, "/inspector");
    };
    let refused = |app: &mut App, path: &str, refusal: &str| {
        assert_eq!(failure(app).as_deref(), Some(refusal), "{path}");
        assert_eq!(errors_naming(refusal), 0, "{path}: a refusal is not logged");
    };
    let no_provider = "Choose a connection provider first.";
    send(&mut app);
    refused(&mut app, "a send", no_provider);
    inspect(&mut app);
    refused(&mut app, "an inspection", no_provider);
    command(&mut app, "/model");
    refused(&mut app, "/model", no_provider);
    let local = settings_patch!(connection_preset: Some(Some("Local".to_owned())));
    app.runtime.update_chat_settings(&id, &local).unwrap();
    command(&mut app, "/model");
    refused(&mut app, "/model", "Model picker is not available for provider \"KoboldCPP\".");

    let failed = |app: &mut App, path: &str, failure_text: &str| {
        assert_eq!(failure(app).as_deref(), Some(failure_text), "{path}");
        assert_eq!(errors_naming(failure_text), 1, "{path}: a failure is logged once");
    };
    on_koboldcpp(&mut app, serve(500, String::new()));
    let size = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(4096))]));
    app.runtime.update_chat_settings(&id, &size).unwrap();
    send(&mut app);
    failed(&mut app, "a send", "Model detection failed.");
    command(&mut app, "/inspector");
    command(&mut app, "Hi");
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens") };
    let request = inspector.loading.unwrap();
    let source = std::io::Error::other("the disk is gone");
    app.handle_event(StreamEvent::Refused { request, error: Error::Io { path: "inspection".into(), source } });
    failed(&mut app, "an inspection", "inspection: the disk is gone");
    command(&mut app, "/inspector");
    on_openrouter(&mut app, "test/model-1");
    app.list_models = loopback_models(serve(500, String::new()));
    command(&mut app, "/model");
    failed(&mut app, "/model", "Model listing failed.");
    assert!(app.dock.is_none());
}

fn tree(app: &mut App) -> &mut Tree {
    match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => tree,
        _ => panic!("the turn tree is open"),
    }
}

fn tree_box(app: &mut App) -> (String, Vec<String>) {
    let (title, mut rows) = box_at(app, 120, 30);
    rows.remove(0);
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    (title, rows)
}

fn forked_chat(app: &mut App) -> (String, Vec<String>) {
    let id = app.runtime.create_chat(None);
    let mut turns = Vec::new();
    let user = |app: &App, text: &str| add_user_turn(app, &id, text).id;
    let model = |app: &App, text: &str| add_model_turn(app, &id, text, "").id;
    turns.push(user(app, "first question"));
    turns.push(model(app, "first answer"));
    turns.push(user(app, "second question"));
    turns.push(model(app, "second answer"));
    app.runtime.switch_leaf(&id, Some(&turns[2])).unwrap();
    turns.push(model(app, "second answer again"));
    app.runtime.switch_leaf(&id, Some(&turns[1])).unwrap();
    turns.push(user(app, "other question"));
    turns.push(model(app, "other answer"));
    app.perform(Action::OpenChat(id.clone()));
    (id, turns)
}

const TREE_ROWS: [&str; 5] = [
    "    chat",
    "    user: first question",
    "  ▶ assistant: first answer",
    "    user: other question",
    "❯   assistant: other answer",
];

fn tree_colors(app: &mut App) -> Vec<(Color, bool)> {
    let rows = tree_box(app).1;
    let buffer = draw(app, 120, 30);
    let (_, _, window) = box_areas(buffer.area);
    (rows.iter().zip(window.y + 1..))
        .map(|(row, y)| {
            let name = row.chars().position(|c| c.is_alphabetic() || c == '[').unwrap() as u16;
            let last = row.chars().count() as u16 - 1;
            (fg_at(&buffer, window.x + name, y), fg_at(&buffer, window.x + last, y) == P.muted)
        })
        .collect()
}

#[test]
fn the_tree_draws_a_row_a_turn_folded_at_forks_and_muted_off_the_path() {
    let (mut app, _events) = start("tree-rows");
    let flat = app.runtime.create_chat(None);
    for n in 0..2 {
        add_user_turn(&app, &flat, &format!("question {n}"));
        add_model_turn(&app, &flat, &format!("answer {n}"), "");
    }
    app.perform(Action::OpenChat(flat));
    command(&mut app, "/tree");
    assert_eq!(footer(&mut app), "enter: switch, esc: close");
    assert_eq!(
        tree_box(&mut app),
        (
            "Turn tree".to_owned(),
            [
                "    chat",
                "    user: question 0",
                "    assistant: answer 0",
                "    user: question 1",
                "❯   assistant: answer 1"
            ]
            .map(str::to_owned)
            .to_vec()
        ),
        "a chat that never went back: one flat list, without glyphs or connectors, no arrow in the title"
    );
    assert_eq!(box_at(&mut app, 120, 30).1[0], " All   Active branch", "the tab bar atop the list");
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    command(&mut app, "/tree");
    assert_eq!(
        tree_box(&mut app).1,
        ["    chat", "    user: question 0", "❯ ▶ assistant: answer 0"],
        "the leaf with one child a fork, nothing below it"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[2..],
        ["❯ ▼ assistant: answer 0", "    └─ user: question 1", "       assistant: answer 1"],
        "its child a last branch, its reply indented by three blanks"
    );
    press(&mut app, &[KeyCode::Esc]);
    forked_chat(&mut app);
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "the fork at the first answer folded, its glyph on its own row");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(footer(&mut app), "enter: switch, → open, esc: close");
    press(&mut app, &[KeyCode::Right]);
    let rows = tree_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: switch, ← close, esc: close");
    assert_eq!(
        rows,
        [
            "    chat",
            "    user: first question",
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    user: other question",
            "    assistant: other answer",
        ],
        "the branch beneath the fork before the main line, the fork inside it folded"
    );
    let (user, assistant, muted) = ((P.user, false), (P.assistant, false), (P.muted, true));
    assert_eq!(
        tree_colors(&mut app),
        [muted, user, assistant, muted, muted, user, assistant],
        "the active path in its role colors, the branch muted"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[3..6],
        ["❯ ▼ ├─ user: second question", "    │  ├─ assistant: second answer", "    │  assistant: second answer again"],
        "a fork inside a branch: its own glyph, the outer depth's rail carried"
    );
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[2..],
        [
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    └─ user: other question",
            "       assistant: other answer",
        ],
        "a fork at the path's end: every child a branch, the last one closing"
    );
    assert_eq!(tree_colors(&mut app)[3..], [muted; 4], "nothing past the leaf on the active path");
    press(&mut app, &[KeyCode::Esc]);
    let drawn = app.runtime.create_chat(None);
    add_user_turn(&app, &drawn, "an older start");
    app.runtime.switch_leaf(&drawn, None).unwrap();
    add_user_turn(&app, &drawn, "show me a markdown table");
    let table = add_model_turn(&app, &drawn, "Here is a simple Markdown table", "").id;
    add_user_turn(&app, &drawn, "| Name | Age | Profession |");
    add_model_turn(&app, &drawn, "Great, you've created a table", "");
    app.runtime.switch_leaf(&drawn, Some(&table)).unwrap();
    add_user_turn(&app, &drawn, "Write some bold and italic text");
    add_model_turn(&app, &drawn, "Sure! Here's some **bold** text", "");
    app.perform(Action::OpenChat(drawn));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(
        box_at(&mut app, 54, 30).1[1..6],
        [
            "  ▶ chat",
            "    user: show me a markdown table",
            "❯ ▶ assistant: Here is a simple M…",
            "    user: Write some bold and ita…",
            "    assistant: Sure! Here's some …",
        ],
        "the design's collapsed drawing"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        box_at(&mut app, 54, 30).1[1..8],
        [
            "  ▶ chat",
            "    user: show me a markdown table",
            "❯ ▼ assistant: Here is a simple M…",
            "    ├─ user: | Name | Age | Profe…",
            "    │  assistant: Great, you've c…",
            "    user: Write some bold and ita…",
            "    assistant: Sure! Here's some …",
        ],
        "the design's expanded drawing"
    );
}

enum After {
    Cursor(usize),
    Rows(&'static [&'static str]),
    Len(usize),
    View(TreeView),
}

#[test]
fn every_key_of_the_tree_moves_folds_narrows_and_acts() {
    let (mut app, _events) = start("tree-keys");
    forked_chat(&mut app);
    command(&mut app, "/tree");
    use After::*;
    for (keys, after, why) in [
        (&[][..], Cursor(4), "the highlight opens on the leaf"),
        (&[KeyCode::Up], Cursor(3), "up"),
        (&[KeyCode::Up], Cursor(2), "up stops on a reply"),
        (&[KeyCode::Up, KeyCode::Up, KeyCode::Up], Cursor(0), "and on the chat row, where it stays"),
        (&[KeyCode::Down, KeyCode::Down], Cursor(2), "down stops on every row"),
        (&[KeyCode::End], Cursor(4), "end: the last row"),
        (&[KeyCode::Home], Cursor(0), "home: the first"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Right], Len(7), "right on ▶ shows the fork's branches"),
        (&[KeyCode::Right], Len(7), "right on ▼ does nothing"),
        (&[KeyCode::Down, KeyCode::Right], Len(8), "right on the fork inside them"),
        (&[KeyCode::Left], Len(7), "left on ▼ hides them"),
        (&[KeyCode::Left], Len(7), "left on ▶ does nothing"),
        (&[KeyCode::Home, KeyCode::Right], Len(7), "nor right on a row without a glyph"),
        (&[KeyCode::Left], Len(7), "nor left"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Left, KeyCode::End], Rows(&TREE_ROWS), "left folds the fork back"),
        (&[KeyCode::Tab], View(TreeView::ActiveBranch), "tab: the active branch"),
        (
            &[],
            Rows(&[
                "    chat",
                "    user: first question",
                "    assistant: first answer",
                "    user: other question",
                "❯   assistant: other answer",
            ]),
            "only the path, without forks or glyphs, its text where it stood",
        ),
        (&[KeyCode::Tab], View(TreeView::All), "tab: back to all"),
        (&[KeyCode::BackTab], View(TreeView::ActiveBranch), "shift+tab toggles too"),
        (&[KeyCode::BackTab], View(TreeView::All), "and back"),
    ] {
        press(&mut app, keys);
        match after {
            Cursor(at) => assert_eq!(tree(&mut app).cursor, at, "{why}"),
            Rows(rows) => assert_eq!(tree_box(&mut app).1, rows, "{why}"),
            Len(len) => assert_eq!(tree_box(&mut app).1.len(), len, "{why}"),
            View(view) => assert_eq!(tree(&mut app).view, view, "{why}"),
        }
    }
    chord(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_text(&mut app, "SECOND");
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 SECOND", "  (nothing here says \"SECOND\" — esc clears it)"],
        "a turn off the path is not searched on the active branch"
    );
    press(&mut app, &[KeyCode::Tab]);
    let rows = tree_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: switch, esc: clear");
    type_text(&mut app, " answer again");
    let buffer = draw(&mut app, 30, 20);
    let (title, (window, below)) = (box_areas(buffer.area).1, app.box_content());
    let row = |y: u16| cells(&buffer, y, title.x, title.right()).trim_end().to_owned();
    assert_eq!(
        [row(title.y), row(window.y), row(window.y + 1), row(below.y + 1)],
        ["Turn tree", " All   Active bra…", "🔍 … answer again", "enter: switch, es…"],
        "a narrow box cuts the tabs, the search from the left beneath them, and the keys; its title stays the name"
    );
    press(&mut app, &[KeyCode::Backspace; 13]);
    assert_eq!(
        rows,
        [
            "🔍 SECOND",
            "❯   chat",
            "    user: first question",
            "    assistant: first answer",
            "  ▼ user: second question",
            "    ├─ assistant: second answer",
            "    assistant: second answer again",
        ],
        "the matches with the rows above them; the highlight's row gone, the first row"
    );
    press(&mut app, &[KeyCode::Backspace; 6]);
    let (_, rows) = tree_box(&mut app);
    assert!(rows[0] == "❯   chat" && rows.len() == 5, "the highlight kept");
    type_text(&mut app, "question");
    assert_eq!(
        tree_box(&mut app).1[3..],
        ["  ▼ assistant: first answer", "    ├─ user: second question", "    user: other question"],
        "a match in a folded branch shows its fork open"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[2], "  ▶ assistant: first answer", "clearing the search folds it back");
    type_text(&mut app, "again");
    assert_eq!(search_row(&mut app), ("🔍 again".to_owned(), true), "the search, the cursor after it");
    assert_eq!(
        tree_box(&mut app).1,
        [
            "🔍 again",
            "❯   chat",
            "    user: first question",
            "    assistant: first answer",
            "    user: second question",
            "    assistant: second answer again"
        ],
        "a reply's words find it"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(tree(&mut app).search.is_empty() && tree_box(&mut app).1.len() == 5, "esc clears the search");
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "  keep ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[4], "❯   [keep] assistant: other answer", "a reply labeled");
    type_text(&mut app, "kee");
    assert_eq!(
        tree_box(&mut app).1,
        [
            "🔍 kee",
            "    chat",
            "    user: first question",
            "    assistant: first answer",
            "    user: other question",
            "❯   [keep] assistant: other answer"
        ],
        "the label is searched"
    );
    press(&mut app, &[KeyCode::Esc]);
    let long = app.runtime.create_chat(None);
    for n in 0..20 {
        add_user_turn(&app, &long, &format!("question {n}"));
        add_model_turn(&app, &long, &format!("answer {n}"), "");
        add_model_turn(&app, &long, &format!("answer {n} continued"), "");
    }
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::OpenChat(long));
    command(&mut app, "/tree");
    let window = |app: &mut App| box_at(app, 80, 24).1;
    assert_eq!(window(&mut app).last().unwrap(), "❯   assistant: answer 19 continued", "the leaf");
    press(&mut app, &[KeyCode::PageUp, KeyCode::PageUp]);
    assert!(window(&mut app).last().unwrap().starts_with("❯"), "dragged up to the window's last row");
    press(&mut app, &[KeyCode::PageDown]);
    assert!(window(&mut app)[1].starts_with("❯"), "dragged down to its first, under the tab bar");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "esc with nothing typed closes");
    press(&mut app, &[KeyCode::Esc, KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty() && transcript(&app).is_empty(), "the chat row starts over; no greetings, no path");
}

#[test]
fn a_switch_from_the_tree_makes_the_turn_the_leaf() {
    let (mut app, _events) = start("tree-switch");
    let (id, turns) = forked_chat(&mut app);
    mark(&mut app, 0);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes the box");
    assert_eq!(transcript(&app), ["first question", "first answer"], "the path ends at the reply");
    assert!(shown_chat(&app).mark.is_none() && app.transcript.pinned, "the mark back on the newest");
    on_koboldcpp(&mut app, serve(500, String::new()));
    command(&mut app, "third question");
    wait_until(&mut app, |app| app.live().is_none());
    take_report(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "    chat",
            "    user: first question",
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    ├─ user: other question",
            "    │  assistant: other answer",
            "    user: third question",
        ],
        "the next message a child of the reply switched on"
    );
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(transcript(&app), ["first question"], "a user turn switched on is left last");
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Right, KeyCode::End, KeyCode::Enter]);
    assert!(shown_chat(&app).live.as_ref().unwrap().switched);
    let stray = app.runtime.turn_view(&id, &turns[3]).unwrap();
    app.handle_event(turn_event!(Stopped, &id, stray));
    assert!(shown_chat(&app).live.is_none());
    assert_eq!(transcript(&app), ["first question", "first answer", "third question"]);
}

#[test]
fn the_chat_row_starts_the_chat_over_beside_its_old_tree() {
    let (mut app, _events) = start("tree-restart");
    let id = app.runtime.create_chat(None);
    app.runtime.update_chat_settings(&id, &settings_patch!(character: Some("Aria".to_owned()))).unwrap();
    add_user_turn(&app, &id, "question");
    add_model_turn(&app, &id, "answer", "");
    app.perform(Action::OpenChat(id));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a restart closes the box");
    assert_eq!(transcript(&app), ["Hi."], "the greetings, as a new chat gets them");
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, ["  ▶ chat", "❯   assistant: Hi."], "the root a fork, its glyph on the chat row");
    press(&mut app, &[KeyCode::Up, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "❯ ▼ chat",
            "    ├─ assistant: Hi.",
            "    │  user: question",
            "    │  assistant: answer",
            "    assistant: Hi."
        ],
        "the old tree kept, the new greeting the root's other child"
    );
}

#[test]
fn a_move_past_a_shared_turn_reads_back_its_copies() {
    let (mut app, _events) = start("tree-move-shared");
    let (_, turns) = forked_chat(&mut app);
    mark(&mut app, 2);
    act(&mut app, "Move up");
    assert_eq!(
        (transcript(&app), shown_chat(&app).marked()),
        (
            vec![
                "first question".to_owned(),
                "other question".to_owned(),
                "first answer".to_owned(),
                "other answer".to_owned()
            ],
            Some(1)
        ),
        "the path re-read with its copies, the mark going along"
    );
    let shown: Vec<&str> = shown_chat(&app).turns().iter().map(|turn| turn.id.as_str()).collect();
    assert!(!shown.contains(&turns[1].as_str()) && !shown.contains(&turns[5].as_str()), "the copies' ids: {shown:?}");
}

fn saved_label(id: &str, turn: &str) -> Option<String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/tree-label/chats");
    let turns = parse_messages(&fs::read_to_string(root.join(id).join("messages.jsonl")).unwrap()).unwrap();
    turns.into_iter().find(|saved| saved.id == turn).unwrap().label
}

#[test]
fn a_label_is_given_in_a_popup_at_its_row_and_an_empty_one_clears_it() {
    let (mut app, _events) = start("tree-label");
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'l');
    assert!(popup(&app).is_none(), "the root has no turn to label");
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'l');
    assert_eq!(popup(&app).unwrap().field.as_ref().unwrap().text(), "", "an unlabeled turn's popup opens empty");
    press(&mut app, &[KeyCode::Enter]);
    assert!(popup(&app).is_none(), "enter on nothing closes it");
    assert_eq!(saved_label(&id, &turns[0]), None, "and saves nothing");
    ctrl(&mut app, 'l');
    type_text(&mut app, "startx");
    press(&mut app, &[KeyCode::Backspace]);
    chord(&mut app, KeyCode::Char('Q'), KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [startQ] user: first question", "the label before the role");
    ctrl(&mut app, 'l');
    assert_eq!(
        tree_box(&mut app).1[2..],
        [
            format!("  ╭─ Label {}╮", "─".repeat(LABEL_LIMIT - 6)),
            format!("  │ startQ{} │", " ".repeat(LABEL_LIMIT - 6)),
            format!("  ╰{}╯", "─".repeat(LABEL_LIMIT + 2)),
        ],
        "the popup holding the label, drawn under the highlighted row"
    );
    assert_eq!(footer(&mut app), "enter: save, esc: back", "the keys the field's");
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && !app.boxes.is_empty(), "esc closes the popup");
    assert_eq!(tree_box(&mut app).1[1], "❯   [startQ] user: first question", "and keeps the label");
    assert_eq!(saved_label(&id, &turns[0]).as_deref(), Some("startQ"));
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    app.paste("  opening ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question", "new text replaces it");
    assert_eq!(saved_label(&id, &turns[0]).as_deref(), Some("opening"));
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, &"x".repeat(LABEL_LIMIT));
    let buffer = draw(&mut app, 200, 30);
    let longest = format!("│ {} │", "x".repeat(LABEL_LIMIT));
    assert!(
        row(&buffer, row_of(&buffer, "│ xxx")).contains(&longest),
        "the field exactly as wide as the longest label:\n{}",
        rows(&buffer).join("\n")
    );
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Enter]);
    let too_long = format!("Label is {} characters; at most {LABEL_LIMIT} are allowed.", LABEL_LIMIT + 1);
    assert_eq!(refused(&mut app), Some(too_long), "too long, the popup open");
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ Label is {}", LABEL_LIMIT + 1));
    assert!(row(&buffer, at - 1).contains("│ x "), "under the field's wrapped last x:\n{}", rows(&buffer).join("\n"));
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, at), "Label is"), at), P.error);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question");
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   user: first question", "blank text clears the label");
    assert_eq!(saved_label(&id, &turns[0]), None, "from the saved chat too");
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    let buffer = draw(&mut app, 80, 16);
    let (content, below) = app.box_content();
    let shown = |from: u16, to: u16| -> Vec<String> {
        (from..to).map(|y| cells(&buffer, y, below.x, below.right()).trim_end().to_owned()).collect()
    };
    assert_eq!(
        shown(below.y, below.bottom()),
        ["─".repeat(usize::from(below.width)), "enter: save, esc: back".to_owned()],
        "a popup on the last row never covers the footer"
    );
    assert_eq!(
        (shown(content.y, content.bottom()).iter())
            .filter_map(|row| row.trim_start().chars().next())
            .collect::<String>(),
        "Ac╭│╰❯",
        "it opens above its row, beneath the tab bar"
    );
    let buffer = draw(&mut app, 60, 16);
    let content = app.box_content().0;
    assert!(usize::from(content.width) < LABEL_LIMIT, "{content:?}");
    let border = (content.y..content.bottom())
        .map(|y| cells(&buffer, y, content.x, content.right()).trim().to_owned())
        .find(|row| row.contains('╭'))
        .unwrap();
    assert_eq!(width(&border), usize::from(content.width), "narrowed to a window that cannot hold it");
}

#[test]
fn a_tree_fork_opens_the_path_through_the_turn() {
    let (mut app, _events) = start("tree-fork");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'f');
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))), "the box stays open on the root row");
    assert!(shown_chat(&app).id == id && take_report(&mut app).is_none(), "nothing forked on the root row");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    ctrl(&mut app, 'f');
    assert!(app.boxes.is_empty(), "a fork closes the box");
    assert_ne!(shown_chat(&app).id, id);
    assert_eq!(
        transcript(&app),
        ["first question", "first answer", "other question"],
        "the copy, down through the highlighted turn"
    );
    assert_eq!(app.parked.len(), 1, "the original left open");
    assert_eq!(app.parked[0].0.id, id);
}

#[test]
fn the_tree_opens_and_closes_by_command_esc_and_switch() {
    let (mut app, _events) = start("tree-ways");
    command(&mut app, "/tree");
    assert_eq!(refused(&mut app).as_deref(), Some(NO_CHAT));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "no chat, no tree");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree now");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /tree"));
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "draft");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "not with text in the composer");
    clear(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))), "esc on an empty composer");
    press(&mut app, &[KeyCode::Tab, KeyCode::Home, KeyCode::Right]);
    type_text(&mut app, "q");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.boxes.is_empty(), "the first esc clears the search");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "the second closes");
    command(&mut app, "/tree");
    let opened = tree(&mut app);
    assert_eq!((opened.view, opened.search.as_str()), (TreeView::ActiveBranch, ""), "the view it closed on");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/close");
    app.perform(Action::OpenChat(id));
    command(&mut app, "/tree");
    assert_eq!(tree(&mut app).view, TreeView::ActiveBranch, "the chat remembers it");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes");
}

fn all_rows(app: &App) -> Vec<super::chat::Row> {
    let (chat, look) = (shown_chat(app), app.look());
    (chat.blocks(&look).list().iter()).flat_map(|block| chat.block_rows(block, &look).rows).collect()
}

fn rendered(app: &App) -> Vec<String> {
    let rows = all_rows(app);
    let texts: Vec<String> = (rows.iter()).map(|row| super::format::spans_text(&row.line.spans)).collect();
    texts[1..texts.len() - 2].to_vec()
}

fn spans_of(app: &App, text: &str) -> Vec<(String, Style)> {
    let rows = all_rows(app);
    let row = (rows.iter())
        .find(|row| super::format::spans_text(&row.line.spans).contains(text))
        .unwrap_or_else(|| panic!("no row says {text:?}"));
    (row.line.spans[1..].iter()).map(|span| (span.content.to_string(), span.style)).collect()
}

fn style_of(app: &App, text: &str) -> Style {
    let rows = all_rows(app);
    (rows.iter().flat_map(|row| row.line.spans.iter()))
        .find(|span| span.content == text)
        .unwrap_or_else(|| panic!("no span says {text:?}"))
        .style
}

fn blocks_rendered(f: impl FnOnce()) -> usize {
    let before = super::markdown::RENDERED_BLOCKS.with(Cell::get);
    f();
    super::markdown::RENDERED_BLOCKS.with(Cell::get) - before
}

fn italic() -> Style {
    Style::new().add_modifier(Modifier::ITALIC)
}

fn action() -> Style {
    Style::new().add_modifier(Modifier::ITALIC | Modifier::DIM)
}

fn dialogue() -> Style {
    Style::new().fg(P.accent).remove_modifier(Modifier::DIM)
}

#[test]
fn each_markdown_element_renders_as_recorded() {
    let (mut app, _events) = start("markdown-elements");
    app.ui.highlight_dialogue = false;
    let content = "# Title\n\n## Sub\n\nSome *em*, **strong**, ~~gone~~, and `code`.\nNext line.\n\n\
                   ```\nplain  code\n```\n\n> quoted\n> more\n\n- one\n- two\n  - nested\n\n\
                   1. first\n2. second\n\n- [ ] todo\n- [x] done\n\n---\n\n\
                   A [link](https://example.com), ![alt](https://img.png), and <b>html</b>.\n\n\
                   | a | bb |\n|:--|--:|\n| 1 | 2 |\n| long cell | x |";
    reply_chat(&mut app, content);
    let rule = format!("   {}", "─".repeat(app.text_width() - 3));
    let fence = format!("    plain  code{}", " ".repeat(app.text_width() - 15));
    assert_eq!(
        rendered(&app),
        [
            "   # Title",
            "   ",
            "   ## Sub",
            "   ",
            "   Some em, strong, gone, and code.",
            "   Next line.",
            "   ",
            &fence,
            "   ",
            "   ┃ quoted",
            "   ┃ more",
            "   ",
            "   • one",
            "   • two",
            "     ◦ nested",
            "   ",
            "   1. first",
            "   2. second",
            "   ",
            "   [ ] todo",
            "   [✓] done",
            "   ",
            &rule,
            "   ",
            "   A link (https://example.com), alt (https://img.png), and <b>html</b>.",
            "   ",
            "   ┌───────────┬────┐",
            "   │ a         │ bb │",
            "   ├───────────┼────┤",
            "   │ 1         │  2 │",
            "   │ long cell │  x │",
            "   └───────────┴────┘",
        ]
    );
    let muted = Style::new().fg(P.muted);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let link = Style::new().fg(P.user).add_modifier(Modifier::UNDERLINED);
    for (text, style, what) in [
        ("# ", muted, "a heading's marks"),
        ("Title", bold, "a heading"),
        ("em", italic(), "emphasis"),
        ("strong", bold, "strong"),
        ("gone", Style::new().add_modifier(Modifier::CROSSED_OUT), "strikethrough"),
        ("code", Style::new().fg(P.success), "inline code"),
        ("plain  code", Style::new().bg(P.code_fill), "a fence with no language is plain on the code fill"),
        ("┃ ", muted, "a quote's bar"),
        ("quoted", Style::new().fg(P.dim), "a quote"),
        ("• ", muted, "a bullet"),
        ("◦ ", muted, "a nested bullet"),
        ("1. ", muted, "a number"),
        ("[ ] ", muted, "a box"),
        ("✓", Style::new().fg(P.accent), "a tick"),
        (&rule[3..], Style::new().fg(P.border), "a rule"),
        ("link", link, "a link"),
        (" (https://example.com)", muted, "its target"),
        ("alt", link, "an image is its link"),
        ("a", bold, "a header cell"),
        (" │ ", muted, "a table's border"),
    ] {
        assert_eq!(style_of(&app, text), style, "{what}");
    }
}

#[test]
fn a_fence_is_highlighted_or_drawn_plain_on_its_scheme_s_code_fill() {
    let (mut app, _events) = start("markdown-fences");
    let fill = Color::Rgb(0x22, 0x25, 0x2a);
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```");
    let spans = spans_of(&app, "fn main");
    assert_eq!(spans[0], (" ".to_owned(), Style::new().bg(fill)));
    assert!(
        (spans[1..spans.len() - 1].iter()).all(|(_, style)| style.bg == Some(fill) && style.fg.is_some()),
        "{spans:?}"
    );
    assert!(spans[1].0 == "fn" && spans[1].1.fg != spans[3].1.fg, "fn and main are told apart");
    let pad = spans.last().unwrap();
    assert!(pad.0.trim().is_empty() && pad.1.bg == Some(fill), "painted to the width");
    assert!(
        spans_of(&app, "\"hi\"").iter().all(|(_, style)| style.fg != Some(P.accent)),
        "dialogue is left alone in code"
    );
    assert_eq!(rendered(&app)[1], "        \"hi\";".to_owned() + &" ".repeat(app.text_width() - 13));
    app.ui.highlight_code_syntax = false;
    let plain = Style::new().bg(fill);
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {".to_owned(), plain));
    app.ui.highlight_code_syntax = true;
    reply_chat(&mut app, "```nosuchlanguage\nfn main() {}\n```");
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {}".to_owned(), plain));
    app.ui.color_scheme = ColorScheme::AshyoDark;
    draw(&mut app, 80, 24);
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```\n\n```\nplain();\n```");
    let fill = Some(Color::Rgb(0x21, 0x24, 0x2b));
    let (code, string) = (spans_of(&app, "fn main"), spans_of(&app, "\"hi\""));
    assert!(code.iter().chain(&string).all(|(_, style)| style.bg == fill), "Ashyo Dark's fill: {code:?}");
    assert!(spans_of(&app, "plain()").iter().all(|(_, style)| style.bg == fill), "and a plain block on it");
    assert_eq!((&code[1].0[..], code[1].1.fg), ("fn", Some(Color::Rgb(0x51, 0xaf, 0xef))), "a keyword in blue");
    let hi = string.iter().find(|(text, _)| text.contains("hi")).unwrap();
    assert_eq!(hi.1.fg, Some(Color::Rgb(0x98, 0xbe, 0x65)), "a string in green");
    app.ui.color_scheme = ColorScheme::BlueMist;
    reply_chat(&mut app, "```rust\nfn main() {\n    let said = 1;\n}\n```");
    let buffer = draw(&mut app, 80, 24);
    let mist = palette(ColorScheme::BlueMist);
    let fill = Color::Rgb(0xc4, 0xc9, 0xd4);
    let y = row_of(&buffer, "fn main");
    let x = column_of(&row(&buffer, y), "fn");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].bg), (Color::Rgb(0xe4, 0x56, 0x49), fill), "Ashyo Light's keyword");
    let y = row_of(&buffer, "let said");
    let x = column_of(&row(&buffer, y), "said");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].bg), (mist.text, fill), "a plain identifier in Mist's text");
    assert_eq!(buffer[(0, y)].bg, mist.base, "the gutter");
}

#[test]
fn a_code_line_or_table_wider_than_its_room_is_cut_and_prose_wraps() {
    let (mut app, _events) = start("markdown-cut");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    draw(&mut app, 40, 30);
    reply_chat(
        &mut app,
        "Prose beside them wraps across rows at forty columns.\n\n\
         ```\nlet said = \"a code line far too wide for its room\";\nnext();\n```\n\n\
         | a | b |\n|---|---|\n| 1 | a cell far too wide to fit in forty |",
    );
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    assert_eq!(
        (row(&buffer, at("Prose")), row(&buffer, at("Prose") + 1)),
        ("     Prose beside them wraps across".to_owned(), "     rows at forty columns.".to_owned())
    );
    let code = at("let said");
    assert_eq!(row(&buffer, code), "      let said = \"a code line far too…");
    assert_eq!((buffer[(37, code)].symbol(), buffer[(37, code)].bg), ("…", P.code_fill), "in the fill");
    assert_eq!(row(&buffer, code + 1).trim_end(), "      next();", "the next code line on the next row");
    let table = at("┌───┬");
    assert_eq!(
        (table..table + 5).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        [
            "     ┌───┬───────────────────────────…",
            "     │ a │ b                         …",
            "     ├───┼───────────────────────────…",
            "     │ 1 │ a cell far too wide to fit…",
            "     └───┴───────────────────────────…",
        ],
        "the border counts in the width, so the right edge is cut"
    );
    let muted = palette(ColorScheme::AshyoDark).muted;
    let border = (table..table + 5).flat_map(|y| (5..37).map(move |x| (x, y)));
    let border: Vec<(u16, u16)> = border.filter(|&(x, y)| "┌┬├┼└┴│─".contains(buffer[(x, y)].symbol())).collect();
    assert!(border.len() > 5 * 2 && border.iter().all(|&(x, y)| fg_at(&buffer, x, y) == muted), "every glyph muted");
    assert!((table..table + 5).all(|y| fg_at(&buffer, 37, y) == P.border), "the cut in the border's style");
}

#[test]
fn a_quote_and_its_wrapped_rows_draw_a_heavy_bar_repeated_when_nested() {
    let (mut app, _events) = start("markdown-quote-bar");
    draw(&mut app, 40, 30);
    reply_chat(&mut app, "> A quoted line that wraps at forty columns.\n>\n> > Nested.");
    let buffer = draw(&mut app, 40, 30);
    let at = row_of(&buffer, "A quoted");
    assert_eq!(
        (at..at + 4).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        ["     ┃ A quoted line that wraps at", "     ┃ forty columns.", "     ┃", "     ┃ ┃ Nested."]
    );
}

#[test]
fn a_streamed_reply_parses_only_its_pending_block() {
    let (mut app, events) = start("markdown-streaming");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let streamed = |app: &App| -> Vec<String> {
        (all_rows(app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect()
    };
    let send = |app: &mut App, text: &str| {
        events.send(delta(&chat_id, "t", text)).unwrap();
        app.drain_events();
    };
    send(&mut app, "# Head\n\nFirst paragraph.\n\n```rust\nfn main");
    assert_eq!(
        blocks_rendered(|| {
            all_rows(&app);
        }),
        3,
        "the heading, the paragraph, and the pending fence"
    );
    let before = streamed(&app);
    assert_eq!(&before[..4], ["   # Head", "   ", "   First paragraph.", "   "]);
    assert_eq!(spans_of(&app, "fn main")[1].0, "fn", "the open fence is terminated and highlighted");
    assert_eq!(
        blocks_rendered(|| {
            all_rows(&app);
        }),
        0,
        "nothing new, nothing parsed"
    );
    for text in ["() {", "\n    body();", "\n}"] {
        send(&mut app, text);
        assert_eq!(
            blocks_rendered(|| {
                all_rows(&app);
            }),
            1,
            "only the pending fence after {text:?}"
        );
        assert_eq!(streamed(&app)[..4], before[..4], "the committed blocks unchanged");
    }
    assert_eq!((streamed(&app).iter()).filter(|row| row.contains("fn main() {") || row.contains("body();")).count(), 2);
}

#[test]
fn with_markdown_off_paragraphs_split_on_blank_lines() {
    let (mut app, _events) = start("markdown-plain");
    app.ui.render_markdown = false;
    app.ui.highlight_dialogue = false;
    reply_chat(&mut app, "# Not *a* heading\nsecond line\n\n\n\n[x](y)\r\n\r\n  indented");
    assert_eq!(rendered(&app), ["   # Not *a* heading", "   second line", "   ", "   [x](y)", "   ", "     indented"]);
}

#[test]
fn ashyo_dark_draws_headings_and_roleplay_in_doom_one_s_hues() {
    let (mut app, _events) = start("markdown-ashyo");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    draw(&mut app, 80, 24);
    reply_chat(&mut app, "# Title\n\n\"Hi,\" she said, *waving*.");
    let red = Color::Rgb(0xff, 0x6c, 0x6b);
    assert_eq!(style_of(&app, "Title"), Style::new().fg(red).add_modifier(Modifier::BOLD), "a heading in red, bold");
    assert_eq!(style_of(&app, "Hi,").fg, Some(Color::Rgb(0x51, 0xaf, 0xef)), "dialogue in the accent");
    assert_eq!(
        style_of(&app, "waving"),
        Style::new().fg(palette(ColorScheme::AshyoDark).dim).add_modifier(Modifier::ITALIC),
        "an action italic in dim, without the dim attribute"
    );
}

#[test]
fn dialogue_is_highlighted_as_the_parser_reads_it() {
    let (mut app, _events) = start("markdown-dialogue");
    let plain = Style::new();
    let quote = Style::new().fg(P.dim);
    let s = |text: &str, style: Style| (text.to_owned(), style);
    type Case<'a> = (&'a str, &'a str, Vec<(String, Style)>, &'a str);
    let cases: [Case; 6] = [
        (
            "\"Hi,\" she said.",
            "she said",
            vec![s("\"", dialogue()), s("Hi,", dialogue()), s("\"", dialogue()), s(" she said.", plain)],
            "a quote",
        ),
        ("He said \"hi and left.", "left", vec![s("He said \"hi and left.", plain)], "no closer"),
        (
            "\u{201c}Hi\" x \u{201d} done",
            "done",
            vec![s("\u{201c}", dialogue()), s("Hi", dialogue()), s("\"", dialogue()), s(" x \u{201d} done", plain)],
            "a quote opens only before its own closer, and any quote closes dialogue",
        ),
        (
            "\"Look *here* now\" and _waves_ at _\"you\"_.",
            "waves",
            vec![
                s("\"", dialogue()),
                s("Look ", dialogue()),
                s("here", dialogue().patch(italic())),
                s(" now", dialogue()),
                s("\"", dialogue()),
                s(" and ", plain),
                s("waves", action()),
                s(" at ", plain),
                s("\"", italic().patch(dialogue())),
                s("you", italic().patch(dialogue())),
                s("\"", italic().patch(dialogue())),
                s(".", plain),
            ],
            "markdown's emphasis: in dialogue, an action, and quoted",
        ),
        (
            "- \"Item,\" she said.",
            "Item",
            vec![
                s("• ", Style::new().fg(P.muted)),
                s("\"", dialogue()),
                s("Item,", dialogue()),
                s("\"", dialogue()),
                s(" she said.", plain),
            ],
            "a list item",
        ),
        (
            "> *sighs* \"Quote.\"",
            "sighs",
            vec![
                s("┃ ", Style::new().fg(P.muted)),
                s("sighs", quote.patch(action())),
                s(" ", quote),
                s("\"", quote.patch(dialogue())),
                s("Quote.", quote.patch(dialogue())),
                s("\"", quote.patch(dialogue())),
            ],
            "a block quote",
        ),
    ];
    for (said, anchor, expected, why) in &cases {
        reply_chat(&mut app, said);
        let spans = spans_of(&app, anchor);
        let from = spans.len().saturating_sub(expected.len());
        assert_eq!(&spans[from..], &expected[..], "{why}");
    }
    reply_chat(&mut app, "```\n\"code\" *stars*\n```");
    assert_eq!(spans_of(&app, "code")[1], s("\"code\" *stars*", Style::new().bg(P.code_fill)), "a fence is left alone");
    app.ui.render_markdown = false;
    reply_chat(&mut app, "*waves* \"Hi *you*,\" 2 * 3\nnext\n\nOne \"two");
    assert_eq!(
        spans_of(&app, "waves"),
        [
            s("waves", action()),
            s(" ", plain),
            s("\"", dialogue()),
            s("Hi ", dialogue()),
            s("you", dialogue().patch(italic())),
            s(",", dialogue()),
            s("\"", dialogue()),
            s(" 2 * 3", plain),
        ],
        "a literal * without another after it stays"
    );
    assert_eq!(spans_of(&app, "two"), [s("One \"two", plain)], "each paragraph on its own");
}

#[test]
fn a_rendering_is_cached_until_its_inputs_change() {
    let (mut app, _events) = start("markdown-cache");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "One.\n\nTwo.", "*Thinks.*");
    app.perform(Action::OpenChat(id));
    shown_chat_mut(&mut app).open = Some(true);
    let drawn = |app: &mut App| {
        blocks_rendered(|| {
            draw(app, 80, 24);
        })
    };
    assert_eq!(drawn(&mut app), 3);
    assert_shows(&mut app, "    Thinks.");
    assert_eq!(drawn(&mut app), 0, "cached");
    app.ui.highlight_dialogue = false;
    assert_eq!((drawn(&mut app), drawn(&mut app)), (3, 0), "a flag changed, then cached again");
    let message = shown_chat(&app).turns()[0].message.clone().unwrap();
    app.perform(Action::EditMessage(message.id.clone(), "One.\n\nThree.".to_owned()));
    assert_eq!((drawn(&mut app), drawn(&mut app)), (2, 0), "the content changed");
    app.perform(Action::EditReasoning(message.id, "Thinks more.".to_owned()));
    assert_eq!(drawn(&mut app), 1, "the reasoning changed");
    assert_shows(&mut app, "    Thinks more.");
}

#[test]
fn an_appearance_change_renders_the_transcript_and_its_cards_again() {
    let (mut app, _events) = start("markdown-appearance");
    let id = app.runtime.create_chat(None);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, content_duration: 2.0, ..Figures::default() });
    add_model_turn(&app, &id, "A [link](https://example.com).", "");
    app.perform(Action::OpenChat(id));
    let (name, time) = participant_and_time(&app);
    assert_shows(&mut app, &format!("#1 {name} · {time} · koboldcpp · m"));
    assert_shows(&mut app, "  A link (https://example.com).");
    open_settings(&mut app, Category::Appearance);
    for label in ["Show message indices", "Show message token count", "Show message duration", "Render markdown"] {
        select_row(&mut app, label, 0);
        press(&mut app, &[KeyCode::Enter]);
    }
    pick(&mut app, "Message timing", 0, "Under header");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    assert_shows(&mut app, &format!("{name} · {time} · koboldcpp · m · 20t · 2.00s"));
    assert_hides(&mut app, "#1 ");
    assert_shows(&mut app, "  Token rate: 10.0 t/s");
    assert_shows(&mut app, "  A [link](https://example.com).");
}

#[test]
fn a_drag_over_rendered_rows_copies_the_markdown_as_said() {
    let (mut app, _events) = start("markdown-selection");
    let said = "**Bold** start of a line that wraps across rows at forty columns.\n\n\
                - An item.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n---\n\nThe end.";
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    assert_eq!(row(&buffer, at("Bold")), "     Bold start of a line that wraps");
    assert_eq!(row(&buffer, at("An item")), "     • An item.");
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(
        drag_select(&mut app, (2, at("Bold")), (39, at("The end"))),
        said,
        "from before the first row's text to past the last's, marks, bullet, table, and rule and all"
    );
    assert_eq!(
        drag_select(&mut app, (6, at("Bold")), (10, at("Bold"))),
        "old** s",
        "a drag inside a line copies the markdown between the two characters"
    );
    assert_eq!(drag_select(&mut app, (5, at("Bold")), (8, at("Bold"))), "Bold");
    let across = row(&buffer, at("across")).find("across").unwrap() as u16;
    assert_eq!(
        drag_select(&mut app, (across, at("across")), (7, at("An item"))),
        &said[from("across")..from("- An") + 3],
        "across rows, from the first character's byte to the last's"
    );
    let table = at("┌───┬");
    assert_eq!(
        (table..table + 6).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        ["     ┌───┬───┐", "     │ a │ b │", "     ├───┼───┤", "     │ 1 │ 2 │", "     │ 3 │ 4 │", "     └───┴───┘"],
        "a square grid with an outer border"
    );
    assert_eq!(
        drag_select(&mut app, (2, table), (39, table + 5)),
        &said[from("| a")..from("| 3 | 4 |") + 9],
        "the whole grid copies as its markdown"
    );
    for y in [table, table + 2, table + 5] {
        assert_eq!(drag_select(&mut app, (5, y), (13, y)), "", "a table's border has no text of its own");
    }
    assert_eq!(
        drag_select(&mut app, (7, at("a │ b")), (7, at("1 │ 2"))),
        &said[from("a |")..from("1 |") + 1],
        "the border keeps the selection whole"
    );
    let cut = "let a = \"a code line far too wide for its room\";";
    reply_chat(&mut app, &format!("```rust\n{cut}\nlet b = 2;\n```"));
    let buffer = draw(&mut app, 40, 30);
    let at = row_of(&buffer, "let a");
    assert_eq!(drag_select(&mut app, (2, at), (39, at)), cut, "a cut row copies its whole line as said");
    assert_eq!(drag_select(&mut app, (6, at), (36, at)), &cut[..31], "short of the … only the cells covered");
}

#[test]
fn the_selection_band_covers_only_the_text_a_copy_takes() {
    let (mut app, _events) = start("selection-band");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let selection = palette(ColorScheme::AshyoDark).selection;
    reply_chat(&mut app, "A paragraph that wraps across rows at forty columns.\n\n- An item.\n\nThe end.");
    let buffer = draw(&mut app, 40, 30);
    let (first, last) = (row_of(&buffer, "A paragraph"), row_of(&buffer, "The end"));
    let shown: Vec<String> = (first..=last).map(|y| row(&buffer, y)).collect();
    assert_eq!(
        shown,
        [
            "     A paragraph that wraps across",
            "     rows at forty columns.",
            "",
            "     • An item.",
            "",
            "     The end."
        ],
        "a wrapped paragraph, a list item, and the blank rows between"
    );
    drag(&mut app, (2, first), (39, last));
    let buffer = draw(&mut app, 40, 30);
    let band = |y: u16| {
        let x: Vec<u16> = (0..40).filter(|&x| buffer[(x, y)].bg == selection).collect();
        x.first().map(|&from| (from, x.len() as u16))
    };
    let bands: Vec<_> = (first..=last).map(band).collect();
    assert_eq!(
        bands,
        [Some((5, 29)), Some((5, 22)), None, Some((7, 8)), None, Some((5, 8))],
        "from the text column after the card indent and the bullet lead to the text end, the blank rows bare"
    );
}

#[test]
fn crlf_and_non_ascii_text_renders_and_copies_as_said() {
    let (mut app, events) = start("markdown-crlf");
    let said =
        "# Café ☕\r\n\r\nNaïve **bôld** téxt\r\nsécond line\r\n\r\n- ítem\r\n\r\n```\r\ncödé\r\n```\r\n\r\nÉnd.";
    reply_chat(&mut app, said);
    let fence = format!("    cödé{}", " ".repeat(app.text_width() - 8));
    assert_eq!(
        rendered(&app),
        [
            "   # Café ☕",
            "   ",
            "   Naïve bôld téxt",
            "   sécond line",
            "   ",
            "   • ítem",
            "   ",
            &fence,
            "   ",
            "   Énd."
        ]
    );
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(drag_select(&mut app, (2, at("Café")), (39, at("Énd"))), said);
    assert_eq!(
        drag_select(&mut app, (7, at("Naïve")), (12, at("Naïve"))),
        &said[from("ïve")..from("bôld") + "bô".len()]
    );
    assert_eq!(
        drag_select(&mut app, (9, at("Naïve")), (7, at("sécond"))),
        &said[from("e **")..from("sécond") + "séc".len()],
        "across a line ending said as \\r\\n"
    );
    assert_eq!(drag_select(&mut app, (7, at("cödé")), (8, at("cödé"))), "öd");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["Ünï **cödé** one\r", "\ntwo é\r", "\r", "\nthree"] {
        events.send(delta(&chat_id, "t", text)).unwrap();
        app.drain_events();
        all_rows(&app);
    }
    let rows: Vec<String> =
        (all_rows(&app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect();
    assert_eq!(rows, ["   Ünï cödé one", "   two é", "   ", "   three"]);
}

fn reach(buffer: &Buffer, text: &str, last: bool) -> (u16, u16) {
    let y = row_of(buffer, text);
    let x = column_of(&row(buffer, y), text);
    (if last { x + text.chars().count() as u16 - 1 } else { x }, y)
}

#[test]
fn copying_a_whole_code_block_or_into_or_out_of_one_keeps_its_fences() {
    let (mut app, _events) = start("markdown-fences");
    let said = "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.";
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    let (start, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    let code = "let a = 1;\nlet b = 2;\nlet c = 3;";
    assert_eq!(drag_select(&mut app, start("let a"), end("let c = 3;")), format!("```rust\n{code}\n```"), "whole");
    assert_eq!(drag_select(&mut app, start("let b"), end("let b = 2;")), "let b = 2;", "one line");
    assert_eq!(drag_select(&mut app, start("b = 2"), end("b = 2")), "b = 2", "part of a line");
    assert_eq!(drag_select(&mut app, start("let a"), end("let b = 2;")), code[..21], "short of the whole");
    assert_eq!(drag_select(&mut app, start("Before"), end("After the code.")), said, "through it");
    assert_eq!(
        drag_select(&mut app, start("Before"), end("let b = 2;")),
        "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\n```",
        "into it"
    );
    assert_eq!(
        drag_select(&mut app, start("let b"), end("After the code.")),
        "```rust\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.",
        "out of it"
    );
    reply_chat(&mut app, "~~~python\nx = 1\ny = 2\n~~~\n\n> ```rust\n> let q = 1;\n> let r = 2;\n> ```");
    let buffer = draw(&mut app, 40, 30);
    let (start, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    assert_eq!(drag_select(&mut app, start("x = 1"), end("y = 2")), "~~~python\nx = 1\ny = 2\n~~~");
    let bar = (column_of(&row(&buffer, start("let q").1), "┃"), start("let q").1);
    assert_eq!(drag_select(&mut app, bar, end("let r = 2;")), "> ```rust\n> let q = 1;\n> let r = 2;\n> ```");
    reply_chat(&mut app, "Cut off.\n\n````rust extra\nlet a = 1;\nlet b = 2;");
    let buffer = draw(&mut app, 40, 30);
    let (start, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    assert_eq!(
        drag_select(&mut app, start("let a"), end("let b = 2;")),
        "````rust extra\nlet a = 1;\nlet b = 2;\n````"
    );
}

#[derive(Clone, Copy, Default)]
struct Figures {
    content_tokens: Option<u64>,
    completion_tokens: u64,
    reasoning_tokens: u64,
    content_duration: f64,
    reasoning_duration: f64,
    received: Option<f64>,
}

fn queued() -> ashyo::chat::Timestamp {
    ashyo::chat::Timestamp("2026-03-04T09:05:07Z".parse().unwrap())
}

fn add_figured_turn(app: &App, id: &str, figures: Figures) {
    add_turn(app, id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = "Answer.".to_owned();
        message.provider = Some("koboldcpp".to_owned());
        message.model = Some("m".to_owned());
        message.time_created = queued();
        message.content_tokens = figures.content_tokens;
        message.completion_tokens = figures.completion_tokens;
        message.reasoning_tokens = figures.reasoning_tokens;
        message.content_duration = figures.content_duration;
        message.reasoning_duration = figures.reasoning_duration;
        message.reply_received_time = figures
            .received
            .map(|seconds| ashyo::chat::Timestamp(queued().0 + jiff::SignedDuration::from_secs_f64(seconds)));
        Message::Model(message)
    });
}

fn figured_chat(app: &mut App, figures: Figures) -> String {
    let id = app.runtime.create_chat(None);
    add_figured_turn(app, &id, figures);
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn card_rows(app: &App) -> Vec<String> {
    (all_rows(app).iter()).map(|row| super::format::spans_text(&row.line.spans)).collect()
}

fn header(app: &App) -> String {
    card_rows(app)[0].clone()
}

fn participant_and_time(app: &App) -> (String, String) {
    let message = shown_chat(app).view.turns[0].message.clone().unwrap();
    (message.participant, super::format::time(message.time_created))
}

fn timing_stamp(timestamp: ashyo::chat::Timestamp) -> String {
    let zoned = timestamp.0.to_zoned(jiff::tz::TimeZone::system());
    let (month, day, year) = (zoned.month(), zoned.day(), zoned.year());
    format!("{month:02}/{day:02}/{year} {}", zoned.strftime("%I:%M:%S%P"))
}

fn local(year: i16, month: i8, day: i8, hour: i8) -> ashyo::chat::Timestamp {
    let civil = jiff::civil::date(year, month, day).at(hour, 24, 0, 0);
    ashyo::chat::Timestamp(civil.to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp())
}

#[test]
fn the_card_header_reads_the_date_in_the_locale_s_order_at_a_fixed_width() {
    let (mut app, _events) = start("card-date");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Hi.");
    add_turn(&app, &id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = "Answer.".to_owned();
        message.provider = Some("KoboldCPP".to_owned());
        message.model = Some("Slush-FallMix-12B.i1-Q6_K".to_owned());
        message.time_created = local(2026, 10, 2, 3);
        Message::Model(message)
    });
    app.perform(Action::OpenChat(id));
    let second = |app: &App| card_rows(app).into_iter().find(|row| row.starts_with("#2 ")).unwrap();
    let header = second(&app);
    assert_eq!(header, "#2 Assistant · 10/02/2026 03:24am · KoboldCPP · Slush-FallMix-12B.i1-Q6_K");
    shown_chat_mut(&mut app).view.turns[1].message.as_mut().unwrap().time_created = local(2026, 12, 25, 23);
    let later = second(&app);
    assert_eq!(super::format::width(&later), super::format::width(&header), "{later}: single digits padded");
}

#[test]
fn the_card_header_follows_its_switches_and_its_token_figures() {
    let (mut app, _events) = start("card-switches");
    let figures = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        content_duration: 1.5,
        reasoning_duration: 0.25,
        received: None,
    };
    figured_chat(&mut app, figures);
    let (name, time) = participant_and_time(&app);
    for (flip, expected, why) in [
        (
            None,
            format!("#1 {name} · {time} · koboldcpp · m"),
            "the defaults: indices and timestamps on, the count and the duration off",
        ),
        (Some("count"), format!("#1 {name} · {time} · koboldcpp · m · 15t"), "the token count"),
        (Some("duration"), format!("#1 {name} · {time} · koboldcpp · m · 15t · 1.75s"), "the duration"),
        (Some("indices"), format!("{name} · {time} · koboldcpp · m · 15t · 1.75s"), "no index"),
        (Some("timestamps"), format!("{name} · koboldcpp · m · 15t · 1.75s"), "no time"),
    ] {
        match flip {
            Some("count") => app.ui.show_message_token_count = true,
            Some("duration") => app.ui.show_message_duration = true,
            Some("indices") => app.ui.show_message_indices = false,
            Some("timestamps") => app.ui.show_message_timestamps = false,
            _ => {}
        }
        assert_eq!(header(&app), expected, "{why}");
    }
    let model = shown_chat_mut(&mut app).view.turns[0].message.as_mut().unwrap().model.as_mut().unwrap();
    (model.content_duration, model.reasoning_duration) = (0.0, -1.0);
    assert_eq!(header(&app), format!("{name} · koboldcpp · m · 15t"), "no duration above zero, none shown");
    app.ui.show_message_duration = false;
    for (figures, count, why) in [
        (Figures { content_tokens: Some(0), ..figures }, " · 23t", "completion plus reasoning"),
        (Figures { content_tokens: None, ..figures }, " · 23t", "uncounted content"),
        (Figures { content_tokens: None, completion_tokens: 0, ..figures }, "", "neither above zero, nothing shown"),
        (Figures { content_tokens: Some(7), ..Figures::default() }, " · 7t", "content alone"),
    ] {
        figured_chat(&mut app, figures);
        let name = participant_and_time(&app).0;
        assert_eq!(header(&app).strip_prefix(&format!("{name} · koboldcpp · m")), Some(count), "{why}");
    }
}

#[test]
fn the_timing_lines_are_drawn_under_the_header() {
    let (mut app, _events) = start("card-timing");
    let figures = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        content_duration: 1.5,
        reasoning_duration: 0.25,
        received: Some(0.75),
    };
    let id = figured_chat(&mut app, figures);
    let queued_at = timing_stamp(queued());
    assert_eq!(card_rows(&app)[1], "   Answer.", "hidden by default");
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    let received = shown_chat(&app).view.turns[0].message.as_ref().unwrap().model.as_ref().unwrap().reply_received_time;
    let received_at = timing_stamp(received.unwrap());
    assert_eq!(
        card_rows(&app)[1..8],
        [
            format!("   Generation queued: {queued_at}"),
            format!("   Reply received: {received_at}"),
            "   Time to first token: 0.75s".to_owned(),
            "   Generation time: 1.50s".to_owned(),
            "   Thinking time: 0.25s".to_owned(),
            "   Token rate: 13.1 t/s".to_owned(),
            "   Answer.".to_owned(),
        ],
        "the rate the completion and reasoning tokens over the summed seconds"
    );
    let sparse = Figures { content_tokens: Some(12), content_duration: 0.125, ..Figures::default() };
    figured_chat(&mut app, sparse);
    assert_eq!(
        card_rows(&app)[1..7],
        [
            format!("   Generation queued: {queued_at}"),
            "   Reply received: unknown".to_owned(),
            "   Time to first token: 0s".to_owned(),
            "   Generation time: 0.13s".to_owned(),
            "   Thinking time: 0s".to_owned(),
            "   Answer.".to_owned(),
        ]
    );
    figured_chat(&mut app, Figures { received: Some(-2.0), ..sparse });
    assert_eq!(card_rows(&app)[3], "   Time to first token: 0s", "a reply before its queueing");
    figured_chat(&mut app, Figures::default());
    assert_eq!(card_rows(&app)[1], "   Answer.", "no duration, no timing lines");
    app.perform(Action::OpenChat(id.clone()));
    let turn = shown_chat(&app).view.turns[0].id.clone();
    set_live(&mut app, Generate::Continue(turn.clone()));
    let later = ashyo::chat::Timestamp(queued().0 + jiff::SignedDuration::from_secs(4));
    app.handle_event(StreamEvent::Delta {
        chat_id: id,
        turn_id: turn,
        content: " More.".to_owned(),
        reasoning: String::new(),
        content_duration: 2.0,
        reasoning_duration: 0.25,
        reply_received_time: Some(later),
    });
    let rows = card_rows(&app);
    assert_eq!(rows[2], format!("   Reply received: {}", timing_stamp(later)));
    assert_eq!(rows[3..5], ["   Time to first token: 4.00s", "   Generation time: 2.00s"]);
}

#[test]
fn a_cards_text_starts_at_its_roles_column() {
    let (mut app, events) = start("card-column");
    app.ui.show_message_timestamps = false;
    app.ui.reasoning_display = ashyo::config::ReasoningDisplay::AlwaysExpanded;
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    let id = app.runtime.create_chat(None);
    for n in 1..=8 {
        add_user_turn(&app, &id, &format!("message {n}"));
    }
    add_user_turn(&app, &id, "Tell me a story.");
    app.perform(Action::OpenChat(id.clone()));
    to_transcript(&mut app);
    let card = |app: &mut App, said: &str| {
        let buffer = draw(app, 80, 40);
        let y = row_of(&buffer, said);
        (text_row(&buffer, y - 1), text_row(&buffer, y))
    };
    assert_eq!(
        card(&mut app, "Tell me"),
        ("┃ #9 User".to_owned(), "┃    Tell me a story.".to_owned()),
        "#9 the highest"
    );
    let reply = add_turn(&app, &id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = "Here's a story.".to_owned();
        message.reasoning = "Hmm.".to_owned();
        message.content_duration = 1.5;
        Message::Model(message)
    });
    events.send(turn_event!(Append, &id, reply)).unwrap();
    app.drain_events();
    mark(&mut app, 8);
    assert_eq!(
        card(&mut app, "Tell me"),
        ("┃  #9 User".to_owned(), "┃     Tell me a story.".to_owned()),
        "#10 the highest"
    );
    let buffer = draw(&mut app, 80, 40);
    let header = row_of(&buffer, "#10 Assistant");
    assert!(text_row(&buffer, header).starts_with("  #10 Assistant"), "{}", text_row(&buffer, header));
    let lines: Vec<(usize, String)> = (header + 1..)
        .map(|y| text_row(&buffer, y))
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let text = line.trim_start();
            (line.len() - text.len(), text.split(' ').next().unwrap().to_owned())
        })
        .collect();
    let at = |column: usize, word: &str| (column, word.to_owned());
    assert_eq!(
        lines,
        [
            at(6, "Generation"),
            at(6, "Reply"),
            at(6, "Time"),
            at(6, "Generation"),
            at(6, "Thinking"),
            at(6, "▼"),
            at(8, "Hmm."),
            at(6, "Here's"),
            at(6, "‹")
        ],
        "the timing lines, the reasoning toggle, its text 2 further in, the body, and the swipe counter"
    );
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Char(' ')]);
    let selecting = ("┃ ✔  #9 User".to_owned(), "┃       Tell me a story.".to_owned());
    assert_eq!(card(&mut app, "Tell me"), selecting, "the tick slot moves header and body by 2");
    assert_eq!(card(&mut app, "Here's").1, "        Here's a story.");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(card(&mut app, "Tell me"), ("┃  #9 User".to_owned(), "┃     Tell me a story.".to_owned()), "and back");
    app.ui.show_message_indices = false;
    assert_eq!(card(&mut app, "Tell me"), ("┃ User".to_owned(), "┃ Tell me a story.".to_owned()), "indices hidden");
}

const MEASURED: &str = "Reading formats center the prose at measures, so a long line of said text wraps where the \
                        standard puts it, never at the far edge of a wide terminal screen.";

fn measured_chat(app: &mut App) {
    app.ui.show_message_timestamps = false;
    let id = app.runtime.create_chat(None);
    add_user_turn(app, &id, "Hello.");
    add_user_turn(app, &id, MEASURED);
    app.perform(Action::OpenChat(id));
    to_transcript(app);
}

fn measured_rows(x: usize, measure: usize) -> Vec<String> {
    (wrap(MEASURED, measure).iter())
        .map(|line| format!("{}┃    {line}", " ".repeat(x - 5)).trim_end().to_owned())
        .collect()
}

#[test]
fn each_reading_format_centers_the_prose_at_its_measure() {
    use ashyo::config::ReadingFormat::{Accessible, Classic, Fast, Narrow};
    let (mut app, _events) = start("reading-format");
    measured_chat(&mut app);
    for (format, measure) in [(Narrow, 45), (Classic, 66), (Accessible, 80), (Fast, 100)] {
        app.ui.reading_format = format;
        let buffer = draw(&mut app, 160, 40);
        let x = (160 - measure) / 2;
        let header = row_of(&buffer, "#2 User");
        let mut expected = vec![format!("{}┃ #2 User", " ".repeat(x - 5))];
        expected.extend(measured_rows(x, measure));
        let shown: Vec<String> = (header..header + expected.len() as u16).map(|y| row(&buffer, y)).collect();
        assert_eq!(shown, expected, "{format:?}: the index right-aligned left of x, the bar two cells left of it");
    }
    app.ui.reading_format = Classic;
    let buffer = draw(&mut app, 160, 40);
    let first = row_of(&buffer, "Reading");
    assert_eq!(drag_select(&mut app, (47 + 8, first), (47 + 14, first)), "formats", "a drag selects centered text");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 160, 40);
    let header = row_of(&buffer, "#1 User");
    assert_eq!(cells(&buffer, header + 1, 44, 46), "╭─", "the menu at the header's first cell");
}

#[test]
fn a_reading_format_yields_to_the_outdent_and_lays_out_full_width_on_a_narrow_screen() {
    use ashyo::config::ReadingFormat::{FullWidth, Narrow};
    let (mut app, _events) = start("reading-narrow");
    measured_chat(&mut app);
    app.ui.reading_format = Narrow;
    let body = |app: &mut App, width: u16| -> Vec<String> {
        let buffer = draw(app, width, 40);
        let y = row_of(&buffer, "Reading");
        (y..buffer.area.height).map(|y| row(&buffer, y)).take_while(|line| line.contains(char::is_alphabetic)).collect()
    };
    assert_eq!(body(&mut app, 52), measured_rows(5, 45), "x pushed right of the outdent");
    assert_eq!(body(&mut app, 51), measured_rows(5, 44), "full width once x + M passes the edge");
    let narrow = rows(&draw(&mut app, 51, 40));
    app.ui.reading_format = FullWidth;
    assert_eq!(rows(&draw(&mut app, 51, 40)), narrow, "cell for cell");
    app.ui.reading_format = Narrow;
    assert_eq!(body(&mut app, 160), measured_rows(57, 45), "centered again on a resize back");
}

#[test]
fn a_figure_wider_than_the_measure_is_centered_across_the_screen() {
    let (mut app, _events) = start("reading-figure");
    app.ui.show_message_timestamps = false;
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    let cell = "a cell sixty cells wide, whose needle sits well past measure";
    let wide = format!("let wide = \"{}\";", "w".repeat(110));
    reply_chat(
        &mut app,
        &format!("Some prose.\n\n| a | b |\n|---|---|\n| 1 | {cell} |\n\n```\nshort();\n```\n\n```\n{wide}\n```"),
    );
    to_transcript(&mut app);
    let buffer = draw(&mut app, 100, 40);
    let margin = |width: usize| " ".repeat(width);
    assert_eq!(row(&buffer, row_of(&buffer, "Some prose.")), format!("{}┃    Some prose.", margin(22)));
    let table = row_of(&buffer, "┌───┬");
    assert_eq!(
        (table..table + 5).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        [
            format!("{}┌───┬{}┐", margin(16), "─".repeat(62)),
            format!("{}│ a │ b{}│", margin(16), margin(60)),
            format!("{}├───┼{}┤", margin(16), "─".repeat(62)),
            format!("{}│ 1 │ {cell} │", margin(16)),
            format!("{}└───┴{}┘", margin(16), "─".repeat(62)),
        ],
        "one block at max(2, ⌊(W − 68) / 2⌋), border and columns intact"
    );
    assert_ne!(fg_at(&buffer, 22, table + 3), P.accent, "no bar on a row whose figure covers its column");
    let short = row(&buffer, row_of(&buffer, "short();"));
    assert_eq!((column_of(&short, "short();"), &short[..22]), (28, margin(22).as_str()), "a fitting block stays at x");
    assert_eq!(buffer[(22, row_of(&buffer, "short();"))].symbol(), "┃");
    let code = row_of(&buffer, "let wide");
    assert_eq!(cells(&buffer, code, 0, 99), format!("   {}… ", &wide[..94]), "at the gutter, cut at R");
    assert_eq!(drag_select(&mut app, (22, table + 3), (27, table + 3)), "a cell", "a figure's rows start at its edge");
    find(&mut app, "needle");
    let buffer = draw(&mut app, 100, 40);
    let y = row_of(&buffer, "1 │ a cell");
    let at = 22 + column_of(cell, "needle");
    assert_eq!((buffer[(at - 1, y)].bg == P.accent, buffer[(at, y)].bg), (false, P.accent), "the match");
}

#[test]
fn notes_the_empty_line_and_the_spinner_start_at_the_measure() {
    let (mut app, _events) = start("reading-notes");
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    new_chat(&mut app);
    let buffer = draw(&mut app, 100, 30);
    assert_eq!(row(&buffer, row_of(&buffer, "No messages")), format!("{}No messages yet.", " ".repeat(27)));
    let failure = "the provider refused the request, so nothing was sent and no reply was received";
    shown_chat_mut(&mut app).note(Report::Failure(failure.to_owned()));
    set_live(&mut app, Generate::Send(String::new()));
    let buffer = draw(&mut app, 100, 30);
    let note = row_of(&buffer, "error:");
    let expected: Vec<String> = (wrap(&format!("error: {failure}"), 45).iter())
        .map(|line| format!("{}{line}", " ".repeat(27)).trim_end().to_owned())
        .collect();
    assert_eq!((note..note + expected.len() as u16).map(|y| row(&buffer, y)).collect::<Vec<_>>(), expected);
    assert_eq!(row(&buffer, app.layout.transcript + 1), format!("{}⠋ Generating… 0s", " ".repeat(27)));
}

#[test]
fn ctrl_o_toggles_the_reasoning_blocks_until_the_display_changes() {
    let (mut app, _events) = start("card-reasoning");
    let id = app.runtime.create_chat(None);
    for n in 1..=3 {
        add_model_turn(&app, &id, &format!("Answer {n}."), &format!("Thought {n}."));
    }
    add_user_turn(&app, &id, "No reasoning here.");
    app.perform(Action::OpenChat(id));
    let open = |app: &App| -> Vec<usize> {
        let rows = card_rows(app);
        (1..=3).filter(|n| rows.contains(&format!("     Thought {n}."))).collect()
    };
    assert_eq!(open(&app), [0usize; 0], "always collapsed by default");
    assert_shows(&mut app, "  ▶ Thinking...");
    ctrl(&mut app, 'o');
    assert_eq!(app.focus, Focus::Composer, "from any pane");
    assert_shows(&mut app, "  ▼ Thinking...");
    assert_eq!(open(&app), [1, 2, 3], "Ctrl-O opens every block");
    to_transcript(&mut app);
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [0usize; 0], "and folds every one");
    for (label, toggles, expected, why) in [
        ("Always expanded", 0, vec![1, 2, 3], "the display opens them"),
        ("Always expanded", 1, vec![], "Ctrl-O folds them"),
        (
            "Only last expanded",
            0,
            vec![3],
            "a new display re-syncs what Ctrl-O did: the last turn with reasoning, past the turn without",
        ),
        ("Always collapsed", 1, vec![1, 2, 3], "Ctrl-O opens every block"),
    ] {
        open_settings(&mut app, Category::Appearance);
        pick(&mut app, "Reasoning display", 0, label);
        press(&mut app, &[KeyCode::Esc]);
        for _ in 0..toggles {
            ctrl(&mut app, 'o');
        }
        assert_eq!(open(&app), expected, "{why}");
    }
}

const SCHEMES: [(ColorScheme, Color, Color, Color); 8] = {
    const DARK: Color = Color::Rgb(0x0c, 0x0e, 0x12);
    const LIGHT: Color = Color::Rgb(0xd6, 0xdb, 0xe3);
    [
        (ColorScheme::BlueGraphite, DARK, LIGHT, Color::Rgb(0x2a, 0x46, 0x5f)),
        (ColorScheme::BlueMist, LIGHT, DARK, Color::Rgb(0xad, 0xcc, 0xe7)),
        (ColorScheme::RoseGraphite, DARK, LIGHT, Color::Rgb(0x54, 0x2f, 0x46)),
        (ColorScheme::RoseMist, LIGHT, DARK, Color::Rgb(0xd7, 0xb4, 0xce)),
        (ColorScheme::VioletGraphite, DARK, LIGHT, Color::Rgb(0x37, 0x2f, 0x58)),
        (ColorScheme::VioletMist, LIGHT, DARK, Color::Rgb(0xba, 0xb4, 0xe0)),
        (ColorScheme::Graphite, DARK, LIGHT, Color::Rgb(0x2a, 0x2c, 0x2f)),
        (ColorScheme::Mist, LIGHT, DARK, Color::Rgb(0xad, 0xb1, 0xb7)),
    ]
};

fn base_of(buffer: &Buffer) -> Color {
    buffer[(0, 0)].bg
}

#[test]
fn each_scheme_paints_its_base_text_and_selection_band() {
    let (mut app, _events) = start("scheme-each");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "The quick brown fox");
    app.perform(Action::OpenChat(id));
    for (scheme, base, text, selection) in SCHEMES {
        app.ui.color_scheme = scheme;
        app.selection = Default::default();
        let buffer = draw(&mut app, 40, 20);
        let y = row_of(&buffer, "The quick");
        let bands = [base, palette(scheme).selected_bg, selection];
        assert!(
            buffer.content.iter().all(|cell| bands.contains(&cell.bg)),
            "{scheme:?}: every cell on the base but the bands"
        );
        assert_eq!(
            (buffer[(0, y)].bg, buffer[(4, y)].fg, buffer[(4, y)].bg),
            (base, text, base),
            "{scheme:?}: the message's text"
        );
        drag(&mut app, (4, y), (12, y));
        let buffer = draw(&mut app, 40, 20);
        assert_eq!(
            (buffer[(8, y)].bg, buffer[(8, y)].fg, buffer[(20, y)].bg),
            (selection, text, base),
            "{scheme:?}: the band, and past it"
        );
    }
}

#[test]
fn each_role_under_blue_graphite_follows_its_rule() {
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let p = palette(ColorScheme::BlueGraphite);
    for (color, expected, rule) in [
        (p.base, 0x0c0e12, "the base"),
        (p.text, 0xd6dbe3, "the text"),
        (p.muted, 0x676a70, "the text 45% into the base"),
        (p.dim, 0x9599a0, "the text 68% into the base"),
        (p.accent, 0x61afef, "the highlight"),
        (p.border, 0x3e4349, "the undertone"),
        (p.border_accent, 0x41729b, "the highlight 62% into the base"),
        (p.success, 0x98c379, "the success"),
        (p.error, 0xe06c75, "the error"),
        (p.selected_bg, 0x23262b, "the undertone 45% into the base"),
        (p.selection, 0x2a465f, "the highlight 35% into the base"),
        (p.user, 0x61afef, "the highlight"),
        (p.assistant, 0x98c379, "the success"),
        (p.warning, 0xe5c07b, "the warning"),
        (p.code_fill, 0x22252a, "the undertone 43% into the base"),
        (p.search, 0x447ba7, "the highlight 70% into black"),
        (p.search_text, 0xd6dbe3, "the text"),
    ] {
        assert_eq!(color, rgb(expected), "{rule}");
    }
}

#[test]
fn the_ashyo_palettes_carry_doom_one_s_colors() {
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let roles = |p: &super::theme::Palette| {
        [
            p.base,
            p.text,
            p.muted,
            p.dim,
            p.accent,
            p.user,
            p.assistant,
            p.success,
            p.error,
            p.warning,
            p.border,
            p.border_accent,
            p.selected_bg,
            p.code_fill,
            p.selection,
            p.search,
            p.search_text,
        ]
    };
    let classes = |p: &super::theme::Palette| {
        let s = p.syntax.as_ref().expect("an Ashyo scheme has its classes");
        [
            s.keyword, s.operator, s.function, s.method, s.builtin, s.kind, s.string, s.number, s.constant, s.variable,
            s.comment, s.doc,
        ]
    };
    for (scheme, palette_colors, class_colors) in [
        (
            ColorScheme::AshyoDark,
            [
                0x0b0e12, 0xbbc2cf, 0x5b6268, 0x838893, 0x51afef, 0x51afef, 0x98be65, 0x98be65, 0xff6c6b, 0xecbe7b,
                0x3f444a, 0x36729b, 0x21242b, 0x21242b, 0x2257a0, 0x397aa7, 0xdfdfdf,
            ],
            [
                0x51afef, 0x51afef, 0xc678dd, 0x46d9ff, 0xc678dd, 0xecbe7b, 0x98be65, 0xda8548, 0xa9a1e1, 0xddaeeb,
                0x5b6268, 0x84898e,
            ],
        ),
        (
            ColorScheme::AshyoLight,
            [
                0xfafafa, 0x383a42, 0x9ca0a4, 0x76777d, 0x4078f2, 0x4078f2, 0x50a14f, 0x50a14f, 0xe45649, 0x986801,
                0xc6c7c7, 0x87a9f5, 0xf0f0f0, 0xf0f0f0, 0xa0bcf8, 0xc2d3f8, 0x383a42,
            ],
            [
                0xe45649, 0x4078f2, 0xa626a4, 0x0184bc, 0xa626a4, 0x986801, 0x50a14f, 0xda8548, 0xb751b6, 0x6a1869,
                0x9ca0a4, 0x85888b,
            ],
        ),
    ] {
        let p = palette(scheme);
        assert_eq!(roles(p), palette_colors.map(rgb), "{scheme:?}'s roles");
        assert_eq!(classes(p), class_colors.map(rgb), "{scheme:?}'s syntax classes");
    }
}

#[test]
fn every_scheme_s_on_accent_reads_on_its_accent() {
    let luminance = |color: Color| {
        let Color::Rgb(r, g, b) = color else { panic!("{color:?} is not rgb") };
        let linear = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    };
    for scheme in [
        ColorScheme::BlueGraphite,
        ColorScheme::BlueMist,
        ColorScheme::RoseGraphite,
        ColorScheme::RoseMist,
        ColorScheme::VioletGraphite,
        ColorScheme::VioletMist,
        ColorScheme::Graphite,
        ColorScheme::Mist,
        ColorScheme::AshyoDark,
        ColorScheme::AshyoLight,
    ] {
        let p = palette(scheme);
        let (accent, on) = (luminance(p.accent), luminance(p.on_accent));
        let ratio = (accent.max(on) + 0.05) / (accent.min(on) + 0.05);
        assert!(ratio >= 4.5, "{scheme:?}: {ratio:.2}:1");
        let white = matches!(scheme, ColorScheme::Graphite | ColorScheme::Mist);
        assert_eq!(p.on_accent, if white { Color::Rgb(255, 255, 255) } else { Color::Rgb(0, 0, 0) }, "{scheme:?}");
    }
}

#[test]
fn the_scheme_list_previews_the_highlight_on_the_next_frame() {
    let (mut app, _events) = start("scheme-preview");
    reply_chat(&mut app, "A [link](https://example.com).");
    let link = |app: &App| style_of(app, "link").fg;
    assert_eq!(link(&app), Some(Color::Rgb(0x61, 0xaf, 0xef)));
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Theme colors", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app)[8..], ["Ashyo Dark", "Ashyo Light"], "after the eight");
    assert_eq!(
        settings(&mut app).previewed_scheme(),
        Some(ColorScheme::BlueGraphite),
        "the list opens on the scheme in force"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(settings(&mut app).previewed_scheme(), Some(ColorScheme::BlueMist), "the hook follows the highlight");
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Choose the color scheme.", "↑↓: preview, enter: choose, esc: cancel"],
        "the row's own note, no preview note"
    );
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::BlueMist).base, "the next frame is painted in it");
    let (border, _, _) = box_areas(buffer.area);
    assert_eq!(buffer[(border.x, border.y)].fg, palette(ColorScheme::BlueMist).border_accent, "the box too");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    draw(&mut app, 120, 30);
    assert_eq!(link(&app), Some(Color::Rgb(0xda, 0x6b, 0xa6)), "the transcript is rendered again in it");
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(
        (settings(&mut app).previewed_scheme(), base_of(&buffer)),
        (None, palette(ColorScheme::BlueGraphite).base),
        "esc puts the scheme back"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Violet Graphite");
    let buffer = draw(&mut app, 120, 30);
    assert_eq!((settings(&mut app).previewed_scheme(), app.ui.color_scheme), (None, ColorScheme::VioletGraphite));
    assert_eq!(value_of(&mut app, "Theme colors", 0).0, "Violet Graphite");
    assert_eq!(buffer[(border.x, border.y)].fg, palette(ColorScheme::VioletGraphite).border_accent, "enter keeps it");
    press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::VioletGraphite).base, "esc puts back the scheme chosen");
    for (label, scheme) in [("Ashyo Dark", ColorScheme::AshyoDark), ("Ashyo Light", ColorScheme::AshyoLight)] {
        press(&mut app, &[KeyCode::Enter]);
        let at = list_labels(&mut app).iter().position(|shown| shown == label).unwrap();
        while box_list(&mut app).cursor < at {
            press(&mut app, &[KeyCode::Down]);
        }
        assert_eq!(settings(&mut app).previewed_scheme(), Some(scheme), "{label} previews");
        assert_eq!(base_of(&draw(&mut app, 120, 30)), palette(scheme).base, "{label} paints the next frame");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(
            (app.ui.color_scheme, app.runtime.config().ui.color_scheme, value_of(&mut app, "Theme colors", 0).0),
            (scheme, scheme, label.to_owned()),
            "enter keeps {label} and saves it"
        );
    }
}

#[test]
fn the_scheme_at_start_follows_the_config() {
    let mut config = config();
    config["ui"] = json!({"color_scheme": "rose_mist"});
    let (mut app, _events) = launch_on(runtime_with("scheme-start", config));
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(base_of(&buffer), palette(ColorScheme::RoseMist).base);
    let top = app.layout.composer_top();
    assert_eq!(buffer[(0, top + 1)].fg, Color::Rgb(0xda, 0x6b, 0xa6), "the focused ❯ in its highlight");
    let mut unnamed = self::config();
    unnamed["ui"] = json!({});
    let (mut app, _events) = launch_on(runtime_with("scheme-default", unnamed));
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (app.ui.color_scheme, base_of(&buffer)),
        (ColorScheme::AshyoDark, Color::Rgb(0x0b, 0x0e, 0x12)),
        "a config without one opens in Ashyo Dark"
    );
}

#[test]
fn the_account_row_manages_the_provider_s_accounts() {
    let (mut app, _events) = start("settings-accounts");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    select_row(&mut app, "Credential", 0);
    assert_eq!(note_row(&mut app).trim(), NO_ACCOUNT, "inert, saying why");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    app.runtime.add_account(koboldcpp::KEY, "Work").unwrap();
    select_row(&mut app, "Account", 0);
    assert_eq!(acts(&mut app), Vec::<String>::new(), "none to rename or delete");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT], "the provider's accounts, read as the list opens");
    choose(&mut app, ADD_ACCOUNT);
    assert_eq!(asked(&app).0.as_deref(), Some("Account"));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes a field opened from the list");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, ADD_ACCOUNT);
    type_text(&mut app, " Home  Base ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Account", 0), ("Home Base".to_owned(), true), "added, collapsed, and chosen");
    assert_eq!(value_of(&mut app, "API key", 0), ("No key".to_owned(), false));
    select_row(&mut app, "API key", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "sk");
    app.handle_input(Event::Paste("-x".to_owned()));
    assert!(
        picker_box(&mut app).1.iter().any(|row| row.contains("API key  ••••")),
        "a key masked, and the terminal's paste lands in it"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "API key", 0).0 == "Saved key");
    press(&mut app, &[KeyCode::Enter, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "API key", 0).0, "No key", "a blank removes it");
    select_row(&mut app, "Account", 0);
    assert_eq!(acts(&mut app), ["Rename account", "Delete account", "Reset"]);
    run_act(&mut app, "Rename account");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Home Base".to_owned())));
    erase(&mut app);
    type_text(&mut app, "Office");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Account", 0), ("Office".to_owned(), true));
    run_act(&mut app, "Delete account");
    asks_delete(&mut app, "Delete Office?", Some(ACCOUNT_DELETION));
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT]);
}

#[test]
fn an_account_the_provider_lacks_shows_an_inert_credential_row() {
    let (mut app, _events) = start("settings-unknown-account");
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_preset: Some(Some("Local".to_owned())));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: Map::from_iter([("account".to_owned(), json!("Gone"))]));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    open_settings(&mut app, Category::Connection);
    assert_eq!(
        (value_of(&mut app, "Account", 0).0, value_of(&mut app, "Credential", 0).0),
        ("Gone".to_owned(), "Unknown account".to_owned())
    );
    select_row(&mut app, "Credential", 0);
    assert_eq!(note_row(&mut app).trim(), "KoboldCPP has no account named Gone; choose another or add it.");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
}

fn on_codex(app: &mut App, issuer: u16) {
    let runtime = Arc::clone(&app.runtime);
    let mut provider = runtime.config().provider(codex::KEY).clone();
    for endpoint in &mut provider.endpoints {
        if endpoint.host.is_some() {
            endpoint.host = Some(format!("127.0.0.1:{issuer}"));
        }
    }
    provider.ssl = false;
    runtime.set_provider(provider);
    runtime.add_account(codex::KEY, "Work").unwrap();
    let id = shown_chat(app).id.clone();
    let patch = settings_patch!(connection_provider: Some(Some(codex::KEY)));
    runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: Map::from_iter([("account".to_owned(), json!("Work"))]));
    runtime.update_chat_settings(&id, &patch).unwrap();
    open_settings(app, Category::Connection);
}

fn stage_codex_login(runtime: &Runtime) {
    let expires = jiff::Timestamp::now().checked_add(jiff::SignedDuration::from_secs(3600)).unwrap();
    let entry = json!({
        "type": "oauth",
        "access_token": "access-1",
        "refresh_token": "refresh-1",
        "id_token": "a.b.c",
        "account_id": "acct-123",
        "expires_at": expires.to_string(),
    });
    runtime.set_credential(codex::KEY, "Work", entry).unwrap();
}

fn device_issuer() -> Held {
    serve_held(|path| match path {
        "/api/accounts/deviceauth/usercode" => {
            (200, json!({"device_auth_id": "device-1", "user_code": "ABCD-1234", "interval": 1}).to_string())
        }
        _ => (403, String::new()),
    })
}

fn wait_for_login_note(app: &mut App) {
    wait_until(
        app,
        |app| matches!(app.boxes.last(), Some(Surface::Settings(settings)) if settings.content.login_note.is_some()),
    );
}

fn wait_for_login_end(app: &mut App) {
    wait_until(
        app,
        |app| matches!(app.boxes.last(), Some(Surface::Settings(settings)) if settings.content.logging_in.is_none()),
    );
}

#[test]
fn the_login_row_shows_the_login_state_and_its_choices() {
    let (mut app, _events) = start("settings-login-row");
    new_chat(&mut app);
    on_codex(&mut app, 1);
    assert_eq!(
        (value_of(&mut app, "Account", 0).0, value_of(&mut app, "Login", 0).0),
        ("Work".to_owned(), "Not logged in".to_owned())
    );
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_IN_BROWSER, LOG_IN_DEVICE], "the list opens in place");
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    stage_codex_login(&app.runtime);
    app.refresh();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT]);
    press(&mut app, &[KeyCode::Esc]);
    settings(&mut app).content.logging_in =
        Some(PendingLogin { request: u64::MAX, provider: codex::KEY, account: "Work".to_owned() });
    settings(&mut app).rebuild();
    assert_eq!(
        (value_of(&mut app, "Login", 0).0, color_of(&mut app, "Login")),
        ("Logging in…".to_owned(), Some(P.muted))
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [CANCEL_LOGIN]);
    press(&mut app, &[KeyCode::Esc]);
    assert!((settings(&mut app).rows.iter()).all(|row| row.label != "API key"), "a login provider has no key row");
}

#[test]
fn a_device_login_holds_its_notice_until_it_is_cancelled() {
    let (mut app, _events) = start("settings-login-device");
    new_chat(&mut app);
    let issuer = device_issuer();
    on_codex(&mut app, issuer.port);
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    assert!(on_rows(&mut app));
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/usercode");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logging in…", "the input thread waits on nothing");
    let note = |app: &mut App| with_row(app, "Login", 0, |row| row.note.clone());
    assert_eq!(note(&mut app), None);
    issuer.release();
    wait_for_login_note(&mut app);
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(note(&mut app).as_deref(), Some(notice));
    assert_eq!(note_row(&mut app).trim(), notice);
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/token");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_for_login_end(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert!(note(&mut app).is_none() && issuer.holding(), "the answer clears the note");
}

#[test]
fn a_pending_login_outlives_its_box_and_shows_on_reopening() {
    let (mut app, _events) = start("settings-login-box-closed");
    new_chat(&mut app);
    let issuer = device_issuer();
    issuer.release();
    on_codex(&mut app, issuer.port);
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    wait_for_login_note(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.boxes.iter().any(|surface| matches!(surface, Surface::Settings(_))));
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logging in…");
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(with_row(&mut app, "Login", 0, |row| row.note.clone()).as_deref(), Some(notice));
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [CANCEL_LOGIN], "no second login to start");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(!app.boxes.iter().any(|surface| matches!(surface, Surface::Settings(_))));
    app.runtime.cancel_request(app.login.as_ref().unwrap().request);
    wait_until(&mut app, |app| app.login.is_none());
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."), "reported with no box open");
}

#[test]
fn logging_out_reads_logged_out_once_the_revoke_answers() {
    let (mut app, _events) = start("settings-logout");
    new_chat(&mut app);
    let issuer = serve_held(|_| (200, "{}".to_owned()));
    on_codex(&mut app, issuer.port);
    stage_codex_login(&app.runtime);
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_OUT);
    assert_eq!(issuer.arrived(), "/oauth/revoke");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in", "until it answers");
    issuer.release();
    wait_until(
        &mut app,
        |app| matches!(app.boxes.last(), Some(Surface::Settings(settings)) if settings.content.logging_out.is_none()),
    );
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert!(failure(&mut app).is_none() && issuer.holding());
}

#[test]
fn only_one_login_is_pending_at_a_time() {
    let (mut app, _events) = start("settings-login-one-at-a-time");
    new_chat(&mut app);
    let issuer = device_issuer();
    issuer.release();
    on_codex(&mut app, issuer.port);
    app.runtime.add_account(codex::KEY, "Home").unwrap();
    stage_codex_login(&app.runtime);
    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    wait_for_login_note(&mut app);
    let under_way = "A login for Home is under way; it must finish or be cancelled first.";
    pick(&mut app, "Account", 0, "Work");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT], "logging out stays");
    press(&mut app, &[KeyCode::Esc]);
    let generation = app.runtime.credential_generation(codex::KEY, "Work");
    (app.runtime.remove_credential(codex::KEY, "Work", generation)).unwrap();
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty(), "no log-in choice");
    assert_eq!(note_row(&mut app).trim(), under_way);
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::List(_)), "nothing to choose");
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::Login {
        provider: codex::KEY,
        account: "Work".to_owned(),
        method: ashyo::auth::Method::Device,
    });
    assert_eq!(failure(&mut app).as_deref(), Some(under_way), "a stale list is refused");
    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_for_login_end(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    pick(&mut app, "Account", 0, "Work");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_IN_BROWSER, LOG_IN_DEVICE], "the choices are back");
}

fn entry_text(app: &mut App) -> Option<String> {
    let row = match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.current(),
        Some(Surface::Library(library)) => library.current(),
        _ => panic!("neither the settings nor the library is open"),
    };
    row.and_then(|row| row.entry.as_ref()).map(|entry| entry.text.clone())
}

fn drawn_rows(app: &mut App) -> Vec<String> {
    let (_, rows) = picker_box(app);
    rows.iter().filter_map(|row| row.split('│').nth(1)).map(|row| row.trim_end().to_owned()).collect()
}

#[test]
fn the_context_rows_are_checkboxes_edited_in_place() {
    let (mut app, _events) = start("context-row-checkboxes");
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    assert_eq!(value_of(&mut app, "Rows", 0).0, "6 of 6 enabled");
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Rows ")).unwrap();
    assert_eq!(
        drawn[at + 1..at + 7].iter().map(|row| row.trim_start_matches('❯').trim_start()).collect::<Vec<_>>(),
        ["[x] System prompt", "[x] Lore (early)", "[x] Persona", "[x] Character", "[x] Scenario", "[x] Lore (late)"],
        "one indented checkbox per row:\n{}",
        drawn.join("\n")
    );
    select_row(&mut app, "Rows", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app), "no JSON edit of the rows");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"), "↓ reaches the sub-rows");
    press(&mut app, &[KeyCode::Enter]);
    let rows = |app: &mut App| app.runtime.config().context_templates[0].rows.clone();
    assert!(!rows(&mut app)[0].enabled, "enter toggles and saves the row's flag");
    assert_eq!(value_of(&mut app, "Rows", 0).0, "5 of 6 enabled");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, vec!["Move down".to_owned(), "Edit prefix".to_owned()]));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes the menu");
    run_act(&mut app, "Move down");
    let sections: Vec<&str> = rows(&mut app).iter().map(|row| row.section.label()).collect();
    assert_eq!(sections[..2], ["Lore (early)", "System prompt"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"), "the highlight follows the row");
    assert_eq!(acts(&mut app), ["Move up", "Move down", "Edit prefix"]);
    run_act(&mut app, "Edit prefix");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Prefix".to_owned()), Some(String::new())));
    backs_to_menu(&mut app, "Edit prefix");
    type_text(&mut app, "S: ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    assert_eq!(rows(&mut app)[1].prefix, "S: ");
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt · S: "));
    press(&mut app, &[KeyCode::Up]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(rows(&mut app)[0].enabled, "a locked row's flag stays");
}

#[test]
fn a_character_s_greetings_are_checkboxes_edited_in_place() {
    let (mut app, _events) = start("greeting-checkboxes");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    library(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(value_of(&mut app, "Greetings", 0).0, "2 of 2 enabled");
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Greetings ")).unwrap();
    assert_eq!(drawn[at + 1..at + 4], ["    [x] Hi.", "    [x] Hello.", "    [ ]"], "{}", drawn.join("\n"));
    let greetings = |app: &mut App| {
        let config = app.runtime.config();
        let aria = config.characters.iter().find(|character| character.name == "Aria").unwrap();
        aria.greetings.iter().map(|greeting| (greeting.text.clone(), greeting.enabled)).collect::<Vec<_>>()
    };
    let greeting = |text: &str, enabled| (text.to_owned(), enabled);
    select_row(&mut app, "Greetings", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hi.", false), greeting("Hello.", true)]);
    assert_eq!(acts(&mut app), ["Edit text", "Delete"]);
    run_act(&mut app, "Edit text");
    replace(&mut app, "Howdy.");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    assert_eq!(greetings(&mut app)[0], greeting("Howdy.", false));
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ENTRY, Some("Howdy."));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app).len(), 2, "keep is the answer shown first");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true)]);
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some(""), "the blank last sub-row");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("", true)], "a blank enabled greeting");
    assert!(matches!(board_mode(&mut app), BoardMode::Edit(_)), "its text open");
    type_text(&mut app, "Welcome.");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("Welcome.", true)]);
}

#[test]
fn every_box_keeps_one_blank_beside_its_border_and_bar() {
    let (mut app, _events) = start("right-padding");
    let id = app.runtime.create_chat(None);
    for n in 0..30 {
        add_user_turn(&app, &id, &format!("message {n} {}", "word ".repeat(40)));
        saved_chat(&app, &format!("Chat {n}"));
    }
    app.perform(Action::OpenChat(id));
    let edge = |app: &mut App, (width, height): (u16, u16)| {
        let buffer = draw(app, width, height);
        let (border, _, window) = box_areas(buffer.area);
        let at = |x: u16, y: u16| buffer[(x, y)].symbol().to_owned();
        let padding: String = (window.y..window.bottom()).map(|y| at(border.right() - 2, y)).collect();
        let bar = window.right() - 1;
        let barred: Vec<u16> = (window.y..window.bottom()).filter(|&y| "█│".contains(&at(bar, y))).collect();
        let rows = if barred.is_empty() { (window.y..window.bottom()).collect() } else { barred.clone() };
        let end = if barred.is_empty() { window.right() } else { bar };
        let last = rows.iter().filter_map(|&y| (window.x..end).rev().find(|&x| at(x, y) != " ")).max().unwrap();
        let bar: String = barred.iter().map(|&y| at(bar, y)).collect();
        (padding, bar, border.right() - 1 - last)
    };
    let itemization = || {
        let prompt = Some(synthetic_prompt());
        let status = ItemizationStatus::Recorded;
        let itemization =
            context::Itemization { status, message_id: String::new(), turn_id: None, prompt, moved: false };
        Surface::Itemization(Box::new(Itemization::new(itemization)))
    };
    for (open, fits, reaches) in [
        ("/settings", (200, 80), true),
        ("/library", (200, 80), true),
        ("/chat", (200, 80), true),
        ("/keys", (200, 200), false),
        ("/tree", (200, 80), true),
        ("itemization", (200, 80), false),
    ] {
        if open == "itemization" {
            app.boxes.push(itemization());
        } else {
            command(&mut app, open);
        }
        let (padding, bar, gap) = edge(&mut app, fits);
        assert!(padding.trim().is_empty() && bar.is_empty(), "{open}: one blank before the border, no bar");
        assert!(gap == 2 || (!reaches && gap > 2), "{open}: fitting, a full row ends {gap} columns from the border");
        let (padding, bar, gap) = edge(&mut app, (80, 14));
        assert!(padding.trim().is_empty(), "{open}: one blank between the bar and the border");
        assert!(bar.contains('█'), "{open}: the bar is drawn");
        assert!(gap == 4 || (!reaches && gap > 4), "{open}: scrolling, a full row ends {gap} columns from the border");
        app.boxes.clear();
    }
}

#[test]
fn the_divider_sits_at_the_category_width_capped_at_half() {
    let (mut app, _events) = start("divider");
    command(&mut app, "/settings");
    let longest = CATEGORIES.iter().map(|category| category.name().chars().count()).max().unwrap() as u16;
    let mut capped = false;
    for width in 24..=160 {
        let buffer = draw(&mut app, width, 30);
        let (border, _, window) = box_areas(buffer.area);
        let content = border.width - 4;
        capped |= content % 2 == 1 && longest + 4 > content / 2;
        let divider = (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│").unwrap();
        assert_eq!(divider - window.x, (longest + 4).min(content / 2), "at {width} columns");
    }
    assert!(capped, "an odd content width where half of it binds");
}

fn add_long_turns(app: &App, id: &str, turns: std::ops::Range<usize>) {
    for n in turns {
        add_model_turn(app, id, &format!("Turn {n} opens.\n\nIt goes on.\n\nIt closes."), &format!("Thinks {n}."));
    }
}

fn long_chat(app: &mut App, count: usize) -> String {
    let id = app.runtime.create_chat(None);
    add_long_turns(app, &id, 0..count);
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn costs(app: &mut App, width: u16, height: u16) -> (usize, usize) {
    let wraps = super::chat::WRAPPED_BODIES.with(Cell::get);
    let rendered = blocks_rendered(|| {
        draw(app, width, height);
    });
    (rendered, super::chat::WRAPPED_BODIES.with(Cell::get) - wraps)
}

fn turn_id(app: &App, said: &str) -> String {
    let turns = shown_chat(app).turns();
    let turn = turns.iter().find(|turn| turn.message.as_ref().is_some_and(|message| message.content.contains(said)));
    turn.unwrap_or_else(|| panic!("no turn says {said:?}")).id.clone()
}

#[test]
fn a_frame_renders_and_wraps_only_the_blocks_it_shows() {
    let (mut app, _events) = start("virtual-frame");
    long_chat(&mut app, 200);
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "three paragraphs of each of the three blocks under the window");
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "the same window again");
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('g')]);
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "the top's three");
    assert_eq!(costs(&mut app, 80, 24), (0, 0));
}

#[test]
fn a_delete_move_or_insert_rebuilds_no_surviving_body() {
    let (mut app, events) = start("virtual-reorder");
    let id = long_chat(&mut app, 200);
    to_transcript(&mut app);
    costs(&mut app, 80, 24);
    app.perform(Action::DeleteTurn(turn_id(&app, "Turn 0 ")));
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "a delete above the window");
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Turn 199 opens");
    assert!(row(&buffer, y - 2).contains("#199 Assistant"), "renumbered: {}", row(&buffer, y - 2));
    assert_eq!(buffer[(0, y)].symbol(), "┃", "the mark on the newest");
    app.perform(Action::MoveTurn(turn_id(&app, "Turn 199 "), 197));
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "a move within the window");
    let buffer = draw(&mut app, 80, 24);
    let (moved, passed) = (row_of(&buffer, "Turn 199 opens"), row_of(&buffer, "Turn 198 opens"));
    assert!(moved < passed && row(&buffer, moved - 2).contains("#198 ") && row(&buffer, passed - 2).contains("#199 "));
    assert!(buffer[(0, moved)].symbol() == "┃" && buffer[(0, passed)].symbol() != "┃", "the mark goes with it");
    command(&mut app, "/delete");
    assert_eq!(costs(&mut app, 80, 24), (0, 3), "selecting moves the card column, rewrapping without reparsing");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "a tick");
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, row_of(&buffer, "Turn 199 opens") - 2).contains("✔ #198 "));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(costs(&mut app, 80, 24), (0, 3), "and leaving moves it back");
    let added = add_model_turn(&app, &id, "Turn 200 opens.\n\nIt goes on.\n\nIt closes.", "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    assert_eq!(costs(&mut app, 80, 24), (3, 1), "the inserted block's body alone");
    assert_shows(&mut app, "#200 Assistant");
}

#[test]
fn a_scheme_change_restyles_the_window_and_keeps_every_height() {
    let (mut app, _events) = start("virtual-scheme");
    long_chat(&mut app, 200);
    costs(&mut app, 80, 24);
    let shown = |app: &mut App| (rows(&draw(app, 80, 24)), app.transcript.blocks.total());
    let before = shown(&mut app);
    app.ui.color_scheme = ColorScheme::RoseGraphite;
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "the window's bodies alone");
    assert_eq!(shown(&mut app), before, "no height moves");
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Theme colors", 0);
    press(&mut app, &[KeyCode::Enter, KeyCode::Down]);
    assert!(settings(&mut app).previewed_scheme().is_some_and(|scheme| scheme != ColorScheme::RoseGraphite));
    let total = before.1;
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "the preview renders the window's bodies alone");
    assert_eq!(app.transcript.blocks.total(), total);
}

#[test]
fn a_delta_rewraps_only_the_live_block_at_any_length() {
    let (mut app, _events) = start("virtual-stream");
    let id = long_chat(&mut app, 200);
    costs(&mut app, 80, 24);
    set_live(&mut app, Generate::Send(String::new()));
    let mut reply = add_model_turn(&app, &id, "", "");
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    for content in ["Once", " upon", " a time."] {
        app.handle_event(delta(&id, &reply.id, content));
        assert_eq!(costs(&mut app, 80, 24).1, 1, "the live card's body alone after {content:?}");
    }
    reply.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(turn_event!(Finished, &id, reply.clone()));
    costs(&mut app, 80, 24);
    set_live(&mut app, Generate::Continue(reply.id.clone()));
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    for content in [" The end", " came."] {
        app.handle_event(delta(&id, &reply.id, content));
        assert_eq!(costs(&mut app, 80, 24).1, 1, "the continued turn's body alone after {content:?}");
    }
    assert_shows(&mut app, "  Once upon a time. The end came.");
}

#[test]
fn the_window_holds_its_rows_through_height_changes_above_it() {
    let (mut app, _events) = start("virtual-anchor");
    let id = app.runtime.create_chat(None);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, content_duration: 2.0, ..Figures::default() });
    add_long_turns(&app, &id, 0..200);
    app.perform(Action::OpenChat(id));
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    for _ in 0..101 {
        chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    }
    let top = |app: &mut App, width: u16| {
        let buffer = draw(app, width, 24);
        (row_of(&buffer, "Assistant"), row(&buffer, row_of(&buffer, "opens")).contains("Turn 100 opens"))
    };
    assert_eq!(top(&mut app, 80), (0, true), "the jump puts the card's first row at the top");
    ctrl(&mut app, 'o');
    assert_eq!(top(&mut app, 80), (0, true), "every block above opened");
    ctrl(&mut app, 'o');
    app.ui.render_markdown = false;
    assert_eq!(top(&mut app, 80), (0, true), "a flag changed");
    app.ui.render_markdown = true;
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    assert_eq!(top(&mut app, 80), (0, true), "the timing lines under the first header");
    let first = shown_chat(&app).turns()[1].message.clone().unwrap();
    app.perform(Action::EditMessage(first.id, "One.\n\nTwo.\n\nThree.\n\nFour.\n\nFive.".to_owned()));
    assert_eq!(top(&mut app, 80), (0, true), "an edit above");
    assert_eq!(top(&mut app, 100), (0, true), "a resize");
    assert_eq!(top(&mut app, 80), (0, true));
}

#[test]
fn the_anchor_rides_moves_and_deletes_and_the_pin_holds() {
    let (mut app, events) = start("virtual-anchor-turn");
    let id = app.runtime.create_chat(None);
    add_long_turns(&app, &id, 0..60);
    let tall = |name: &str| (0..15).map(|n| format!("{name} {n}.")).collect::<Vec<_>>().join("\n\n");
    for name in ["Tall", "Taller"] {
        add_model_turn(&app, &id, &tall(name), "");
    }
    app.perform(Action::OpenChat(id.clone()));
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    for _ in 0..30 {
        chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    }
    let top = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        assert_eq!(row_of(&buffer, "Assistant"), 0, "a card's first row at the top");
        text_row(&buffer, row_of(&buffer, "opens")).trim_start_matches(['┃', ' ']).to_owned()
    };
    assert_eq!(top(&mut app), "Turn 30 opens.");
    app.perform(Action::MoveTurn(turn_id(&app, "Turn 30 "), 31));
    assert_eq!(top(&mut app), "Turn 30 opens.", "the moved turn carries the window");
    app.perform(Action::DeleteTurn(turn_id(&app, "Turn 30 ")));
    assert_eq!(top(&mut app), "Turn 32 opens.", "deleted, the next surviving card's first row");
    for _ in 0..40 {
        chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    }
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Taller 0.")), (0, 1), "the last card on top");
    app.perform(Action::DeleteTurn(turn_id(&app, "Taller 0.")));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Tall 0.")), (0, 1), "the last deleted, the previous");
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    draw(&mut app, 80, 24);
    let added = add_model_turn(&app, &id, &tall("Newest"), "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    let buffer = draw(&mut app, 80, 24);
    assert!(app.transcript.pinned && row(&buffer, 17).contains("Newest 14."), "pinned as the tail grows");
}

fn fenced_chat(app: &mut App, count: usize) {
    let id = app.runtime.create_chat(None);
    for n in 0..count {
        add_user_turn(app, &id, &format!("Turn {n} opens.\n\n```\ncode\n```\n\nIt closes."));
    }
    app.perform(Action::OpenChat(id));
}

#[test]
fn the_scrollbar_settles_as_estimates_become_rows_shown() {
    let (mut app, _events) = start("virtual-scrollbar");
    fenced_chat(&mut app, 100);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('g')]);
    let mut buffer = draw(&mut app, 80, 24);
    assert_eq!(app.transcript.blocks.total(), 3 * 7 + 97 * 9, "three cards drawn, the rest estimated");
    for _ in 0..20 {
        let total = app.transcript.blocks.total();
        press(&mut app, &[KeyCode::Down; 5]);
        let next = draw(&mut app, 80, 24);
        assert_eq!(
            (0..15).map(|y| text_row(&next, y)).collect::<Vec<_>>(),
            (5..20).map(|y| text_row(&buffer, y)).collect::<Vec<_>>()
        );
        assert!(app.transcript.blocks.total() <= total);
        buffer = next;
    }
    assert_eq!(app.transcript.blocks.total(), 18 * 7 + 82 * 9, "settled where the window went");
}

#[test]
fn a_resize_flag_or_fold_wraps_only_the_window() {
    let (mut app, _events) = start("virtual-rewrap");
    long_chat(&mut app, 200);
    costs(&mut app, 80, 24);
    assert_eq!(costs(&mut app, 100, 24), (0, 3), "a resize rewraps the window's bodies");
    app.ui.highlight_dialogue = false;
    assert_eq!(costs(&mut app, 100, 24), (9, 3), "a flag renders them again");
    ctrl(&mut app, 'o');
    assert_eq!(costs(&mut app, 100, 24), (3, 6), "Ctrl-O renders the reasoning shown and rewraps the window");
}

#[test]
fn scrolling_up_steps_the_real_rows_of_estimated_cards() {
    let (mut app, _events) = start("virtual-scroll-up");
    fenced_chat(&mut app, 100);
    let mut buffer = draw(&mut app, 80, 24);
    for _ in 0..20 {
        mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
        let next = draw(&mut app, 80, 24);
        let shifted: Vec<String> = (3..20).map(|y| text_row(&next, y)).collect();
        assert_eq!(shifted, (0..17).map(|y| text_row(&buffer, y)).collect::<Vec<_>>(), "three rows up");
        buffer = next;
    }
}

#[test]
fn the_current_match_stays_on_its_row_as_heights_change() {
    let (mut app, _events) = start("virtual-search");
    long_chat(&mut app, 200);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "Turn 150 opens");
    press(&mut app, &[KeyCode::Enter]);
    let current = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        let y = row_of(&buffer, "Turn 150 opens");
        (buffer[(7, y)].bg, buffer[(7, y)].modifier.contains(Modifier::BOLD))
    };
    assert_eq!(current(&mut app), (P.accent, true));
    let first = shown_chat(&app).turns()[1].message.clone().unwrap();
    app.perform(Action::EditMessage(first.id, "One.\n\nTwo.\n\nThree.\n\nFour.\n\nFive.".to_owned()));
    assert_eq!(current(&mut app), (P.accent, true), "an edit above");
    ctrl(&mut app, 'o');
    assert_eq!(current(&mut app), (P.accent, true), "every block above opened");
}

#[test]
fn a_selection_holds_its_text_as_heights_above_settle() {
    let (mut app, _events) = start("virtual-selection");
    fenced_chat(&mut app, 100);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Turn 99 opens");
    assert_eq!(drag_select(&mut app, (7, y), (19, y)), "Turn 99 opens");
    for _ in 0..3 {
        press(&mut app, &[KeyCode::Up]);
        let buffer = draw(&mut app, 80, 24);
        let y = row_of(&buffer, "Turn 99 opens");
        assert!(buffer[(7, y)].bg == P.selection && buffer[(20, y)].bg != P.selection, "the band on its text");
        assert_eq!(app.selected_text().as_deref(), Some("Turn 99 opens"));
    }
    app.perform(Action::DeleteTurn(turn_id(&app, "Turn 99 ")));
    draw(&mut app, 80, 24);
    assert!(!app.selection.on && app.selected_text().is_none(), "its card deleted, the selection goes");
}

fn find(app: &mut App, query: &str) {
    press(app, &[KeyCode::Char('/')]);
    type_text(app, query);
    press(app, &[KeyCode::Enter]);
}

fn window_blocks(app: &mut App) -> usize {
    let mut shown: Vec<usize> = app.window(usize::from(app.layout.transcript)).iter().map(|((at, _), _)| *at).collect();
    shown.dedup();
    shown.len()
}

#[test]
fn a_search_matches_message_content_never_its_card_or_reasoning() {
    let (mut app, _events) = start("search-content");
    let id = app.runtime.create_chat(None);
    add_long_turns(&app, &id, 0..198);
    let figured = add_turn(&app, &id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = "Answer.".to_owned();
        message.reasoning = "Pondering deeply.".to_owned();
        message.provider = Some("koboldcpp".to_owned());
        message.model = Some("modelname".to_owned());
        message.time_created = queued();
        message.completion_tokens = 20;
        message.content_duration = 2.0;
        message.reasoning_duration = 3.0;
        Message::Model(message)
    });
    add_user_turn(&app, &id, "The last word.");
    app.perform(Action::OpenChat(id));
    app.perform(Action::ToggleTurn(figured.id));
    shown_chat_mut(&mut app).notes.push(super::chat::Note { after: 50, report: Report::Failure("boom".to_owned()) });
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    let time = super::format::time(queued());
    let card = ["Assistant", &time, "koboldcpp", "modelname", "Disabled", "#12 ", "Generation queued", "Thought for"];
    let drawn = |app: &App| {
        let rows = all_rows(app);
        rows.iter().map(|row| super::format::spans_text(&row.line.spans)).collect::<Vec<_>>().join("\n")
    };
    let found = |app: &mut App, query: &str| {
        find(app, query);
        app.transcript.matches.len()
    };
    for query in card.into_iter().chain(["Thinking", "error:"]) {
        assert!(drawn(&app).contains(query) && found(&mut app, query) == 0, "{query:?} is drawn, not content");
    }
    for open in [true, false] {
        ctrl(&mut app, 'o');
        for query in ["Pondering", "Thinks 5"] {
            assert!(drawn(&app).contains(query) == open && found(&mut app, query) == 0, "{query:?} is reasoning");
        }
    }
    for (query, count) in [("Turn 5 opens", 1), ("Answer", 1), ("goes on", 198)] {
        assert_eq!(found(&mut app, query), count, "{query:?}");
    }
}

#[test]
fn a_search_renders_each_message_once_and_wraps_only_the_window() {
    let (mut app, _events) = start("search-cost");
    let id = app.runtime.create_chat(None);
    let straddler = format!("Turn 50 {}hides a needle.", "word ".repeat(12));
    assert!(wrap_ranges(&straddler, 74).iter().all(|range| !straddler[range.clone()].contains("hides a needle")));
    for n in 0..200 {
        let said = match n {
            50 => straddler.clone(),
            _ if n % 50 == 0 => format!("Turn {n} hides a needle."),
            _ => format!("Turn {n} is hay."),
        };
        add_user_turn(&app, &id, &said);
    }
    app.perform(Action::OpenChat(id));
    let shown = costs(&mut app, 80, 24).0;
    to_transcript(&mut app);
    let wraps = super::chat::WRAPPED_BODIES.with(Cell::get);
    let rendered = blocks_rendered(|| find(&mut app, "hides a needle"));
    assert_eq!((rendered, app.transcript.matches.len()), (200 - shown, 4), "each unrendered message once");
    let top = |app: &mut App, wraps: usize| {
        let buffer = draw(app, 80, 24);
        let wrapped = super::chat::WRAPPED_BODIES.with(Cell::get) - wraps;
        (text_row(&buffer, 0).trim_start_matches(['┃', ' ']).split(' ').take(2).collect::<Vec<_>>().join(" "), wrapped)
    };
    let (said, wrapped) = top(&mut app, wraps);
    assert_eq!((said.as_str(), wrapped), ("Turn 0", window_blocks(&mut app)), "the match's line at the top");
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "no frame searches the transcript");
    let rendered = blocks_rendered(|| find(&mut app, "hides a needle"));
    assert_eq!((rendered, costs(&mut app, 80, 24)), (0, (0, 0)), "the same search again");
    for (code, turn, fresh) in [('n', "Turn 50", true), ('n', "Turn 100", true), ('N', "Turn 50", false)] {
        let wraps = super::chat::WRAPPED_BODIES.with(Cell::get);
        let rendered = blocks_rendered(|| press(&mut app, &[KeyCode::Char(code)]));
        let (said, wrapped) = top(&mut app, wraps);
        let expected = if fresh { window_blocks(&mut app) } else { 0 };
        assert_eq!((rendered, said.as_str(), wrapped), (0, turn, expected), "{code} to {turn}");
    }
    press(&mut app, &[KeyCode::Char('N'), KeyCode::Char('N')]);
    assert_eq!(top(&mut app, 0).0, "Turn 150", "wrapping");
}

#[test]
fn n_steps_through_current_matches_after_an_edit_or_delete() {
    let (mut app, _events) = start("search-current");
    let id = app.runtime.create_chat(None);
    for n in 0..5 {
        add_user_turn(&app, &id, &format!("needle {n}"));
    }
    app.perform(Action::OpenChat(id));
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let message = |app: &App, said: &str| {
        let turn = shown_chat(app).turns().iter().find(|turn| turn.id == turn_id(app, said)).cloned();
        turn.unwrap().message.unwrap().id
    };
    let (deleted, edited) = (message(&app, "needle 2"), message(&app, "needle 3"));
    app.perform(Action::DeleteTurn(turn_id(&app, "needle 2")));
    press(&mut app, &[KeyCode::Char('n')]);
    let found = |app: &App, id: &str| app.transcript.matches.iter().filter(|(message, _)| message == id).count();
    assert_eq!((app.transcript.matches.len(), found(&app, &deleted)), (4, 0), "the deleted message's are gone");
    app.perform(Action::EditMessage(edited.clone(), "One needle.\n\nNo match.\n\nTwo needles.".to_owned()));
    press(&mut app, &[KeyCode::Char('N')]);
    assert_eq!(app.transcript.matches.len(), 5);
    assert_eq!(app.transcript.matches.iter().filter(|(message, _)| *message == edited).count(), 2, "re-found");
    for _ in 0..5 {
        press(&mut app, &[KeyCode::Char('n')]);
        let (message, line) = app.transcript.matches[app.transcript.current].clone();
        let buffer = draw(&mut app, 80, 24);
        let said = &shown_chat(&app).turns().iter().find_map(|turn| turn.message.clone().filter(|m| m.id == message));
        let first = said.as_ref().unwrap().content.split("\n\n").nth(line / 2).unwrap().to_owned();
        assert!(rows(&buffer).iter().any(|row| row.ends_with(&first)), "{first:?} shown");
    }
}

#[test]
fn the_marks_jumps_wrap_only_the_window_of_a_long_transcript() {
    let (mut app, _events) = start("jump-cost");
    long_chat(&mut app, 200);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    let (shift, control, none) = (KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::NONE);
    let jumps = [
        (KeyCode::Home, control),
        (KeyCode::Down, shift),
        (KeyCode::Down, shift),
        (KeyCode::Char('G'), none),
        (KeyCode::Up, shift),
        (KeyCode::Char('g'), none),
        (KeyCode::End, control),
        (KeyCode::Up, shift),
    ];
    for (code, modifiers) in jumps {
        let wraps = super::chat::WRAPPED_BODIES.with(Cell::get);
        chord(&mut app, code, modifiers);
        draw(&mut app, 80, 24);
        let wrapped = super::chat::WRAPPED_BODIES.with(Cell::get) - wraps;
        assert!(wrapped <= window_blocks(&mut app), "{modifiers:?} {code:?} wrapped {wrapped}");
    }
}

#[test]
fn n_finds_matches_an_edit_added_after_an_empty_search() {
    let (mut app, _events) = start("search-empty");
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    assert!(app.transcript.matches.is_empty());
    let message = shown_chat(&app).turns()[3].message.clone().unwrap();
    app.perform(Action::EditMessage(message.id.clone(), "A needle.".to_owned()));
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(app.transcript.matches, [(message.id, 0)], "the edit's match is found");
    assert_eq!(text_row(&draw(&mut app, 80, 24), 0), "      A needle.", "and stepped to");
}

#[test]
fn ashyo_dark_paints_matches_in_prose_and_code_alike() {
    let (mut app, _events) = start("search-ashyo");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    reply_chat(&mut app, "A needle first.\n\n```rust\nlet needle = 1;\n```\n\nA needle last.");
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let buffer = draw(&mut app, 80, 24);
    let look = |text: &str| {
        let y = row_of(&buffer, text);
        let cell = &buffer[(column_of(&row(&buffer, y), "needle"), y)];
        (cell.bg, cell.fg, cell.modifier.contains(Modifier::BOLD))
    };
    let (blue, base) = (Color::Rgb(0x51, 0xaf, 0xef), Color::Rgb(0x0b, 0x0e, 0x12));
    let other = (Color::Rgb(0x39, 0x7a, 0xa7), Color::Rgb(0xdf, 0xdf, 0xdf), false);
    assert_eq!(look("A needle first"), (blue, base, true), "the current match, inverted");
    assert_eq!(look("let needle"), other, "another in code");
    assert_eq!(look("A needle last"), other, "another in prose");
}

#[test]
fn a_match_straddling_a_wrap_is_highlighted_on_both_rows() {
    let (mut app, _events) = start("search-straddle");
    let id = app.runtime.create_chat(None);
    for n in 0..2 {
        add_user_turn(&app, &id, &format!("Turn {n} goes, {}hides a needle.", "word ".repeat(11)));
    }
    app.perform(Action::OpenChat(id));
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "hides a needle");
    let buffer = draw(&mut app, 80, 24);
    for (n, look) in [(0, (P.accent, P.base)), (1, (P.search, P.search_text))] {
        let y = row_of(&buffer, &format!("Turn {n} goes,"));
        let line = row(&buffer, y);
        assert!(
            line.ends_with("hides") && row(&buffer, y + 1).trim_start_matches(['┃', ' ']).starts_with("a needle."),
            "{line:?}"
        );
        let hides = column_of(&line, "hides");
        let a = column_of(&row(&buffer, y + 1), "a needle");
        for (x, y) in [(hides, y), (hides + 4, y), (a, y + 1), (a + 7, y + 1)] {
            assert_eq!((buffer[(x, y)].bg, buffer[(x, y)].fg), look, "turn {n} at ({x}, {y})");
        }
        assert_eq!(buffer[(a + 8, y + 1)].bg, P.base, "the period is not the match");
    }
}

#[test]
fn a_match_in_a_cut_line_highlights_its_ellipsis() {
    let (mut app, _events) = start("search-cut");
    reply_chat(&mut app, "```\nlet said = \"a code line far too wide, its needle cut\";\n```");
    draw(&mut app, 40, 30);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let buffer = draw(&mut app, 40, 30);
    let y = row_of(&buffer, "let said");
    assert!(!row(&buffer, y).contains("needle") && buffer[(37, y)].symbol() == "…", "{:?}", row(&buffer, y));
    assert_eq!((buffer[(37, y)].bg, buffer[(36, y)].bg == P.accent), (P.accent, false), "the … stands for the match");
}
