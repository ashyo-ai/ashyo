//! No terminal and no network: a generation's events are fed to the application directly.

use std::cell::Cell;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ashyo::chat::{HumanMessage, Message, ModelMessage, Turn};
use ashyo::config::{ColorScheme, Kind};
use ashyo::provider::ModelProvider;
use ashyo::provider::{codex, koboldcpp, openrouter};
use ashyo::runtime::{Error, Paths, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::view::{ContextUsage, Control, TurnView};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use serde_json::{Map, Value, json};

use super::app::{
    Action, App, Docked, Focus, Generate, ListModels, Listing, Live, Report, Surface,
};
use super::board::{
    ACCOUNT_DELETION, ADD_ACCOUNT, Board, CANCEL_LOGIN, LOG_IN_BROWSER, LOG_IN_DEVICE, LOG_OUT,
    List, Mode as BoardMode, NOTHING_TO_ADD,
};
use super::clipboard;
use super::commands::{COMMANDS, Command as SlashCommand, Kind as ArgumentKind, argument_hint};
use super::completion::Source;
use super::editor::Editor;
use super::field::{Field, Target};
use super::format::{wrap, wrap_ranges};
use super::frame::{Layout, QUIT_QUESTION, box_areas};
use super::input::NO_CHAT;
use super::inspector::Itemization;
use super::keyshelp;
use super::library::{DELETE_ITEM, EMPTY, Library, NEW_ITEM};
use super::picker::{Mode, Row};
use super::settings::{CATEGORIES, Category, NO_ACCOUNT, PendingLogin, Settings};
use super::terminal;
use super::theme::{P, palette};
use super::tree::Tree;

fn config() -> Value {
    json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions", "port": 5002}
        ],
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her.", "greetings": ["Hi.", "Hello."]}]
    })
}

fn runtime(name: &str) -> Arc<Runtime> {
    runtime_with(name, config())
}

fn runtime_with(name: &str, config: Value) -> Arc<Runtime> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("tmp")
        .join("tui")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        credentials_file: root.join("auth.json"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config.to_string()).unwrap();
    Arc::new(Runtime::prepare(paths).unwrap())
}

/// On the chat picker, its clock stopped at the time [`advance`] moves, and no clipboard tool.
fn launch(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    launch_on(runtime(name))
}

/// The runtime's events are forwarded to the application too.
fn launch_on(runtime: Arc<Runtime>) -> (App, mpsc::Sender<StreamEvent>) {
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
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = Rc::clone(&now);
    app.clock = Box::new(move || clock.get());
    app.read_clipboard = Box::new(|| Err("no tool".to_owned()));
    CLOCKS.with(|clocks| clocks.borrow_mut().push(now));
    (app, sender)
}

/// [`launch`], the picker it starts on closed.
fn start(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    let (mut app, events) = launch(name);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    (app, events)
}

/// Start a new chat and show it, as `/new` does.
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

/// Mark `generate` streaming into the shown chat, as its thread would run it.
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

/// The picker's rows as they read: each chat's name, a rule as `─`.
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

/// The picker box's title row, and its window's rows, as drawn at 120 by 30.
fn picker_box(app: &mut App) -> (String, Vec<String>) {
    box_at(app, 120, 30)
}

/// Title row, then the window's rows less the bar column, trailing blanks trimmed.
fn box_at(app: &mut App, width: u16, height: u16) -> (String, Vec<String>) {
    let buffer = draw(app, width, height);
    let (_, title, window) = box_areas(buffer.area);
    let title = cells(&buffer, title.y, title.x, title.right())
        .trim_end()
        .to_owned();
    let rows = (window.y..window.bottom())
        .map(|y| {
            cells(&buffer, y, window.x, window.right() - 1)
                .trim_end()
                .to_owned()
        })
        .collect();
    (title, rows)
}

/// A chat saved on disk named `name`, closed.
fn saved_chat(app: &App, name: &str) -> String {
    let id = app.runtime.create_chat(None);
    app.runtime.rename_chat(&id, name).unwrap();
    app.runtime.close_chat(&id).unwrap();
    id
}

thread_local! {
    /// The clocks of the applications made on this thread, the last the one [`advance`] moves.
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

fn char_keys(text: &str) -> Vec<KeyCode> {
    text.chars().map(KeyCode::Char).collect()
}

fn type_text(app: &mut App, text: &str) {
    press(app, &char_keys(text));
}

/// Select all of the prompt's text and type `text` over it.
fn replace(app: &mut App, text: &str) {
    ctrl(app, 'a');
    type_text(app, text);
}

fn to_transcript(app: &mut App) {
    chord(app, KeyCode::Up, KeyModifiers::CONTROL);
}

/// Send `text` from the composer, in place of what it holds.
fn command(app: &mut App, text: &str) {
    app.focus = Focus::Composer;
    replace(app, text);
    press(app, &[KeyCode::Enter]);
}

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
    app.handle_input(Event::Mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }));
}

fn click(app: &mut App, x: u16, y: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
}

fn drag_select(app: &mut App, from: (u16, u16), to: (u16, u16)) -> String {
    drag(app, from, to);
    app.selected_text().unwrap()
}

/// Presses the left button at `from` and releases it at `to`.
fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal.backend().buffer().clone()
}

/// Row `y` of `buffer`, trailing blanks trimmed.
fn row(buffer: &Buffer, y: u16) -> String {
    let line: String = (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect();
    line.trim_end().to_owned()
}

/// The cells of row `y` of `buffer` from column `from` up to `to`.
fn cells(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to).map(|x| buffer[(x, y)].symbol()).collect()
}

fn row_of(buffer: &Buffer, text: &str) -> u16 {
    (0..buffer.area.height)
        .find(|&y| row(buffer, y).contains(text))
        .unwrap_or_else(|| panic!("no row holds {text:?}"))
}

/// Counts one cell per character.
fn column_of(line: &str, text: &str) -> u16 {
    let at = (line.find(text)).unwrap_or_else(|| panic!("no {text:?} in {line:?}"));
    line[..at].chars().count() as u16
}

/// Row `y` of `buffer` less its last column, where a bar is drawn, trailing blanks trimmed.
fn text_row(buffer: &Buffer, y: u16) -> String {
    cells(buffer, y, 0, buffer.area.width - 1)
        .trim_end()
        .to_owned()
}

fn rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height).map(|y| row(buffer, y)).collect()
}

/// The screen as `app` draws it on a terminal of 160 by 50 cells, one line per row.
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

/// The model picker, a box's list, a connection test, or the inspector loading.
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

/// Apply the events that arrive until `done` holds, failing after ten seconds.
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

/// Once awaited answers arrive: the status row's report, or the open chat's last note.
fn take_report(app: &mut App) -> Option<Report> {
    settle(app);
    if let Some(report) = app.notice.take() {
        return Some(report);
    }
    app.chat
        .as_mut()
        .and_then(|chat| chat.notes.pop())
        .map(|note| note.report)
}

/// Consumes the last report.
fn notice(app: &mut App) -> Option<String> {
    match take_report(app) {
        Some(Report::Notice(message)) => Some(message),
        Some(Report::Failure(message)) => panic!("a failure, {message:?}, where a notice was"),
        None => None,
    }
}

/// Consumes the last report.
fn failure(app: &mut App) -> Option<String> {
    match take_report(app) {
        Some(Report::Failure(message)) => Some(message),
        Some(Report::Notice(message)) => panic!("a notice, {message:?}, where a failure was"),
        None => None,
    }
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

/// Open a new chat and seed it with the character's greetings through the settings box.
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

/// As the status row counts them; none for Appearance.
fn unsaved(app: &mut App) -> Option<usize> {
    let category = settings_category(app);
    settings(app).content.changes_in(category)
}

/// `nth` counts from 0; the rows end up focused.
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

/// `nth` counts from 0; typed over the value and saved.
fn set_field(app: &mut App, label: &str, nth: usize, text: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    replace(app, text);
    press(app, &[KeyCode::Enter]);
}

/// `nth` counts from 0.
fn pick(app: &mut App, label: &str, nth: usize, choice: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    choose(app, choice);
}

/// Leaves its rows focused.
fn open_settings(app: &mut App, category: Category) {
    command(app, "/settings");
    open_category(app, category);
}

/// Highlight `category` in the settings box by its keys, and focus its rows.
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

/// `nth` counts from 0; also whether it is overridden.
fn value_of(app: &mut App, label: &str, nth: usize) -> (String, bool) {
    let row = (settings(app).rows.iter())
        .filter(|row| row.label == label && !row.is_heading())
        .nth(nth)
        .unwrap_or_else(|| panic!("no row {label:?}"));
    (row.value.clone().unwrap_or_default(), row.overridden)
}

fn board_mode(app: &mut App) -> &mut BoardMode {
    match app.boxes.last_mut() {
        Some(Surface::Settings(settings)) => &mut settings.mode,
        Some(Surface::Library(library)) => &mut library.mode,
        _ => panic!("neither the settings nor the library is open"),
    }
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
    list.shown()
        .iter()
        .map(|choice| choice.label.clone())
        .collect()
}

/// Choose the row labeled `label` from the list up, moving the highlight to it by ↑ and ↓.
fn choose(app: &mut App, label: &str) {
    let labels = list_labels(app);
    let at = (labels.iter().position(|shown| shown == label))
        .unwrap_or_else(|| panic!("no {label:?} in {labels:?}"));
    while box_list(app).cursor != at {
        let code = if box_list(app).cursor < at {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        press(app, &[code]);
    }
    press(app, &[KeyCode::Enter]);
}

fn box_title(app: &mut App) -> String {
    picker_box(app).0
}

/// The description rows' first line, as the box draws it at 120 by 30.
fn description_row(app: &mut App) -> String {
    let (_, rows) = picker_box(app);
    let rule = rows.iter().position(|row| row.starts_with("────")).unwrap();
    rows[rule + 1].clone()
}

/// Behind the application's back; returns the turn as the runtime shows it.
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
    add_turn(app, id, |chat| {
        Message::Human(HumanMessage::new(chat, content.to_owned()))
    })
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
        StreamEvent::$variant {
            chat_id: $chat_id.to_owned(),
            turn: $turn,
        }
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

fn assert_synced(app: &App) {
    let chat = shown_chat(app);
    assert_eq!(
        chat.view.turns,
        app.runtime.chat_view(&chat.id).unwrap().turns
    );
}

fn transcript(app: &App) -> Vec<String> {
    let turns = &shown_chat(app).view.turns;
    turns
        .iter()
        .map(|turn| {
            turn.message
                .as_ref()
                .map_or_else(String::new, |m| m.content.clone())
        })
        .collect()
}

/// A chat with `count` user turns, opened, its composer focused.
fn chat_with_turns(app: &mut App, count: usize) -> String {
    let id = app.runtime.create_chat(None);
    for n in 0..count {
        add_user_turn(app, &id, &format!("message {n}"));
    }
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn composer(app: &App) -> &str {
    app.composer.text()
}

fn fg_at(buffer: &Buffer, x: u16, y: u16) -> Color {
    buffer[(x, y)].fg
}

// The editor, the fields, and wrapping.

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
    assert_eq!(
        editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
        None
    );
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
        |integer| Field::new(Target::Sampler("top_k"), Control::Number, json!(40)).integer(integer);
    assert_eq!(number(true).text(), "40");
    assert_eq!(number(true).parse(" 12 "), Ok(json!(12)));
    assert_eq!(number(true).parse(""), Ok(json!(null)));
    assert!(number(true).parse("1.5").is_err());
    assert_eq!(number(false).parse("1.5"), Ok(json!(1.5)));
    let list = Field::new(Target::GlobalBans, Control::BannedTokens, json!(["a", "b"]));
    assert_eq!(list.text(), "a\nb");
    assert_eq!(list.parse("a\n\n c \n"), Ok(json!(["a", "c"])));
    let order = Field::new(
        Target::Sampler("sampler_order"),
        Control::Orderable,
        json!([1, 0]),
    );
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
    assert_eq!(
        wrap(" b", 10),
        [" b"],
        "a line keeps the spaces it begins with"
    );
    assert_eq!(wrap("a\n  b c", 4), ["a", "  b", "c"]);
    assert_eq!(wrap("   ", 2), ["  ", " "]);
    let text = "one two\nthree";
    let ranges = wrap_ranges(text, 4);
    assert_eq!(ranges, [0..3, 4..7, 8..12, 12..13]);
}

// The frame.

#[test]
fn the_row_budget_is_gos_at_every_size() {
    let (mut app, _events) = start("row-budget");
    draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(
        (
            layout.transcript,
            layout.body,
            layout.dock,
            layout.status_top()
        ),
        (20, 1, 0, 23)
    );
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 20), "─".repeat(80));
    assert_eq!(row(&buffer, 21), "❯");
    assert_eq!(row(&buffer, 22), "─".repeat(80));
    app.focus = Focus::Composer;
    for _ in 0..7 {
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    assert_eq!((app.layout.transcript, app.layout.body), (16, 5));
    draw(&mut app, 80, 12);
    assert_eq!((app.layout.transcript, app.layout.body), (5, 4));
    assert_eq!(Layout::new(12, false, None, 9, 0).transcript, 5);
    let prompted = Layout::new(24, true, Some((2, 1)), 1, 0);
    assert_eq!(
        (
            prompted.transcript,
            prompted.activity,
            prompted.prompt,
            prompted.prompt_content,
            prompted.body
        ),
        (15, 2, 3, 1, 1)
    );
    let capped = Layout::new(20, false, Some((2, 30)), 1, 0);
    assert_eq!((capped.prompt, capped.prompt_content), (8, 6));
    let squeezed = Layout::new(12, true, Some((2, 30)), 1, 0);
    assert_eq!((squeezed.prompt, squeezed.prompt_content), (2, 0));
    let docked = Layout::new(24, false, None, 1, 4);
    assert_eq!((docked.dock, docked.transcript), (4, 16));
    let tight = Layout::new(12, false, None, 1, 10);
    assert_eq!((tight.dock, tight.transcript), (3, 5));
}

#[test]
fn below_24_by_12_the_resize_notice_is_drawn_and_input_held() {
    let (mut app, _events) = start("resize");
    let buffer = draw(&mut app, 23, 12);
    let shown = rows(&buffer).join(" ");
    let words: Vec<&str> = shown.split_whitespace().collect();
    assert_eq!(
        words.join(" "),
        "Terminal too small: need at least 24 columns (have 23). Please resize."
    );
    let first = (0..12).find(|&y| !row(&buffer, y).is_empty()).unwrap();
    let x = (0..23)
        .find(|&x| buffer[(x, first)].symbol() != " ")
        .unwrap();
    assert_eq!(fg_at(&buffer, x, first), P.error);
    let buffer = draw(&mut app, 30, 8);
    assert!(
        rows(&buffer)
            .join(" ")
            .contains("need at least 12 rows (have 8)")
    );
    ctrl(&mut app, 's');
    assert!(app.boxes.is_empty());
    draw(&mut app, 80, 24);
    ctrl(&mut app, 's');
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))));
}

#[test]
fn a_box_has_gos_border_padding_title_and_scrollbar() {
    let (mut app, _events) = start("box");
    draw(&mut app, 80, 24);
    command(&mut app, "/keys");
    assert!(matches!(app.boxes.last(), Some(Surface::Keys(0))));
    let buffer = draw(&mut app, 80, 24);
    let (border, title, window) = box_areas(buffer.area);
    assert_eq!(
        (border.x, border.y, border.width, border.height),
        (11, 3, 58, 18)
    );
    assert_eq!(buffer[(11, 3)].symbol(), "╭");
    assert_eq!(buffer[(68, 3)].symbol(), "╮");
    assert_eq!(buffer[(11, 20)].symbol(), "╰");
    assert_eq!(fg_at(&buffer, 11, 3), P.border_accent);
    assert_eq!(buffer[(10, 10)].symbol(), " ", "a cell outside the border");
    assert_eq!(
        buffer[(12, 10)].symbol(),
        " ",
        "a cell of padding inside it"
    );
    assert_eq!((title.x, title.y, window.y), (13, 4, 6));
    assert_eq!(
        cells(&buffer, 4, 11, 69),
        format!("│ keys — ↑↓ scroll, esc: close{}│", " ".repeat(27))
    );
    assert!(buffer[(13, 4)].modifier.contains(Modifier::BOLD));
    assert_eq!(cells(&buffer, 5, 11, 69), format!("│{}│", " ".repeat(56)));
    assert!(row(&buffer, 6).contains("enter"));
    let bar = window.right() - 1;
    assert_eq!(buffer[(bar, window.y)].symbol(), "█");
    assert_eq!(fg_at(&buffer, bar, window.y), P.accent);
    assert_eq!(buffer[(bar, window.bottom() - 1)].symbol(), "│");
    assert_eq!(fg_at(&buffer, bar, window.bottom() - 1), P.border);
    click(&mut app, 1, 1);
    assert!(
        !app.boxes.is_empty(),
        "a click outside the box does nothing"
    );
    type_text(&mut app, "q");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the box owns every key");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    let buffer = draw(&mut app, 200, 120);
    assert_eq!(fg_at(&buffer, 0, 0), P.text);
    command(&mut app, "/keys");
    let buffer = draw(&mut app, 200, 200);
    let (_, title, window) = box_areas(buffer.area);
    let (border, _, _) = box_areas(buffer.area);
    let text = cells(&buffer, title.y, border.x, border.right());
    assert_eq!(text.trim_end_matches(['│', ' ']), "│ keys — esc: close");
    assert_eq!(
        buffer[(window.right() - 1, window.y)].symbol(),
        " ",
        "no bar when it fits"
    );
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
        "the picker scrolls wherever the pointer is, bringing its highlight"
    );
    press(&mut app, &[KeyCode::Esc]);
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    let bottom = app.transcript.offset;
    assert!(app.transcript.pinned && bottom > 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    assert_eq!(app.transcript.offset, bottom - 3);
    assert!(!app.transcript.pinned);
    draw(&mut app, 80, 24);
    assert_eq!(
        app.transcript.offset,
        bottom - 3,
        "the window holds its place"
    );
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 23);
    assert_eq!(
        app.transcript.offset, bottom,
        "the status row scrolls the transcript"
    );
    for n in 0..9 {
        type_text(&mut app, &format!("line {n}"));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    let bottom = app.transcript.offset;
    let top = app.layout.composer_top();
    assert_eq!(app.composer_offset, 5);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 2);
    draw(&mut app, 80, 24);
    assert_eq!(app.composer_offset, 2, "the composer's window moves");
    assert_eq!(app.transcript.offset, bottom, "and the transcript stays");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(buffer[(79, top + 1)].symbol(), "│");
    assert_eq!(buffer[(79, top + 3)].symbol(), "█");
    ctrl(&mut app, 'a');
    type_text(&mut app, "/");
    draw(&mut app, 80, 12);
    let dock = app.layout;
    assert_eq!(dock.dock, 3);
    mouse(&mut app, MouseEventKind::ScrollDown, 5, dock.dock_top());
    let open = app.dock.as_ref().unwrap();
    assert_eq!(
        (open.offset, open.cursor),
        (3, 3),
        "the dock scrolls, bringing the highlight"
    );
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/keys");
    mouse(&mut app, MouseEventKind::ScrollDown, 0, 0);
    assert!(
        matches!(app.boxes.last(), Some(Surface::Keys(3))),
        "a box scrolls wherever the pointer is"
    );
}

#[test]
fn focus_moves_by_chord_and_by_click() {
    let (mut app, _events) = start("focus");
    chat_with_turns(&mut app, 2);
    assert_eq!(app.focus, Focus::Composer);
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.composer_top();
    assert_eq!(buffer[(0, top + 1)].symbol(), "❯");
    assert_eq!(fg_at(&buffer, 0, top + 1), P.accent);
    assert!((0..top).all(|y| buffer[(0, y)].symbol() != "┃"));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Composer, "nothing past the bottom");
    to_transcript(&mut app);
    assert_eq!(app.focus, Focus::Transcript);
    to_transcript(&mut app);
    assert_eq!(app.focus, Focus::Transcript, "nothing past the top");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, 0, top + 1), P.muted);
    let marks: Vec<u16> = (0..top)
        .filter(|&y| buffer[(0, y)].symbol() == "┃")
        .collect();
    assert_eq!(marks.len(), 2, "the selected message's rows");
    assert_eq!(fg_at(&buffer, 0, marks[0]), P.accent);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        (app.focus, app.docked.is_some()),
        (Focus::Prompt, true),
        "tab docks the marked message's actions, which take focus as they dock"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(app.focus, Focus::Transcript, "and give it back");
    click(&mut app, 10, top + 1);
    assert_eq!(app.focus, Focus::Composer);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(app.focus, Focus::Composer);
    click(&mut app, 10, 2);
    assert_eq!(app.focus, Focus::Transcript);
    click(&mut app, 10, 23);
    assert_eq!(
        app.focus,
        Focus::Transcript,
        "the status row focuses nothing"
    );
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert_eq!(app.focus, Focus::Prompt);
    draw(&mut app, 80, 24);
    let y = app.layout.composer_top() + 1;
    click(&mut app, 10, y);
    assert_eq!(app.focus, Focus::Composer);
    let y = app.layout.prompt_top() + 1;
    click(&mut app, 10, y);
    assert_eq!(app.focus, Focus::Prompt);
}

#[test]
fn the_composer_draws_the_spaces_a_line_begins_with() {
    let (mut app, _events) = start("composer-leading-spaces");
    app.focus = Focus::Composer;
    type_text(&mut app, "  hi");
    let buffer = draw(&mut app, 40, 20);
    let y = app.layout.composer_top() + 1;
    assert_eq!(row(&buffer, y), "❯   hi");
    assert_eq!(app.composer.editor.place(30, 1), (0, 1));
}

#[test]
fn the_composer_edits_undoes_and_redoes_as_gos() {
    let (mut app, _events) = start("composer-keys");
    app.focus = Focus::Composer;
    type_text(&mut app, "hello there world");
    chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.composer.editor.cursor(), "hello there ".len());
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), "hello world");
    press(&mut app, &[KeyCode::Home]);
    chord(&mut app, KeyCode::Delete, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), " world");
    chord(&mut app, KeyCode::Right, KeyModifiers::ALT);
    press(&mut app, &[KeyCode::End]);
    assert_eq!(app.composer.editor.cursor(), " world".len());
    ctrl(&mut app, 'a');
    assert_eq!(app.composer.editor.selected_text(), Some(" world"));
    for (c, modifiers) in [
        ('k', KeyModifiers::CONTROL),
        ('w', KeyModifiers::CONTROL),
        ('e', KeyModifiers::CONTROL),
        ('d', KeyModifiers::CONTROL),
        ('d', KeyModifiers::ALT),
        ('b', KeyModifiers::ALT),
    ] {
        press(&mut app, &[KeyCode::Left]);
        let before = (composer(&app).to_owned(), app.composer.editor.cursor());
        chord(&mut app, KeyCode::Char(c), modifiers);
        let after = (composer(&app).to_owned(), app.composer.editor.cursor());
        assert_eq!(before, after, "a readline chord is unbound");
    }
    press(&mut app, &[KeyCode::End]);
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    chord(
        &mut app,
        KeyCode::Left,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(app.composer.editor.selected_text(), Some("world"));
    for (code, modifiers) in [
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        press(&mut app, &[KeyCode::End]);
        chord(&mut app, code, modifiers);
    }
    assert_eq!(composer(&app), " world\n\n\n");

    let (mut app, _events) = start("composer-undo");
    app.focus = Focus::Composer;
    type_text(&mut app, "hello world");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "hello ");
    assert_eq!(app.composer.editor.cursor(), "hello ".len());
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "hello ");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "hello world");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "hello world");
    ctrl(&mut app, 'u');
    type_text(&mut app, "there");
    ctrl(&mut app, 'r');
    assert_eq!(
        composer(&app),
        "hello there",
        "an edit after an undo drops the redo"
    );
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace]);
    type_text(&mut app, "abc");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    assert_eq!(composer(&app), "a");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "abc", "a run of deletions is one step");
    app.handle_input(Event::Paste("def".to_owned()));
    assert_eq!(composer(&app), "abcdef");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "abc", "a paste is one step");
    press(&mut app, &[KeyCode::Left]);
    type_text(&mut app, "X");
    assert_eq!(composer(&app), "abXc");
    ctrl(&mut app, 'u');
    assert_eq!((composer(&app), app.composer.editor.cursor()), ("abc", 2));
    ctrl(&mut app, 'a');
    type_text(&mut app, "/settings/sub/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(
        composer(&app),
        "/settings/",
        "a word delete stops at the slash"
    );
    chord(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(composer(&app), "/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), "");
}

#[test]
fn a_drag_selects_text_that_copies_unwrapped_and_a_click_takes_it_down() {
    let (mut app, _events) = start("selection");
    let id = app.runtime.create_chat(None);
    let said = "The quick brown fox jumps over the lazy dog and keeps running far away";
    add_user_turn(&app, &id, said);
    app.perform(Action::OpenChat(id));
    let buffer = draw(&mut app, 40, 20);
    let first = row_of(&buffer, "The quick");
    assert_eq!(
        row(&buffer, first),
        "    The quick brown fox jumps over the"
    );
    assert_eq!(
        row(&buffer, first + 1),
        "    lazy dog and keeps running far"
    );
    assert_eq!(row(&buffer, first + 2), "    away");
    drag(&mut app, (8, first), (30, first + 2));
    assert!(app.selection.on);
    let copied = app.selected_text().unwrap();
    assert!(
        said.starts_with("The quick") && said.contains(&copied),
        "{copied:?}"
    );
    assert_eq!(copied, &said["The ".len()..]);
    assert!(!copied.contains('\n'), "{copied:?}");
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(buffer[(8, first)].bg, P.selection);
    assert_ne!(buffer[(7, first)].bg, P.selection);
    assert_eq!(buffer[(2, first + 1)].bg, P.selection);
    assert_eq!(buffer[(7, first + 2)].bg, P.selection);
    ctrl(&mut app, 'c');
    assert_eq!(app.output, [clipboard::copy(&copied)]);
    assert!(!app.selection.on);
    assert!(!app.quit);
    drag(&mut app, (8, first), (13, first));
    assert_eq!(app.selected_text().as_deref(), Some("quick "));
    click(&mut app, 3, first);
    assert!(
        !app.selection.on,
        "a click takes it down and selects nothing"
    );
    assert_eq!(app.focus, Focus::Transcript);

    draw(&mut app, 40, 20);
    let y = app.layout.composer_top() + 1;
    click(&mut app, 3, y);
    type_text(&mut app, "cut this out");
    draw(&mut app, 40, 20);
    let y = app.layout.composer_top() + 1;
    drag(&mut app, (5, y), (10, y));
    assert_eq!(app.composer.editor.selected_text(), Some(" this"));
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(buffer[(7, y)].bg, P.selection);
    ctrl(&mut app, 'x');
    assert_eq!(composer(&app), "cut out");
    assert_eq!(app.output.last(), Some(&clipboard::copy(" this")));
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
    assert_eq!(
        text_row(&buffer, top),
        "❯ chat       Open a chat, or start a temporary one"
    );
    assert_eq!(text_row(&buffer, top + 3), "  inspector  Inspector: off");
    assert_eq!(text_row(&buffer, top + 9), "  rename     Rename the chat");
    assert_eq!(buffer[(0, top)].fg, P.accent);
    assert_eq!(buffer[(10, top)].bg, P.selected_bg);
    assert_eq!(fg_at(&buffer, 13, top + 1), P.muted);
    assert_eq!(row(&buffer, app.layout.composer_top() + 1), "❯ /");
    press(&mut app, &[KeyCode::Down; 13]);
    assert_eq!(
        app.dock.as_ref().unwrap().cursor,
        11,
        "the highlight stops at the end"
    );
    type_text(&mut app, "l");
    assert_eq!(names(&app), ["/library"]);
    press(&mut app, &[KeyCode::Backspace]);
    type_text(&mut app, "s");
    assert_eq!(names(&app), ["/settings"]);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "/settings");
    assert_eq!(names(&app), ["/settings"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none());
    assert_eq!(composer(&app), "/settings");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(names(&app), ["/settings"], "an edit derives the dock again");
    ctrl(&mut app, 'a');
    type_text(&mut app, "/k");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        matches!(app.boxes.last(), Some(Surface::Keys(0))),
        "enter runs the command"
    );
    assert_eq!(composer(&app), "");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "/nope");
    assert!(app.dock.is_none());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(notice(&mut app).as_deref(), Some("unknown command /nope"));
    type_text(&mut app, "hello /k");
    assert!(app.dock.is_none(), "a command starts the message");

    ctrl(&mut app, 'a');
    type_text(&mut app, "/chat ");
    let dock = app.dock.as_ref().unwrap();
    assert_eq!(names(&app), ["temp"], "an argument's values");
    assert!(dock.untouched());
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, app.layout.dock_top()), "❯ temp");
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
    ctrl(&mut app, 'a');
    type_text(&mut app, "/chat x");
    assert!(app.dock.is_none());
    ctrl(&mut app, 'a');
    type_text(&mut app, "/rename ");
    assert!(app.dock.is_none(), "free text offers nothing");
    ctrl(&mut app, 'a');
    type_text(&mut app, "/chat te");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        shown_chat(&app).view.temporary,
        "enter takes the value and sends"
    );
}

#[test]
fn a_commands_argument_hint_follows_its_name() {
    let table = [SlashCommand {
        name: "/rename",
        argument: Some("[<title>]"),
        kind: ArgumentKind::Text,
        description: "Rename the chat",
    }];
    assert_eq!(
        argument_hint(&table, "/rename ").as_deref(),
        Some("<title>")
    );
    assert_eq!(
        argument_hint(&table, "  /rename ").as_deref(),
        Some("<title>")
    );
    assert_eq!(argument_hint(&table, "/rename"), None);
    assert_eq!(argument_hint(&table, "/rename x"), None);
    assert_eq!(argument_hint(COMMANDS, "/keys "), None);
}

#[test]
fn the_key_help_lists_every_binding_and_every_command() {
    let (mut app, _events) = start("keys");
    draw(&mut app, 120, 40);
    command(&mut app, "/keys");
    let mut shown = Vec::new();
    for _ in 0..40 {
        shown.extend(box_at(&mut app, 200, 40).1);
        press(&mut app, &[KeyCode::PageDown]);
    }
    let shown = shown.join("\n");
    for command in COMMANDS {
        assert!(shown.contains(command.name), "{} not listed", command.name);
        assert!(
            shown.contains(command.description),
            "{}:\n{shown}",
            command.description
        );
    }
    for keys in [
        "enter",
        "shift+enter / alt+enter / ctrl+j",
        "ctrl+up / ctrl+down",
        "pageup / pagedown",
        "mouse wheel",
        "mouse drag",
        "ctrl+c (selection)",
        "ctrl+x (composer selection)",
        "ctrl+u / ctrl+r (composer focused)",
        "ctrl+a (composer)",
        "ctrl+v",
        "esc esc",
        "ctrl+c ctrl+c",
        "tab (transcript focused)",
        "tab / enter / esc (actions docked)",
        "up / down (actions docked)",
        "enter / esc (editing a message)",
        "shift+up / shift+down",
        "ctrl+home / ctrl+end",
        "g / G, home / end (transcript focused)",
        "n / N (transcript focused)",
        "ctrl+o",
        "ctrl+s",
        "typing (picker open)",
        "tab (picker open)",
        "tab (tree open)",
        "typing (tree open)",
        "ctrl+l (tree open)",
        "ctrl+f (tree open)",
        "left / right (tree open)",
        "home / end (tree open)",
        "left / right (settings or library open)",
        "enter (settings open)",
        "tab (settings open)",
        "tab / enter / esc (unsaved changes)",
        "enter (library open)",
        "tab (library open)",
        "esc (settings or library open)",
    ] {
        assert!(shown.contains(keys), "{keys:?} not listed:\n{shown}");
    }
    for (keys, description) in keyshelp::entries(true, false) {
        for letter in [
            "e ", "t ", "d ", "x ", "v ", "p ", "i ", "c ", "z ", "K ", "J ", "R ",
        ] {
            assert!(
                !(keys.starts_with(letter) && keys.contains("transcript focused")),
                "{keys:?} binds a letter the transcript no longer takes: {description}"
            );
        }
    }
    for gone in ["(library)", "n / i / r / x", "(text prompt)", "(question)"] {
        assert!(
            (keyshelp::entries(true, false).iter()).all(|(keys, _)| !keys.contains(gone)),
            "{gone:?} went with the library screen and its modals"
        );
    }
    assert!(!shown.contains("Inspector: on"));
    press(&mut app, &[KeyCode::Esc]);
    new_chat(&mut app);
    command(&mut app, "/inspector");
    command(&mut app, "/keys");
    let mut shown = Vec::new();
    for _ in 0..40 {
        shown.extend(rows(&draw(&mut app, 120, 40)));
        press(&mut app, &[KeyCode::PageDown]);
    }
    assert!(
        shown
            .iter()
            .any(|row| row.contains("/inspector") && row.contains("Inspector: on")),
        "the key help reads the inspector's state"
    );
    assert_eq!(
        keyshelp::entries(false, false).len(),
        keyshelp::entries(true, false).len()
    );
    assert!(
        keyshelp::entries(false, false)[1]
            .1
            .contains("does not distinguish")
    );
    assert!(
        !keyshelp::entries(true, false)[1]
            .1
            .contains("does not distinguish")
    );
    let narrow = keyshelp::lines(30, true, false);
    assert_eq!(narrow[0], "enter");
    assert_eq!(narrow[1], "  send composer message");
}

#[test]
fn ctrl_c_twice_quits_asks_while_streaming_and_copies_a_selection() {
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
    assert!(!app.quit);
    assert_eq!(app.focus, Focus::Prompt);
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.prompt_top();
    assert_eq!(row(&buffer, top), "─".repeat(80));
    assert_eq!(row(&buffer, top + 1), QUIT_QUESTION);
    assert_eq!(row(&buffer, top + 2), "  y: quit   n / esc: keep working");
    for code in [KeyCode::Enter, KeyCode::Char('Y'), KeyCode::Char('x')] {
        press(&mut app, &[code]);
    }
    ctrl(&mut app, 'c');
    assert!(
        !app.quit && app.quit_prompt.is_some(),
        "the prompt owns every key"
    );
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(app.quit_prompt.is_none());
    assert_eq!(app.focus, Focus::Composer, "focus goes back");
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
    assert!(
        app.composer.editor.selection().is_none(),
        "a selection first"
    );
    assert!(app.dock.is_some());
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none(), "then the dock");
    assert_eq!(composer(&app), "/keys");
    press(&mut app, &[KeyCode::Enter]);
    assert!(!app.boxes.is_empty());
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then a box");
    assert_eq!(take_report(&mut app), None);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Chat is not streaming."),
        "then the generation"
    );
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
    assert_eq!(composer(&app), "draft");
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
fn the_status_line_reads_the_chat_its_model_and_its_context() {
    let (mut app, _events) = start("status");
    let id = new_chat(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "User / Assistant");
    assert_eq!(fg_at(&buffer, 0, 23), P.user);
    let connection: Map<String, Value> = json!({"model": "z-ai/glm-4.6", "context_size": 8192})
        .as_object()
        .unwrap()
        .clone();
    app.runtime
        .update_chat_settings(
            &id,
            &settings_patch!(
                connection_provider: Some(Some(openrouter::KEY)),
                connection_overrides: connection,
            ),
        )
        .unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    shown_chat_mut(&mut app).view.name = Some("Picnic".to_owned());
    app.refresh();
    let status = &shown_chat(&app).status;
    assert_eq!(
        status.usage,
        Some(ContextUsage {
            used: None,
            size: Some(8192)
        })
    );
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        row(&buffer, 23),
        "Picnic · openrouter/z-ai/glm-4.6",
        "blank until both exist"
    );
    assert_eq!(fg_at(&buffer, 7, 23), P.muted);
    assert_eq!(fg_at(&buffer, 9, 23), P.accent);
    shown_chat_mut(&mut app).status.usage = Some(ContextUsage {
        used: Some(3100),
        size: Some(8192),
    });
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    assert!(
        line.starts_with("Picnic · openrouter/z-ai/glm-4.6  "),
        "{line:?}"
    );
    assert!(line.ends_with("  3.1k / 8.2k (37%)"), "{line:?}");
    assert_eq!(line.chars().count(), 80);
    let bar_start = column_of(&line, "█");
    assert_eq!(fg_at(&buffer, bar_start, 23), P.success);
    let rail = column_of(&line, "░");
    assert_eq!(buffer[(rail, 23)].bg, P.selected_bg);
    let cells = line.chars().filter(|c| "█▏▎▍▌▋▊▉░".contains(*c)).count();
    assert_eq!(cells, 24, "the bar takes at most 24 cells");
    let buffer = draw(&mut app, 40, 24);
    assert_eq!(
        row(&buffer, 23),
        "Picnic · openrouter/z-ai/glm-4.6",
        "the right part goes first"
    );
    let buffer = draw(&mut app, 24, 24);
    assert_eq!(
        row(&buffer, 23),
        "Picnic",
        "then the left's pieces from the right"
    );
    shown_chat_mut(&mut app).status.usage = Some(ContextUsage {
        used: Some(7000),
        size: Some(8192),
    });
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    let bar_start = column_of(&line, "█");
    assert_eq!(fg_at(&buffer, bar_start, 23), P.error);

    let (mut app, _events) = start("status-temporary");
    command(&mut app, "/chat temp");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "User / Assistant (temp)");
    assert_eq!(fg_at(&buffer, 15, 23), P.user);
    assert_eq!(
        fg_at(&buffer, 18, 23),
        P.text,
        "the annotation in the line's own style"
    );
    command(&mut app, "/close");
    assert!(app.chat.is_none());
    assert_eq!(
        row(&draw(&mut app, 80, 24), 23),
        "",
        "with no chat only messages"
    );
}

#[test]
fn failures_are_transcript_rows_on_an_open_chat_and_on_the_status_row_otherwise() {
    let (mut app, _events) = start("reports");
    draw(&mut app, 80, 24);
    command(&mut app, "hello");
    assert_eq!(
        composer(&app),
        "",
        "the refused text goes, as send takes it"
    );
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), format!(" {NO_CHAT}"));
    assert_eq!(fg_at(&buffer, 1, 23), P.muted);
    press(&mut app, &[KeyCode::End]);
    assert_eq!(
        row(&draw(&mut app, 80, 24), 23),
        "",
        "until the next action"
    );
    command(&mut app, "/close");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        row(&buffer, 23),
        format!(" {NO_CHAT}"),
        "a command needing a chat refused"
    );
    assert_eq!(fg_at(&buffer, 1, 23), P.muted);

    new_chat(&mut app);
    type_text(&mut app, "Hello there");
    press(&mut app, &[KeyCode::Enter]);
    let screen = rows(&draw(&mut app, 80, 24));
    let at = screen
        .iter()
        .position(|line| line == "  error: Choose a connection provider first.")
        .unwrap_or_else(|| panic!("no failure row:\n{}", screen.join("\n")));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, 2, at as u16), P.error);
    assert_eq!(
        row(&buffer, 23),
        "User / Assistant",
        "not on the status row"
    );
    assert_eq!(composer(&app), "Hello there");
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let buffer_after = draw(&mut app, 80, 24);
    let status = row(&buffer_after, 23);
    assert!(status.starts_with("User / Assistant "), "{status:?}");
    assert!(
        status.ends_with("Choose a connection provider first."),
        "{status:?}"
    );
    let x = column_of(&status, "Choose");
    assert_eq!(fg_at(&buffer_after, x, 23), P.error);
    assert_eq!(row(&buffer, 23), "User / Assistant");
    press(&mut app, &[KeyCode::Esc]);
    let notes = &shown_chat(&app).notes;
    assert_eq!(
        notes.len(),
        1,
        "with a box up it went to the status row alone"
    );
}

#[test]
fn the_clipboard_pastes_from_the_tool_or_the_terminal() {
    let (mut app, _events) = start("paste");
    to_transcript(&mut app);
    app.read_clipboard = Box::new(|| Ok("from the tool".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(composer(&app), "from the tool");
    assert_eq!(app.focus, Focus::Composer);
    app.read_clipboard = Box::new(|| Err("none".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(app.output, [clipboard::QUERY]);
    chord(&mut app, KeyCode::Char(']'), KeyModifiers::ALT);
    let reply = clipboard::copy(", and the terminal");
    let reply = reply.trim_start_matches("\x1b]").trim_end_matches('\x07');
    for c in reply.chars() {
        let modifiers = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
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
    assert_eq!(
        app.search.as_ref().unwrap().text(),
        "tea pot",
        "the search prompt takes the paste"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.search.is_none());
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    run_act(&mut app, "Import card");
    app.handle_input(Event::Paste("card.png".to_owned()));
    let BoardMode::Name { text, .. } = board_mode(&mut app) else {
        panic!("the card's path is asked for");
    };
    assert_eq!(text, "card.png", "the library's question takes the paste");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    command(&mut app, "/keys");
    app.handle_input(Event::Paste("lost".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        !composer(&app).contains("lost"),
        "nothing lands while a box is up"
    );
}

#[test]
fn the_mouse_is_taken_and_released_on_the_normal_and_the_panic_path() {
    let mut out = Vec::new();
    terminal::enter(&mut out, false).unwrap();
    let entered = String::from_utf8(out).unwrap();
    assert!(entered.contains(terminal::MOUSE_ON));
    assert!(entered.contains("\x1b[?1049h"), "the alternate screen");
    assert!(entered.contains("\x1b[?2004h"), "the paste bracketed");
    let mut out = Vec::new();
    terminal::leave(&mut out, true).unwrap();
    let left = String::from_utf8(out).unwrap();
    assert!(left.contains(terminal::MOUSE_OFF));
    assert!(left.contains("\x1b[?1049l"));
    assert!(left.contains("\x1b[<1u"), "the keys given back");

    let released = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::new(Mutex::new(false));
    let _hook = crate::PANIC_HOOK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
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
                assert!(
                    !released.lock().unwrap().is_empty(),
                    "released before the report"
                );
                *reported.lock().unwrap() = true;
            })
        },
    ));
    let panicked = std::thread::spawn(|| panic!("the interface panicked on purpose")).join();
    panic::set_hook(original);
    assert!(panicked.is_err());
    let released = String::from_utf8(released.lock().unwrap().clone()).unwrap();
    assert!(released.contains(terminal::MOUSE_OFF));
    assert!(*reported.lock().unwrap());
}

// The transcript and the generation.

#[test]
fn composer_sends_or_reports_why_it_cannot() {
    let (mut app, _events) = start("composer");
    new_chat(&mut app);
    type_text(&mut app, "Hello there");
    assert_shows(&mut app, "❯ Hello there");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "error: Choose a connection provider first.");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first.")
    );
    assert_eq!(composer(&app), "Hello there");
    assert_shows(&mut app, "No messages yet.");
}

#[test]
fn a_streamed_reply_shows_its_deltas_until_it_finishes() {
    let (mut app, events) = start("streaming");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    shown_chat_mut(&mut app).live.as_mut().unwrap().started = app.now();
    advance(1900);
    let buffer = draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(layout.activity, 2);
    assert_eq!(row(&buffer, layout.transcript), "");
    assert_eq!(row(&buffer, layout.transcript + 1), "⠴ Generating… 1s");
    assert_eq!(fg_at(&buffer, 0, layout.transcript + 1), P.accent);
    assert_eq!(fg_at(&buffer, 2, layout.transcript + 1), P.muted);
    for content in ["Once upon", " a time"] {
        events.send(delta(&chat_id, "t", content)).unwrap();
    }
    app.drain_events();
    assert_shows(&mut app, "#1 Assistant");
    assert_shows(&mut app, "  Once upon a time");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(failure(&mut app).as_deref(), Some("Chat is not streaming."));
    events
        .send(StreamEvent::Failed {
            chat_id: chat_id.clone(),
            error: Error::ApiKeyRequired,
        })
        .unwrap();
    app.drain_events();
    assert!(app.live().is_none());
    assert_eq!(failure(&mut app).as_deref(), Some("API key is required."));
    assert_hides(&mut app, "Once upon a time");
    assert_hides(&mut app, "Generating");
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Discarded, &chat_id, None));
    assert!(app.live().is_none());
    assert_shows(&mut app, "No messages yet.");
}

#[test]
fn a_sent_reply_is_patched_in_from_its_events_without_reading_the_chat() {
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
    reply.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(turn_event!(Finished, &id, reply));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Hi.", "Once upon a time."]);
    assert_eq!(shown_chat(&app).view.turns[1].index, 1);
    assert_hides(&mut app, "Unseen.");
}

#[test]
fn a_swipe_shows_its_preview_and_puts_the_outcomes_turn_in_place() {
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
    assert_eq!(
        transcript(&app),
        ["Go on.", "It was late. The dawn lingered."]
    );
    let model = shown_chat(&app).view.turns[1].message.clone().unwrap();
    assert_eq!(model.model.unwrap().content_duration, 0.5);
    assert_shows(&mut app, "  It was late. The dawn lingered.");
    let shown = app.runtime.turn_view(&id, &continued.id).unwrap();
    assert_eq!(shown.message.unwrap().content, "  It was late.  ");
}

fn mark(app: &mut App, index: usize) {
    shown_chat_mut(app).set_mark(index);
}

fn highlighted(app: &App) -> Option<String> {
    match &app.docked {
        Some(Docked::Actions { turn, cursor }) => {
            (app.docked_actions(turn).get(*cursor)).map(|action| action.label().to_owned())
        }
        _ => None,
    }
}

/// The docked rows under the rule, as drawn at 80 by 30.
fn docked(app: &mut App) -> Vec<String> {
    let buffer = draw(app, 80, 30);
    let layout = app.layout;
    (layout.prompt_top() + 1..layout.composer_top())
        .map(|y| row(&buffer, y))
        .collect()
}

fn offered(app: &mut App) -> Vec<String> {
    app.focus = Focus::Transcript;
    press(app, &[KeyCode::Tab]);
    let rows = docked(app);
    press(app, &[KeyCode::Esc]);
    (rows.iter())
        .map(|row| row.chars().skip(2).collect())
        .collect()
}

/// Docks from the transcript and reaches the action labeled `label` by Tab.
fn act(app: &mut App, label: &str) {
    app.focus = Focus::Transcript;
    press(app, &[KeyCode::Tab]);
    for _ in 0..12 {
        if highlighted(app).as_deref() == Some(label) {
            break;
        }
        press(app, &[KeyCode::Tab]);
    }
    assert_eq!(
        highlighted(app).as_deref(),
        Some(label),
        "{label} is offered"
    );
    press(app, &[KeyCode::Enter]);
}

/// On a port nothing listens on, so its prompts build and its generations fail at once.
fn connect(app: &mut App, id: &str) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let patch = settings_patch!(
        connection_preset: Some(Some("Local".to_owned())),
        connection_overrides: Map::from_iter([("port".to_owned(), json!(port))]),
    );
    app.runtime.update_chat_settings(id, &patch).unwrap();
    app.refresh();
}

fn transcript_row(app: &App, text: &str) -> usize {
    (app.transcript.rows.rows.iter())
        .position(|row| row.line.to_string().contains(text))
        .unwrap_or_else(|| panic!("no row says {text:?}"))
}

#[test]
fn the_mark_is_on_one_message_and_jumps_move_it_and_the_window() {
    let (mut app, _events) = start("mark");
    chat_with_turns(&mut app, 30);
    let buffer = draw(&mut app, 80, 24);
    assert!(
        (0..app.layout.transcript).all(|y| buffer[(0, y)].symbol() != "┃"),
        "no mark without focus"
    );
    to_transcript(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let newest = transcript_row(&app, "message 29") - app.transcript.offset;
    let header = newest - 1;
    for y in [header, newest] {
        assert_eq!(buffer[(0, y as u16)].symbol(), "┃");
        assert_eq!(fg_at(&buffer, 0, y as u16), P.accent);
    }
    assert_eq!(
        text_row(&buffer, header as u16 - 1),
        "",
        "a blank between cards"
    );
    assert_eq!(shown_chat(&app).marked(), Some(29));

    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).marked(), Some(28));
    let spans = app.transcript.rows.spans.clone();
    let last = app.transcript.rows.rows.len() - usize::from(app.layout.transcript);
    assert_eq!(app.transcript.offset, spans[28].start.min(last));
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).mark, None, "the newest is followed");

    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Composer, "from any focus");
    assert_eq!(shown_chat(&app).marked(), Some(0));
    assert_eq!(app.transcript.offset, 0);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).marked(), Some(2));
    assert_eq!(
        app.transcript.offset, spans[2].start,
        "its first row at the top"
    );
    assert!(row(&draw(&mut app, 80, 24), 0).contains("#3 User"));
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).marked(), Some(0));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    type_text(&mut app, "ab");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(shown_chat(&app).marked(), Some(0), "the composer's");
    assert!(app.composer.editor.selection().is_some());

    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    for (code, pinned) in [
        (KeyCode::Char('G'), true),
        (KeyCode::Char('g'), false),
        (KeyCode::End, true),
        (KeyCode::Home, false),
    ] {
        press(&mut app, &[code]);
        draw(&mut app, 80, 24);
        assert_eq!(app.transcript.pinned, pinned, "{code:?}");
        assert_eq!(app.transcript.offset == 0, !pinned, "{code:?}");
        assert_eq!(shown_chat(&app).marked(), Some(0), "{code:?} scrolls only");
    }
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(app.transcript.offset, 2, "down scrolls a row");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(app.transcript.offset, 1);

    press(&mut app, &[KeyCode::End]);
    draw(&mut app, 80, 24);
    let top = app.transcript.offset;
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    let marked = shown_chat(&app).marked().unwrap();
    assert!(
        marked > 20,
        "off screen, the jump counts from the window's top: {marked}"
    );
    assert!(app.transcript.offset <= top);

    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!(shown_chat(&app).mark, None);
    assert!(app.transcript.pinned);
}

#[test]
fn slash_searches_the_transcript_and_n_and_shift_n_step_through_its_matches() {
    let (mut app, _events) = start("search");
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "MESSAGE 1");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "find / MESSAGE 1");
    assert_eq!(fg_at(&buffer, 0, 23), P.accent);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.search.is_none());
    let found = app.transcript.matches.clone();
    assert_eq!(
        found.len(),
        11,
        "message 1 and message 10 to 19, whatever the case"
    );
    assert_eq!(app.transcript.offset, found[0]);
    let buffer = draw(&mut app, 80, 24);
    let y = (found[0] - app.transcript.offset) as u16;
    assert_eq!(text_row(&buffer, y), "    message 1");
    assert_eq!(buffer[(4, y)].bg, P.selected_bg);
    assert_eq!(buffer[(4, y)].fg, P.accent, "the match the search is on");
    assert!(buffer[(4, y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(13, y)].bg, P.base, "only the run that matches");
    let next = found
        .iter()
        .find(|&&at| at > found[0] && at - app.transcript.offset < 20);
    if let Some(&next) = next {
        let y = (next - app.transcript.offset) as u16;
        assert_eq!(buffer[(4, y)].bg, P.selected_bg);
        assert_eq!(buffer[(4, y)].fg, P.text, "every other match on the band");
    }
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(app.transcript.current, 1);
    assert_eq!(app.transcript.offset, found[1]);
    press(&mut app, &[KeyCode::Char('N'), KeyCode::Char('N')]);
    assert_eq!(app.transcript.current, 10, "wrapping");
    assert_eq!(
        app.transcript.offset,
        found[10].min(app.transcript.rows.rows.len() - 20)
    );
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "zebra");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.search.is_none(), "esc closes the prompt");
    assert_eq!(
        app.transcript.query, "MESSAGE 1",
        "the search it had stands"
    );
    press(&mut app, &[KeyCode::Char('/'), KeyCode::Enter]);
    let buffer = draw(&mut app, 80, 24);
    assert!(app.transcript.matches.is_empty(), "a search for nothing");
    assert!(
        (0..20).all(|y| (0..80).all(|x| buffer[(x, y)].bg != P.selected_bg)),
        "clears the highlights"
    );
}

#[test]
fn ctrl_o_opens_every_reasoning_block_and_folds_them_again() {
    let (mut app, _events) = start("open-blocks");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Answer.", "Deep thought.");
    add_model_turn(&app, &id, "Another.", "Second thought.");
    app.perform(Action::OpenChat(id));
    assert_shows(&mut app, "  ▸ Thinking...");
    assert_hides(&mut app, "Deep thought.");
    ctrl(&mut app, 'o');
    assert_eq!(app.focus, Focus::Composer, "from any pane");
    assert_shows(&mut app, "  ▾ Thinking...");
    assert_shows(&mut app, "    Deep thought.");
    assert_shows(&mut app, "    Second thought.");
    to_transcript(&mut app);
    ctrl(&mut app, 'o');
    assert_hides(&mut app, "Deep thought.");
    assert_hides(&mut app, "Second thought.");
}

#[test]
fn a_running_generation_shows_the_activity_row_and_waiting_labels_until_it_speaks() {
    let (mut app, events) = start("waiting");
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, app.layout.transcript + 1), "⠋ Generating… 0s");
    assert_shows(&mut app, "#1 Assistant");
    assert_hides(&mut app, "Waiting");
    for (millis, label, time) in [
        (3000, "  Waiting for model... (3s)", "3s"),
        (5000, "  Still waiting for first response... (8s)", "8s"),
        (
            22_000,
            "  Provider is taking unusually long... (30s)",
            "30s",
        ),
    ] {
        advance(millis);
        let buffer = draw(&mut app, 80, 24);
        let activity = row(&buffer, app.layout.transcript + 1);
        assert!(
            activity.ends_with(&format!("Generating… {time}")),
            "{activity}"
        );
        assert_shows(&mut app, label);
    }
    let reply = add_model_turn(&app, &id, "", "");
    events.send(turn_event!(Start, &id, reply.clone())).unwrap();
    events.send(delta(&id, &reply.id, "At last.")).unwrap();
    app.drain_events();
    assert_hides(&mut app, "Provider is taking");
    assert_shows(&mut app, "  At last.");
    advance(35_000);
    let buffer = draw(&mut app, 80, 24);
    let activity = row(&buffer, app.layout.transcript + 1);
    assert!(activity.ends_with(" Generating… 1m 05s"), "{activity}");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Chat is not streaming."),
        "esc stops the generation"
    );
}

#[test]
fn the_marked_messages_actions_dock_and_run_under_conditions() {
    let (mut app, _events) = start("actions");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "first");
    add_user_turn(&app, &id, "second");
    add_model_turn(&app, &id, "Answer.", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(app.focus, Focus::Prompt, "the dock takes focus");
    let buffer = draw(&mut app, 80, 30);
    let top = app.layout.prompt_top();
    assert_eq!(row(&buffer, top), "─".repeat(80));
    assert_eq!(
        docked(&mut app),
        [
            "❯ Disable",
            "  Delete",
            "  Move up",
            "  Edit",
            "  Edit reasoning",
            "  Itemization",
            "  Previous swipe",
            "  Next swipe"
        ]
    );
    assert_eq!(buffer[(20, top + 1)].bg, P.selected_bg, "the band");
    assert_eq!(fg_at(&buffer, 0, top + 1), P.accent);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(highlighted(&app).as_deref(), Some("Delete"));
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(
        highlighted(&app).as_deref(),
        Some("Move up"),
        "down moves it too"
    );
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(highlighted(&app).as_deref(), Some("Disable"), "and up");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(highlighted(&app).as_deref(), Some("Next swipe"), "wrapping");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(highlighted(&app).as_deref(), Some("Disable"));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.docked.is_none());
    assert_eq!(app.focus, Focus::Transcript, "focus goes back");

    mark(&mut app, 0);
    assert_eq!(
        offered(&mut app),
        ["Disable", "Delete", "Move down", "Edit"]
    );
    mark(&mut app, 1);
    assert_eq!(
        offered(&mut app),
        ["Disable", "Delete", "Move up", "Move down", "Edit"]
    );
    connect(&mut app, &id);
    mark(&mut app, 2);
    assert_eq!(
        offered(&mut app).last().map(String::as_str),
        Some("Continue"),
        "a connection that continues a message"
    );

    mark(&mut app, 0);
    act(&mut app, "Disable");
    assert!(app.docked.is_none());
    assert_eq!(app.focus, Focus::Transcript);
    assert_shows(&mut app, "· Disabled");
    let toggled = &shown_chat(&app).view.turns[0];
    assert!(!toggled.enabled);
    assert_eq!(toggled, &app.runtime.turn_view(&id, &toggled.id).unwrap());
    act(&mut app, "Enable");
    assert_hides(&mut app, "· Disabled");

    act(&mut app, "Move down");
    assert_eq!(transcript(&app), ["second", "first", "Answer."]);
    assert_eq!(shown_chat(&app).marked(), Some(1), "the mark goes along");
    act(&mut app, "Move up");
    assert_eq!(transcript(&app), ["first", "second", "Answer."]);
    assert_synced(&app);

    mark(&mut app, 1);
    act(&mut app, "Delete");
    assert_eq!(app.focus, Focus::Prompt);
    assert_eq!(
        docked(&mut app),
        ["Delete? [y/N]", "  y: delete   n / esc: keep"]
    );
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(app.docked.is_none());
    assert_eq!(app.focus, Focus::Transcript);
    act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        transcript(&app),
        ["first", "second", "Answer."],
        "n and esc keep it"
    );
    act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(transcript(&app), ["first", "Answer."]);
    assert_eq!(app.focus, Focus::Transcript);

    mark(&mut app, 1);
    act(&mut app, "Itemization");
    assert!(matches!(app.boxes.last(), Some(Surface::Itemization(_))));
    press(&mut app, &[KeyCode::Esc]);

    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.docked.is_none(), "none while a generation streams");
    shown_chat_mut(&mut app).live = None;
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.docked.is_none(), "none while selecting");
    press(&mut app, &[KeyCode::Esc]);

    let (mut app, _events) = start("actions-swipes");
    chat_with_greetings(&mut app);
    assert_eq!(
        offered(&mut app),
        [
            "Disable",
            "Delete",
            "Edit",
            "Itemization",
            "Delete swipe",
            "Previous swipe",
            "Next swipe"
        ]
    );
    act(&mut app, "Next swipe");
    assert_eq!(transcript(&app), ["Hello."]);
    assert_shows(&mut app, "‹ 2/2 ›");
    act(&mut app, "Next swipe");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first."),
        "past the last it generates"
    );
    act(&mut app, "Previous swipe");
    assert_shows(&mut app, "‹ 1/2 ›");
    for keep in [KeyCode::Char('n'), KeyCode::Esc] {
        act(&mut app, "Delete swipe");
        assert_eq!(
            docked(&mut app),
            ["Delete? [y/N]", "  y: delete   n / esc: keep"]
        );
        press(&mut app, &[keep]);
        assert!(app.docked.is_none());
        assert_eq!(app.focus, Focus::Transcript);
        assert_shows(&mut app, "‹ 1/2 ›");
        assert_eq!(transcript(&app), ["Hi."], "{keep:?} keeps the swipe");
    }
    act(&mut app, "Delete swipe");
    assert_eq!(docked(&mut app)[0], "Delete? [y/N]");
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(transcript(&app), ["Hello."]);
    assert_hides(&mut app, "‹ 1/2 ›");
    assert!(!offered(&mut app).contains(&"Delete swipe".to_owned()));
    assert_synced(&app);
}

#[test]
fn a_message_and_its_reasoning_are_edited_in_the_card_saved_and_put_back() {
    let (mut app, _events) = start("edit-in-place");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "first");
    add_model_turn(&app, &id, "Answer.", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    mark(&mut app, 0);
    act(&mut app, "Edit");
    assert_eq!(app.focus, Focus::Transcript);
    assert!(app.docked.is_none());
    assert_shows(&mut app, "  editing (enter: save, esc: cancel)");
    type_text(&mut app, " edited");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.docked.is_none(), "tab is swallowed");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "line");
    assert_shows(&mut app, "  first edited");
    assert_shows(&mut app, "  line");
    assert_eq!(
        transcript(&app),
        ["first", "Answer."],
        "not saved while it is typed"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "editing (enter");
    assert_eq!(transcript(&app), ["first edited\nline", "Answer."]);
    assert_synced(&app);
    assert_shows(&mut app, "*");

    act(&mut app, "Edit");
    ctrl(&mut app, 'a');
    type_text(&mut app, "gone");
    assert_shows(&mut app, "  gone");
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "gone");
    assert_shows(&mut app, "  first edited");
    assert_eq!(
        app.runtime.chat_view(&id).unwrap().turns[0]
            .message
            .as_ref()
            .unwrap()
            .content,
        "first edited\nline",
        "esc puts the text back"
    );

    mark(&mut app, 1);
    act(&mut app, "Edit reasoning");
    assert_shows(&mut app, "  ▾ Thinking...");
    assert_shows(&mut app, "    Hmm.");
    assert_shows(&mut app, "    editing (enter: save, esc: cancel)");
    type_text(&mut app, " Maybe");
    press(&mut app, &[KeyCode::Esc]);
    assert_hides(&mut app, "Hmm. Maybe");
    assert_hides(&mut app, "Hmm.");
    act(&mut app, "Edit reasoning");
    ctrl(&mut app, 'a');
    type_text(&mut app, "Thought it through.");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    ctrl(&mut app, 'o');
    assert_shows(&mut app, "    Thought it through.");
    let turn = &shown_chat(&app).view.turns[1];
    assert_eq!(turn, &app.runtime.turn_view(&id, &turn.id).unwrap());
}

#[test]
fn left_and_right_swipe_the_tail_turn_from_an_empty_composer_and_the_transcript() {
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
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace]);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&mut app, "‹ 2/2 ›");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first."),
        "past the last it generates"
    );
    press(&mut app, &[KeyCode::Left]);
    assert_shows(&mut app, "‹ 1/2 ›");
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Right]);
    shown_chat_mut(&mut app).live = None;
    assert_shows(&mut app, "‹ 1/2 ›");
}

#[test]
fn delete_selects_messages_by_tick_and_range_and_deletes_them() {
    let (mut app, _events) = start("selecting");
    command(&mut app, "/delete");
    assert_eq!(notice(&mut app).as_deref(), Some(NO_CHAT));
    chat_with_turns(&mut app, 5);
    command(&mut app, "/delete now");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /delete"));
    command(&mut app, "/delete");
    assert_eq!(app.focus, Focus::Transcript);
    let buffer = draw(&mut app, 80, 24);
    let body = app.layout.composer_top() + 1;
    assert_eq!(row(&buffer, body), "  0 selected.");
    assert_eq!(
        row(&buffer, body + 1),
        "  enter: Delete 0 messages   esc: Cancel"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(transcript(&app).len(), 5, "nothing ticked, nothing deleted");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_shows(&mut app, "✔ #5 User");
    assert_shows(&mut app, "  #4 User");
    assert_shows(&mut app, "1 selected.");
    assert_shows(&mut app, "enter: Delete 1 message ");
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "✔ #5");
    assert_eq!(fg_at(&buffer, 2, y), P.success);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_shows(&mut app, "3 selected.");
    assert_shows(&mut app, "✔ #3 User");
    assert_shows(&mut app, "  #2 User");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_shows(&mut app, "2 selected.");
    assert_shows(&mut app, "  #3 User");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_shows(&mut app, "4 selected.");
    assert_shows(&mut app, "✔ #2 User");
    assert_shows(&mut app, "✔ #3 User");
    assert_shows(&mut app, "  #1 User");
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).selecting.is_none());
    assert_eq!(transcript(&app), ["message 0"]);
    assert_synced(&app);
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Char(' ')]);
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).selecting.is_none(), "esc leaves it");
    assert_hides(&mut app, "selected.");
    assert_eq!(transcript(&app), ["message 0"]);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/delete");
    assert!(
        shown_chat(&app).selecting.is_none(),
        "not while a generation streams"
    );
}

#[test]
fn the_inspector_shows_a_send_a_generating_swipe_and_a_continue_before_it_sends_them() {
    let (mut app, _events) = start("inspector-toggle");
    new_chat(&mut app);
    type_text(&mut app, "/insp");
    assert_eq!(
        app.dock.as_ref().unwrap().rows[0].description,
        "Inspector: off"
    );
    ctrl(&mut app, 'a');
    type_text(&mut app, "/inspector");
    press(&mut app, &[KeyCode::Enter]);
    assert!(shown_chat(&app).inspector);
    type_text(&mut app, "/insp");
    assert_eq!(
        app.dock.as_ref().unwrap().rows[0].description,
        "Inspector: on"
    );

    for path in ["send", "swipe", "continue"] {
        let (mut app, _events) = start(&format!("inspector-{path}"));
        let id = app.runtime.create_chat(None);
        add_user_turn(&app, &id, "Go on.");
        let tail = add_model_turn(&app, &id, "It was late.", "");
        app.perform(Action::OpenChat(id.clone()));
        connect(&mut app, &id);
        let model = settings_patch!(
            connection_overrides: Map::from_iter([("model".to_owned(), json!("tiny"))]),
        );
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
            "swipe" => act(app, "Next swipe"),
            _ => act(app, "Continue"),
        };
        open(&mut app);
        assert_eq!(failure(&mut app), None, "{path}");
        let Some(Surface::Inspector(inspector)) = app.boxes.last() else {
            panic!("{path} opens the inspector");
        };
        assert_eq!(inspector.generate, generate);
        let (title, window) = box_at(&mut app, 120, 40);
        assert_eq!(
            title,
            "Prompt inspector: Text Completions — koboldcpp · tiny — enter: send, esc: cancel"
        );
        assert!(
            window.iter().any(|row| row.contains("Go on.")),
            "{window:?}"
        );
        press(&mut app, &[KeyCode::Down]);
        press(&mut app, &[KeyCode::Esc]);
        assert!(app.boxes.is_empty(), "esc cancels");
        assert!(app.live().is_none());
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

#[test]
fn the_itemization_shows_three_views_tab_cycling_them_in_the_title() {
    let (mut app, _events) = start("itemization");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Answer.", "");
    app.perform(Action::OpenChat(id));
    act(&mut app, "Itemization");
    let title = |app: &mut App| box_at(app, 120, 40).0;
    assert_eq!(title(&mut app), "Prompt itemization — esc: close");
    assert_shows(&mut app, "Not recorded");
    assert_shows(&mut app, "Nothing to show for this message.");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        title(&mut app),
        "Prompt itemization — esc: close",
        "no views"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    let itemization = json!({
        "status": "recorded",
        "status_label": "Recorded",
        "status_description": "Frozen when this message was generated and read back from disk.",
        "request_type_label": "Send",
        "provider_label": "KoboldCPP",
        "model": "tiny",
        "artifact": "the prompt",
        "overview": {
            "label": "Total tokens in prompt",
            "total": 1200,
            "categories": [
                {"label": "Chat history", "total": 1000, "count": 3, "children": []},
                {"label": "Injections", "total": 200, "count": 1,
                 "children": [{"label": "Persona description", "total": 200}]}
            ]
        },
        "budget": {"over": false, "used": 1200, "rows": [
            {"key": "effective", "label": "Effective budget", "value": 4000},
            {"key": "remaining", "label": "Remaining", "value": 2800}
        ]},
        "rejected": [
            {"kind": "evicted_range", "kind_label": "Evicted messages", "count": 2,
             "estimate_sum": 1500, "policy": "budget",
             "policy_label": "Evicted oldest-first to fit the context budget.",
             "strategy": "oldest_first"}
        ],
        "items": [
            {"header": "Chat Message", "content": "Hello there", "origin_label": "Chat history",
             "eviction_label": "Eviction: On overflow", "estimate": {"value": 4}},
            {"header": "System prompt", "content": "Be kind.", "origin_label": "Context Template",
             "eviction_label": "Eviction: Never", "estimate": {"value": 3}}
        ]
    });
    let itemization = Itemization::new(&itemization.to_string()).unwrap();
    app.boxes.push(Surface::Itemization(itemization));
    assert_eq!(
        title(&mut app),
        "Prompt itemization — Overview — esc: close"
    );
    assert_shows(&mut app, "Recorded");
    assert_shows(&mut app, "Request: Send");
    assert_shows(&mut app, "Chat history (3): 1,000 tokens (83%)");
    assert_shows(&mut app, "  Persona description: 200");
    assert_shows(&mut app, "Total tokens in prompt: 1,200");
    assert_shows(&mut app, "Remaining: 2,800");
    assert_shows(&mut app, "Used: 1,200 tokens (30%)");
    assert_shows(&mut app, "Evicted messages (2): 1,500 tokens");
    assert_shows(
        &mut app,
        "  Evicted oldest-first to fit the context budget.",
    );
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        title(&mut app),
        "Prompt itemization — Breakdown — enter: open, esc: close"
    );
    assert_shows(&mut app, "▸ Chat Message Hello there · 4 tokens");
    assert_shows(&mut app, "▸ System prompt Be kind. · 3 tokens");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_shows(&mut app, "▾ System prompt  · 3 tokens");
    assert_shows(&mut app, "Context Template · Eviction: Never");
    assert_shows(&mut app, "  Be kind.");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        title(&mut app),
        "Prompt itemization — Prompt as sent — esc: close"
    );
    assert_shows(&mut app, "the prompt");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        title(&mut app),
        "Prompt itemization — Overview — esc: close",
        "tab cycles"
    );
}

#[test]
fn the_transcripts_letter_keys_and_the_edit_prompts_are_gone() {
    let (mut app, _events) = start("no-letters");
    let id = chat_with_greetings(&mut app);
    add_user_turn(&app, &id, "unseen");
    let before = transcript(&app);
    to_transcript(&mut app);
    for c in "etdxKJvpiczRsqhlkjru".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(app.boxes.is_empty(), "{c} opens no box");
        assert!(app.docked.is_none(), "{c} asks nothing");
    }
    let chat = shown_chat(&app);
    assert_eq!(chat.id, id, "q closes nothing");
    assert_eq!(transcript(&app), before);
    assert!(chat.edit.is_none() && chat.selecting.is_none());
    assert!(!chat.inspector && chat.open.is_none());
    assert_eq!(
        chat.view.turns[0].active_message,
        Some(0),
        "h and l swipe nothing"
    );
    assert!(chat.view.turns[0].enabled);
    assert_eq!(app.focus, Focus::Transcript);
}

// The settings box.

fn on_chat_completions(app: &mut App) {
    let id = shown_chat(app).id.clone();
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
}

fn chat_setting(app: &App, kind: Kind, key: &str) -> Value {
    let id = shown_chat(app).id.clone();
    let config = app.runtime.config();
    app.runtime
        .with_chat(&id, |chat| chat.setting(&config, kind, key).unwrap().value)
        .unwrap()
}

/// Press Tab until the title row shows the action `act` of the highlighted row, then Enter.
fn run_act(app: &mut App, act: &str) {
    press(app, &[KeyCode::Tab]);
    for _ in 0..10 {
        if box_title(app).contains(&format!(": {act} — ")) {
            press(app, &[KeyCode::Enter]);
            return;
        }
        press(app, &[KeyCode::Tab]);
    }
    panic!("no action {act:?}: {}", box_title(app));
}

fn acts(app: &mut App) -> Vec<String> {
    let acts = match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.actions(),
        Some(Surface::Library(library)) => library.actions(),
        _ => panic!("neither the settings nor the library is open"),
    };
    acts.iter().map(|act| act.label()).collect()
}

#[test]
fn the_settings_box_draws_its_lists_over_the_settings_rows() {
    let (mut app, _events) = start("settings-box");
    new_chat(&mut app);
    command(&mut app, "/settings");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "settings — ← →: switch pane, esc: close");
    assert!(rows[0].starts_with("❯ Appearance    │  "), "{:?}", rows[0]);
    assert!(rows[1].starts_with("  Connection    │"), "{:?}", rows[1]);
    let theme = rows[0].split('│').nth(1).unwrap().trim_end();
    assert!(
        theme.starts_with("    Theme colors ") && theme.ends_with(" Blue Graphite"),
        "the name at the left and the value at the right, no chevron off focus: {theme:?}"
    );
    assert_eq!(
        description_row(&mut app),
        " Choose the color scheme.",
        "the row's description"
    );
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = box_areas(buffer.area);
    assert_eq!(
        fg_at(&buffer, window.x + 2, window.y + 2),
        P.muted,
        "Samplers inert without a protocol"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(
        settings_category(&mut app),
        Category::Prompt,
        "the highlight steps over the inert Samplers"
    );
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(settings_category(&mut app), Category::Connection);
    let (_, rows) = picker_box(&mut app);
    assert!(rows[0].contains("│  No unsaved changes."), "{:?}", rows[0]);
    assert!(rows[1].contains("│  Preset"), "the heading: {:?}", rows[1]);
    assert!(rows[2].contains("  Preset") && rows[2].ends_with("None"));
    assert_eq!(settings(&mut app).current().unwrap().label, "Preset");
    press(&mut app, &[KeyCode::Right]);
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "settings — enter: change, tab: actions, esc: close");
    assert!(rows[1].starts_with("  Connection    │"), "the chevron went");
    assert!(rows[2].contains("│❯   Preset"), "{:?}", rows[2]);
    assert_eq!(
        description_row(&mut app),
        "",
        "a row with no note describes nothing"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(settings(&mut app).current().unwrap().label, "Provider");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(
        settings(&mut app).current().unwrap().label,
        "Connection",
        "headings are stepped over"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(settings(&mut app).current().unwrap().label, "Connection");

    pick(
        &mut app,
        "Preset",
        0,
        "Local · KoboldCPP · Text Completions",
    );
    let buffer = draw(&mut app, 80, 24);
    let (_, _, window) = box_areas(buffer.area);
    let lists = window.height - 3;
    let total = settings(&mut app).rows.len() + 1;
    assert!(total > usize::from(lists), "the rows overflow: {total}");
    let cursor = settings(&mut app).cursor;
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 80, 24);
    assert_eq!(
        settings(&mut app).cursor,
        cursor,
        "a page leaves the highlight"
    );
    assert!(settings(&mut app).offset > 0);
    press(&mut app, &[KeyCode::PageUp]);
    draw(&mut app, 80, 24);
    assert_eq!(settings(&mut app).offset, 0);
    let x = window.x + 20;
    mouse(&mut app, MouseEventKind::ScrollDown, x, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(
        settings(&mut app).offset,
        3,
        "the wheel scrolls the rows under it"
    );
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        window.x + 1,
        window.y + 1,
    );
    draw(&mut app, 80, 24);
    assert_eq!(
        (
            settings(&mut app).offset,
            settings(&mut app).category_offset
        ),
        (3, 0),
        "the categories fit and do not scroll"
    );
    let bar = cells(&buffer, window.y, window.right() - 1, window.right());
    assert!(bar == "█" || bar == "│", "the rows' bar: {bar:?}");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn settings_set_reset_and_save_values_through_the_patch() {
    let (mut app, _events) = start("settings");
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
    assert_eq!(failure(&mut app), None);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Local");
    assert_eq!(value_of(&mut app, "Provider", 0).0, "KoboldCPP");
    assert_eq!(value_of(&mut app, "Protocol", 0).0, "Text Completions");
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false));
    select_row(&mut app, "Port", 0);
    assert_eq!(
        description_row(&mut app),
        " min 1 · max 65535 · step 1",
        "the note under the lists"
    );
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "5003");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Port", 0), ("5003".to_owned(), true));
    assert_shows(&mut app, "* Port");
    assert_shows(&mut app, "Inherits: 5002");
    assert_shows(&mut app, "1 unsaved change.");
    assert_eq!(acts(&mut app), ["Reset"]);
    run_act(&mut app, "Reset");
    assert_shows(&mut app, "No unsaved changes.");
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false));
    open_category(&mut app, Category::Samplers);
    assert_shows(&mut app, "Preset (Text Completions)");
    set_field(&mut app, "Temperature", 0, "abc");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("\"abc\" is not a number."),
        "refused in the field"
    );
    assert!(matches!(settings(&mut app).mode, BoardMode::Edit(_)));
    replace(&mut app, "9");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Temperature must be between 0.0 and 2.0.")
    );
    let BoardMode::Edit(editor) = &settings(&mut app).mode else {
        panic!("the refused value stays in the field");
    };
    assert_eq!(editor.text(), "9");
    replace(&mut app, "0.7");
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("0.7".to_owned(), true)
    );
    assert_shows(&mut app, "Default: 1.0");
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Reset all", "Neutralize"],
        "no Save, Rename, or Delete with nothing selected"
    );
    run_act(&mut app, "Save as");
    assert_eq!(
        box_title(&mut app),
        "settings — save as: Untitled — enter: save, esc: cancel"
    );
    for _ in 0.."Untitled".len() {
        press(&mut app, &[KeyCode::Backspace]);
    }
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!(failure(&mut app).as_deref(), Some("Name is required."));
    assert!(matches!(settings(&mut app).mode, BoardMode::Name { .. }));
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        app.notice,
        Some(Report::Notice("Saved as Warm.".to_owned()))
    );
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warm");
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("0.7".to_owned(), false)
    );
    set_field(&mut app, "Temperature", 0, "1.2");
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        [
            "Save",
            "Save as",
            "Rename",
            "Delete",
            "Reset all",
            "Neutralize"
        ]
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "None");
    assert_eq!(
        box_title(&mut app),
        "Unsaved changes: Discard and switch — enter: answer, tab: next, esc: cancel",
        "the noun dropped to fit"
    );
    press(&mut app, &[KeyCode::Tab]);
    assert!(box_title(&mut app).contains("Unsaved changes: Save then switch"));
    assert_eq!(
        description_row(&mut app),
        " Switching to None will discard the current changes unless you save them first."
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No unsaved changes.");
    let config = app.runtime.config();
    let warm = &config.sampler_presets.text_completions[0];
    assert_eq!(
        (warm.name.as_str(), warm.samplers.temperature),
        ("Warm", 1.2)
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    run_act(&mut app, "Rename");
    assert_eq!(
        box_title(&mut app),
        "settings — rename: Warm — enter: rename, esc: cancel"
    );
    type_text(&mut app, "er");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warmer");
    run_act(&mut app, "Delete");
    assert_eq!(
        box_title(&mut app),
        "settings — Delete preset? [y/N] — y: delete, n / esc: keep"
    );
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warmer", "n keeps it");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No saved presets.");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn each_control_edits_its_value_as_the_does() {
    let (mut app, _events) = start("settings-controls");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(
        &mut app,
        "Preset",
        0,
        "Local · KoboldCPP · Text Completions",
    );

    select_row(&mut app, "Auto-update on connect", 0);
    let before = chat_setting(&app, Kind::Connection, "context_size_auto_update");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        chat_setting(&app, Kind::Connection, "context_size_auto_update"),
        json!(!before.as_bool().unwrap()),
        "a boolean flips"
    );

    select_row(&mut app, "Address", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        box_title(&mut app),
        "settings — Address: editing — enter: save, esc: cancel"
    );
    replace(&mut app, "10.0.0.2");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(
        chat_setting(&app, Kind::Connection, "address"),
        json!("127.0.0.1"),
        "esc puts the value back"
    );
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "10.0.0.2");
    let (_, rows) = picker_box(&mut app);
    assert!(
        rows.iter()
            .any(|row| row.contains("│❯   Address  10.0.0.2")),
        "the value a field in its row:\n{}",
        rows.join("\n")
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        chat_setting(&app, Kind::Connection, "address"),
        json!("10.0.0.2"),
        "a text saved"
    );

    select_row(&mut app, "Account", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["None", ADD_ACCOUNT],
        "an account's choices, read on enter"
    );
    press(&mut app, &[KeyCode::Esc]);

    select_row(&mut app, "Protocol", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Text Completions"],
        "an enum's options"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));

    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Banned tokens/strings", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "two");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        chat_setting(&app, Kind::TextCompletions, "banned_tokens"),
        json!(["one", "two"]),
        "a list, one entry a line"
    );
    set_field(&mut app, "Logit bias", 0, "{\"1\":");
    let refusal = failure(&mut app).unwrap();
    assert!(refusal.starts_with("Invalid JSON: "), "{refusal}");
    replace(&mut app, "[[1, -1]]");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        chat_setting(&app, Kind::TextCompletions, "logit_bias"),
        json!([[1, -1]]),
        "JSON"
    );

    open_category(&mut app, Category::Prompt);
    select_row(&mut app, "System prompt", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Be terse.");
    chord(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL);
    type_text(&mut app, "Be kind.");
    let (_, rows) = picker_box(&mut app);
    let at = rows
        .iter()
        .position(|row| row.contains("System prompt  Be terse."))
        .unwrap_or_else(|| panic!("no field:\n{}", rows.join("\n")));
    assert!(
        rows[at + 1].contains("Be kind."),
        "the field grows for a line more"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        settings(&mut app).content.settings.system_prompt.as_deref(),
        Some("Be terse.\nBe kind.")
    );

    open_category(&mut app, Category::Connection);
    pick(&mut app, "Provider", 0, "OpenRouter");
    assert_eq!(value_of(&mut app, "Protocol", 0).0, "Chat Completions");
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Reasoning effort", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Unset", "none", "minimal", "low", "medium", "high", "xhigh"],
        "a nullable sampler's options, Unset first"
    );
    assert_eq!(box_list(&mut app).cursor, 0);
    choose(&mut app, "high");
    assert_eq!(
        chat_setting(&app, Kind::ChatCompletions, "reasoning_effort"),
        json!("high")
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(box_list(&mut app).cursor, 5, "the highlight on the value");
    choose(&mut app, "Unset");
    assert_eq!(
        chat_setting(&app, Kind::ChatCompletions, "reasoning_effort"),
        Value::Null
    );
}

#[test]
fn the_participants_are_chosen_and_their_descriptions_overridden() {
    let (mut app, _events) = start("participants");
    chat_with_greetings(&mut app);
    open_settings(&mut app, Category::Participants);
    assert_eq!(value_of(&mut app, "Preset", 1).0, "Aria");
    set_field(&mut app, "Description", 1, "Her, today.");
    assert_eq!(
        value_of(&mut app, "Description", 1),
        ("Her, today.".to_owned(), true)
    );
    assert_shows(&mut app, "Preset: Her.");
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete"]);
    run_act(&mut app, "Delete");
    assert_eq!(
        box_title(&mut app),
        "settings — Delete Aria? [y/N] — y: delete, n / esc: keep"
    );
    assert_shows(
        &mut app,
        "Chats using this character will switch to Assistant.",
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Rename"],
        "the default persona is not deleted, and unchanged is not saved"
    );
}

#[test]
fn the_prompt_edits_the_system_prompt_and_the_template_in_the_library() {
    let (mut app, _events) = start("prompt");
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    assert_shows(&mut app, "Context template");
    assert_hides(&mut app, "Instruct template");
    set_field(&mut app, "System prompt", 0, "Be terse.");
    assert_eq!(
        value_of(&mut app, "System prompt", 0),
        ("Be terse.".to_owned(), true)
    );
    assert_shows(&mut app, "1 unsaved change.");
    run_act(&mut app, "Reset");
    assert_hides(&mut app, "Be terse.");
    select_row(&mut app, "Preset", 1);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Rename", "Delete"],
        "a template is never saved in place"
    );
    select_row(&mut app, "Trim spaces", 0);
    let before = app.runtime.config().context_templates.clone();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_ne!(app.runtime.config().context_templates, before);
}

#[test]
fn the_title_row_runs_the_samplers_and_connection_actions() {
    let (mut app, _events) = start("settings-actions");
    let warm = json!({"temperature": 0.5}).as_object().unwrap().clone();
    app.runtime
        .save_library_object(Kind::ChatCompletions, None, "Warm", &warm)
        .unwrap();
    new_chat(&mut app);
    on_chat_completions(&mut app);
    open_settings(&mut app, Category::Samplers);
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Neutralize"],
        "no changes to reset"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("0.5".to_owned(), false)
    );
    set_field(&mut app, "Temperature", 0, "0.9");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Reset all");
    assert!(!value_of(&mut app, "Temperature", 0).1, "reset all");
    assert_shows(&mut app, "No unsaved changes.");
    run_act(&mut app, "Neutralize");
    let changes = unsaved(&mut app).unwrap();
    assert!(changes > 0, "every sampler set to its default");
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("1.0".to_owned(), true)
    );
    set_field(&mut app, "Top P", 0, "0.5");
    let changes = changes + 1;
    assert_eq!(unsaved(&mut app), Some(changes));
    assert!(changes > 1);
    let status = format!("{changes} unsaved changes.");
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = box_areas(buffer.area);
    let x = (window.x..window.right())
        .find(|&x| cells(&buffer, window.y, x, window.right()).starts_with(&status))
        .unwrap_or_else(|| panic!("{status:?} not on the status row"));
    assert_eq!(
        fg_at(&buffer, x, window.y),
        P.warning,
        "in the warning role"
    );
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save");
    assert_eq!(app.notice, Some(Report::Notice("Saved.".to_owned())));
    assert_eq!(unsaved(&mut app), Some(0));
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("1.0".to_owned(), false)
    );
    let config = app.runtime.config();
    let warm = (config.sampler_presets.chat_completions.iter())
        .find(|preset| preset.name == "Warm")
        .unwrap();
    assert_eq!(
        (warm.samplers.temperature, warm.samplers.top_p),
        (1.0, 0.5),
        "saved into the preset"
    );

    open_category(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Test connection"]);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Disconnected");
    run_act(&mut app, "Test connection");
    assert_eq!(failure(&mut app).as_deref(), Some("API key is required."));
    let buffer = draw(&mut app, 120, 60);
    let (_, _, window) = box_areas(buffer.area);
    let at = (window.y..window.bottom())
        .find(|&y| cells(&buffer, y, window.x, window.right()).contains("Disconnected"))
        .unwrap();
    let x = (window.x..window.right())
        .find(|&x| cells(&buffer, at, x, window.right()).starts_with("Disconnected"))
        .unwrap();
    assert_eq!(fg_at(&buffer, x, at), P.error, "red");
    settings(&mut app).content.connected = true;
    app.refresh();
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");
    let row = (settings(&mut app).rows.iter())
        .find(|row| row.label == "Connection")
        .unwrap();
    assert_eq!(row.color, Some(P.success), "green");
}

#[test]
fn a_passing_connection_test_that_learns_the_context_size_reads_connected() {
    let (mut app, _events) = start("settings-test-learns-size");
    new_chat(&mut app);
    on_koboldcpp(&mut app, serve_paths(koboldcpp_backend));
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Test connection");
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        chat_setting(&app, Kind::Connection, "context_size"),
        json!(13312),
        "the test learned the context size"
    );
    assert_eq!(
        value_of(&mut app, "Connection", 0),
        ("Connected".to_owned(), false),
        "the settings the test changed do not take its verdict back"
    );
}

#[test]
fn the_model_picker_opens_loading_and_the_listing_answers_it_off_the_input_thread() {
    let (mut app, events) = start("never-blocks-picker");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    assert!(
        held.holding(),
        "the key returned with the listing unanswered"
    );
    assert_eq!(held.arrived(), "/api/v1/models");
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(
        row(&buffer, top),
        "  Loading models...",
        "the loading row"
    );
    assert_eq!(fg_at(&buffer, 2, top), P.muted);
    type_text(&mut app, "model-");
    assert_eq!(composer(&app), "model-", "keys are taken meanwhile");
    draw(&mut app, 80, 24);
    assert!(held.holding());
    held.release();
    assert_eq!(
        dock_values(&mut app),
        ["test/model-1", "test/model-3"],
        "the rows replace it, narrowed by what was typed"
    );

    app.composer.take();
    press(&mut app, &[KeyCode::Esc]);
    ctrl(&mut app, 'p');
    let Some(Source::Loading(request, _)) = app.dock.as_ref().map(|dock| dock.source.clone())
    else {
        panic!("the picker is loading");
    };
    press(&mut app, &[KeyCode::Esc]);
    let listed = vec![ashyo::provider::Model {
        id: "late/model".to_owned(),
        name: "Late".to_owned(),
        context_length: None,
    }];
    let answer = ashyo::runtime::Answer::Models(listed);
    events
        .send(StreamEvent::Answered { request, answer })
        .unwrap();
    app.drain_events();
    assert!(app.dock.is_none(), "an answer for a closed dock is dropped");
    assert_eq!(take_report(&mut app), None);
}

#[test]
fn the_settings_lists_open_loading_and_the_listings_answer_them() {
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
    assert_eq!(
        list_labels(&mut app),
        ["Model Three •"],
        "the models replace it, narrowed by what was typed"
    );
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);

    select_row(&mut app, "Model providers", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Loading...");
    assert_hides(&mut app, NOTHING_TO_ADD);
    gate.open();
    assert_eq!(list_labels(&mut app), ["AtlasCloud", "Chutes", "nameless"]);
}

#[test]
fn the_test_row_reads_testing_until_the_test_answers_off_the_input_thread() {
    let (mut app, _events) = start("never-blocks-test");
    let held = serve_held(koboldcpp_backend);
    new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Test connection");
    assert!(
        held.holding(),
        "the action returned with the test unanswered"
    );
    assert_eq!(held.arrived(), "/api/extra/generate/stream");
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Testing…");
    let row = (settings(&mut app).rows.iter())
        .find(|row| row.label == "Connection")
        .unwrap();
    assert_eq!(row.color, Some(P.muted), "in the muted role");
    assert_eq!(
        acts(&mut app),
        ["Save", "Save as", "Rename", "Delete"],
        "no test offered while one runs"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(
        settings(&mut app).current().unwrap().label,
        "Provider",
        "keys are taken meanwhile"
    );
    draw(&mut app, 120, 40);
    assert!(held.holding());
    held.release();
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");
    let endpoint = format!("127.0.0.1:{}", held.port);
    let status = value_of(&mut app, &endpoint, 0).0;
    assert!(
        status.starts_with("Connected"),
        "the endpoint under it: {status:?}"
    );
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save", "Save as", "Rename", "Delete", "Test connection"]
    );
}

/// The issue: a passing test that learns the context size read "Disconnected", the box's re-read
/// after the action seeing the changed settings and taking the verdict back.
#[test]
fn a_passing_test_that_learns_the_context_size_keeps_its_verdict() {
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
            if switch.load(SeqCst) {
                (200, r#"{"value":13312}"#.to_owned())
            } else {
                (500, String::new())
            }
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    new_chat(&mut app);
    on_koboldcpp(&mut app, port);
    // Configured through the box, whose metadata refresh asks for a window and learns none.
    let change = Action::Set(Target::Connection("context_size_auto_update"), json!(false));
    app.perform(change);
    wait_until(&mut app, |_| asked.load(SeqCst) >= 1);
    answering.store(true, SeqCst);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Context size", 0).0, "None");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Test connection");
    settle(&mut app);
    assert_eq!(
        value_of(&mut app, "Context size", 0).0,
        "13312",
        "the test learned it"
    );
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");
    std::thread::sleep(Duration::from_millis(300));
    app.drain_events();
    app.tick();
    assert_eq!(
        value_of(&mut app, "Connection", 0).0,
        "Connected",
        "and keeps it past every later re-read"
    );
}

#[test]
fn a_chat_opens_before_its_connection_answers_and_the_answer_fills_its_context_size() {
    let (mut app, events) = start("never-blocks-open");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    command(&mut app, "/close");
    app.perform(Action::OpenChat(id.clone()));
    assert!(
        held.holding(),
        "the chat opened with its metadata unanswered"
    );
    assert_eq!(held.arrived(), "/api/extra/true_max_context_length");
    let chat = app.chat.as_ref().expect("the chat is shown");
    assert_eq!(chat.id, id);
    assert_eq!(chat.status.usage.and_then(|usage| usage.size), None);
    type_text(&mut app, "hello");
    assert_eq!(composer(&app), "hello", "keys are taken meanwhile");
    draw(&mut app, 80, 24);
    assert!(held.holding());
    held.release();
    wait_until(&mut app, |app| {
        let usage = app.chat.as_ref().and_then(|chat| chat.status.usage);
        usage.and_then(|usage| usage.size) == Some(13312)
    });

    app.composer.take();
    command(&mut app, "/close");
    events
        .send(StreamEvent::Refreshed {
            chat_id: id.clone(),
        })
        .unwrap();
    let error = Error::ChatNotLoaded;
    events
        .send(StreamEvent::RefreshFailed {
            chat_id: id.clone(),
            error,
        })
        .unwrap();
    app.drain_events();
    assert_eq!(
        take_report(&mut app),
        None,
        "nothing applied to a closed chat"
    );
}

#[test]
fn stopping_a_generation_returns_before_the_backend_answers_its_abort() {
    let (mut app, _events) = start("never-blocks-abort");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    app.runtime
        .with_chat(&id, |chat| chat.streaming = true)
        .unwrap();
    set_live(&mut app, Generate::Send("Hi".to_owned()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(held.holding(), "esc returned with the abort unanswered");
    let mut path = held.arrived();
    while path != "/api/extra/abort" {
        path = held.arrived();
    }
    assert_eq!(take_report(&mut app), None, "the stop was taken");
    press(&mut app, &[KeyCode::Up]);
    draw(&mut app, 80, 24);
    assert!(held.holding());
    held.release();
}

#[test]
fn the_inspector_opens_loading_and_the_inspection_answers_it_off_the_input_thread() {
    let (mut app, events) = start("never-blocks-inspector");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let sized = settings_patch!(
        connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]),
    );
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspector");
    let inspect = |app: &mut App| {
        type_text(app, "Hi");
        press(app, &[KeyCode::Enter]);
    };
    inspect(&mut app);
    assert!(
        held.holding(),
        "the send returned with the prompt's counts unanswered"
    );
    assert_eq!(held.arrived(), "/api/extra/tokencount");
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else {
        panic!("the inspector opens at once");
    };
    let first = inspector.loading.expect("loading");
    let buffer = draw(&mut app, 120, 40);
    let (_, title, window) = box_areas(buffer.area);
    assert_eq!(
        cells(&buffer, title.y, title.x, title.right()).trim_end(),
        "Prompt inspector — esc: cancel"
    );
    assert_eq!(
        cells(&buffer, window.y, window.x, window.right()).trim_end(),
        "Loading...",
        "the loading row"
    );
    assert_eq!(fg_at(&buffer, window.x, window.y), P.muted);
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        app.live().is_none(),
        "enter sends nothing before the prompt is there"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "esc closes it meanwhile");
    assert_eq!(composer(&app), "Hi", "the text stays");
    let answer = ashyo::runtime::Answer::Inspection("{}".to_owned());
    events
        .send(StreamEvent::Answered {
            request: first,
            answer,
        })
        .unwrap();
    app.drain_events();
    assert!(
        app.boxes.is_empty(),
        "an answer for a closed inspector is dropped"
    );

    app.composer.take();
    inspect(&mut app);
    assert!(held.holding());
    press(&mut app, &[KeyCode::Down]);
    draw(&mut app, 120, 40);
    held.release();
    settle(&mut app);
    assert_eq!(take_report(&mut app), None);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else {
        panic!("the inspector stays up");
    };
    assert!(
        inspector.artifact.contains("Hi"),
        "{:?}",
        inspector.artifact
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "enter sends once it is there");
    assert!(app.live().is_some());
}

#[test]
fn a_settings_change_returns_before_the_connection_answers_and_the_answer_fills_the_context_size() {
    let (mut app, _events) = start("never-blocks-settings-change");
    let held = serve_held(koboldcpp_backend);
    new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let change = Action::Set(Target::Connection("context_size_auto_update"), json!(true));
    app.perform(change);
    assert_eq!(take_report(&mut app), None, "the change was taken");
    assert!(
        held.holding(),
        "the change returned with the metadata unanswered"
    );
    assert_eq!(held.arrived(), "/api/extra/true_max_context_length");
    let usage = app.chat.as_ref().and_then(|chat| chat.status.usage);
    assert_eq!(usage.and_then(|usage| usage.size), None);
    type_text(&mut app, "hello");
    assert_eq!(composer(&app), "hello", "keys are taken meanwhile");
    draw(&mut app, 80, 24);
    assert!(held.holding());
    held.release();
    wait_until(&mut app, |app| {
        let usage = app.chat.as_ref().and_then(|chat| chat.status.usage);
        usage.and_then(|usage| usage.size) == Some(13312)
    });
}

#[test]
fn a_failed_inspection_closes_the_inspector_and_is_reported() {
    let (mut app, _events) = start("never-blocks-inspection-fails");
    let held = serve_held(|path| {
        if path.ends_with("tokencount") {
            (200, r#"{"value":5000}"#.to_owned())
        } else {
            koboldcpp_backend(path)
        }
    });
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let tiny = settings_patch!(
        connection_overrides: Map::from_iter([("context_size".to_owned(), json!(64))]),
    );
    app.runtime.update_chat_settings(&id, &tiny).unwrap();
    command(&mut app, "/inspector");
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding());
    assert_eq!(held.arrived(), "/api/extra/tokencount");
    assert!(matches!(app.boxes.last(), Some(Surface::Inspector(_))));
    held.release();
    let reported = failure(&mut app);
    assert!(app.boxes.is_empty(), "the inspector closes");
    let reported = reported.expect("the failure is reported");
    assert!(
        reported.starts_with("The prompt does not fit the context budget"),
        "{reported}"
    );
}

#[test]
fn a_listing_whose_worker_panics_leaves_no_loading_row() {
    let (mut app, _events) = start("never-blocks-panic");
    app.list_models = Arc::new(|_, _| panic!("a listing panicked on purpose"));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-1");
    ctrl(&mut app, 'p');
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("The model listing panicked."),
        "reported as a failed listing"
    );
    assert!(app.dock.is_none());
    assert_hides(&mut app, "Loading models...");
}

#[test]
fn a_refresh_that_fails_is_reported_on_its_chat() {
    let (mut app, events) = start("never-blocks-refresh-failure");
    let id = new_chat(&mut app);
    let error = Error::ChatNotLoaded;
    events
        .send(StreamEvent::RefreshFailed { chat_id: id, error })
        .unwrap();
    app.drain_events();
    assert_eq!(
        failure(&mut app).as_deref(),
        Some(Error::ChatNotLoaded.to_string().as_str())
    );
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
    assert_eq!(
        list_labels(&mut app),
        ["Model One", "Auto Router", "Model Three •"],
        "as the model picker lists them"
    );
    assert_eq!(box_list(&mut app).cursor, 2, "on the chat's");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "settings — Model — enter: set, esc: back");
    assert!(
        rows.iter()
            .any(|row| row.contains("Model One  test/model-1") && row.contains("262144 context")),
        "{}",
        rows.join("\n")
    );
    type_text(&mut app, "AUTO");
    assert_eq!(list_labels(&mut app), ["Auto Router"], "typing narrows");
    assert_eq!(
        box_title(&mut app),
        "settings — Model — search: AUTO — enter: set, esc: clear"
    );
    type_text(&mut app, "x");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "no model matches");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Enter]);
    assert_eq!(
        shown_chat(&app).status.model.as_deref(),
        Some("openrouter/auto")
    );
    assert_eq!(value_of(&mut app, "Model", 0).0, "openrouter/auto");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(list_labels(&mut app).len(), 3, "esc clears the text first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    app.list_models = loopback_models(serve(500, String::new()));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app).as_deref(), Some("Model listing failed."));
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));

    select_row(&mut app, "Model providers", 0);
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud", "Chutes", "nameless"]);
    assert_eq!(
        box_title(&mut app),
        "settings — Model providers — enter: add, esc: back"
    );
    choose(&mut app, "Chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["AtlasCloud", "nameless"],
        "those not yet listed"
    );
    choose(&mut app, "nameless");
    assert_eq!(
        chat_setting(&app, Kind::Connection, "model_providers"),
        json!(["chutes", "nameless"])
    );
    assert_eq!(
        acts(&mut app),
        ["Reset", "Remove chutes", "Remove nameless"]
    );
    run_act(&mut app, "Remove chutes");
    assert_eq!(
        chat_setting(&app, Kind::Connection, "model_providers"),
        json!(["nameless"])
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "AtlasCloud");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "Nothing left to add.");
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

#[test]
fn a_switch_with_unsaved_changes_is_answered_in_the_title_row() {
    let (mut app, _events) = start("settings-switch");
    app.runtime
        .save_library_object(Kind::SystemPrompt, None, "Terse", &Map::new())
        .unwrap();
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
    assert!(
        matches!(settings(&mut app).mode, BoardMode::Rows),
        "the selection again asks nothing"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    assert!(box_title(&mut app).contains("Unsaved changes: Discard and switch"));
    assert_eq!(
        description_row(&mut app),
        " Switching to Terse will discard the current changes unless you save them first."
    );
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    assert!(box_title(&mut app).contains("Unsaved changes: Cancel"));
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(
        value_of(&mut app, "Preset", 0).0,
        selected,
        "cancel keeps it"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        matches!(settings(&mut app).mode, BoardMode::Rows),
        "esc cancels"
    );
    assert_eq!(value_of(&mut app, "Preset", 0).0, selected);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Terse");
    assert_eq!(
        settings(&mut app).content.settings.system_prompt,
        None,
        "discard and switch"
    );
    edit(&mut app, "Saved first.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, selected);
    let config = app.runtime.config();
    let terse = (config.system_prompts.iter())
        .find(|prompt| prompt.name == "Terse")
        .unwrap();
    assert_eq!(terse.content, "Saved first.", "save then switch");

    let cold = json!({"temperature": 0.2}).as_object().unwrap().clone();
    app.runtime
        .save_library_object(Kind::TextCompletions, None, "Cold", &cold)
        .unwrap();
    open_category(&mut app, Category::Connection);
    pick(
        &mut app,
        "Preset",
        0,
        "Local · KoboldCPP · Text Completions",
    );
    open_category(&mut app, Category::Samplers);
    set_field(&mut app, "Temperature", 0, "0.3");
    pick(&mut app, "Preset", 0, "Cold");
    assert_eq!(
        description_row(&mut app),
        " Switching to Cold will discard the current changes. No selected item to save into.",
        "nothing selected to save into"
    );
    press(&mut app, &[KeyCode::Tab]);
    assert!(
        box_title(&mut app).contains("Unsaved changes: Cancel"),
        "so no Save then switch"
    );
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Cold");
    assert_eq!(
        value_of(&mut app, "Temperature", 0),
        ("0.2".to_owned(), false)
    );
}

#[test]
fn with_no_chat_open_the_settings_read_and_write_the_chat_defaults() {
    let (mut app, _events) = start("settings-defaults");
    command(&mut app, "/settings");
    assert!(matches!(app.boxes.last(), Some(Surface::Settings(_))));
    assert_eq!(settings(&mut app).content.chat_id, None);
    open_category(&mut app, Category::Connection);
    pick(
        &mut app,
        "Preset",
        0,
        "Local · KoboldCPP · Text Completions",
    );
    assert_eq!(failure(&mut app), None);
    let config = app.runtime.config();
    assert_eq!(
        config.defaults.selection(Kind::Connection),
        Some("Local"),
        "the defaults select it"
    );
    set_field(&mut app, "Port", 0, "5009");
    assert_eq!(value_of(&mut app, "Port", 0), ("5009".to_owned(), true));
    select_row(&mut app, "Preset", 0);
    assert!(acts(&mut app).contains(&"Save".to_owned()));
    run_act(&mut app, "Save as");
    for _ in 0.."Untitled".len() {
        press(&mut app, &[KeyCode::Backspace]);
    }
    type_text(&mut app, "Nine");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        app.notice,
        Some(Report::Notice("Saved as Nine.".to_owned()))
    );
    open_category(&mut app, Category::Participants);
    pick(&mut app, "Preset", 1, "Aria");
    press(&mut app, &[KeyCode::Esc]);
    let config = app.runtime.config();
    assert_eq!(config.defaults.selection(Kind::Connection), Some("Nine"));
    let nine = (config.connection_presets.iter())
        .find(|preset| preset.name == "Nine")
        .unwrap();
    assert_eq!(nine.port, Some(5009));
    new_chat(&mut app);
    assert_eq!(
        chat_setting(&app, Kind::Connection, "port"),
        json!(5009),
        "a new chat starts from them"
    );
    assert_eq!(
        shown_chat(&app).view.turns.len(),
        1,
        "with the character's greeting"
    );
    let id = app.chat.as_ref().map(|chat| chat.id.clone());
    command(&mut app, "/settings");
    assert_eq!(
        settings(&mut app).content.chat_id,
        id,
        "with a chat shown, the chat's own"
    );
}

#[test]
fn with_no_chat_open_the_model_row_and_the_test_read_the_chat_defaults() {
    let (mut app, _events) = start("settings-defaults-model");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Test connection");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first.")
    );
    pick(&mut app, "Provider", 0, "OpenRouter");
    stage_stub_account(&app.runtime);
    pick(&mut app, "Account", 0, STUB_ACCOUNT);
    assert_eq!(
        value_of(&mut app, "API key", 0),
        ("Saved key".to_owned(), false)
    );
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app).len(), 3);
    choose(&mut app, "Model Three");
    assert_eq!(
        value_of(&mut app, "Model", 0),
        ("test/model-3".to_owned(), true)
    );
    let config = app.runtime.config();
    let model = config.defaults.setting(&config, Kind::Connection, "model");
    assert_eq!(model.unwrap().value, json!("test/model-3"));
    pick(&mut app, "Account", 0, "None");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Test connection");
    assert_eq!(failure(&mut app).as_deref(), Some("API key is required."));
}

#[test]
fn the_appearance_rows_write_the_preferences() {
    let (mut app, _events) = start("settings-appearance");
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Right]);
    let labels: Vec<String> = (settings(&mut app).rows.iter())
        .map(|row| row.label.clone())
        .collect();
    assert_eq!(
        labels,
        [
            "Theme colors",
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
    assert!(unsaved(&mut app).is_none(), "no status row");
    select_row(&mut app, "Show message timestamps", 0);
    assert_eq!(
        value_of(&mut app, "Show message timestamps", 0).0,
        "Enabled"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(!app.runtime.config().ui.show_message_timestamps);
    assert_eq!(
        value_of(&mut app, "Show message timestamps", 0).0,
        "Disabled"
    );
    select_row(&mut app, "Reasoning display", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Always expanded", "Always collapsed", "Only last expanded"]
    );
    assert_eq!(box_list(&mut app).cursor, 1);
    choose(&mut app, "Only last expanded");
    assert_eq!(
        app.runtime.config().ui.values()["reasoning_display"],
        json!("last_expanded")
    );
    assert_eq!(
        value_of(&mut app, "Reasoning display", 0).0,
        "Only last expanded"
    );
}

#[test]
fn the_color_scheme_list_previews_as_its_highlight_moves() {
    let (mut app, _events) = start("settings-scheme");
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(settings(&mut app).current().unwrap().label, "Theme colors");
    assert_eq!(settings(&mut app).previewed_scheme(), None);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app).len(), 8);
    assert_eq!(
        settings(&mut app).previewed_scheme(),
        Some(ashyo::config::ColorScheme::BlueGraphite),
        "the list opens on the scheme in force"
    );
    assert_eq!(
        box_title(&mut app),
        "settings — Theme colors — ↑↓: preview, enter: choose, esc: cancel"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(
        settings(&mut app).previewed_scheme(),
        Some(ashyo::config::ColorScheme::BlueMist),
        "the hook follows the highlight"
    );
    let rows = picker_box(&mut app).1;
    let rule = rows.iter().position(|row| row.starts_with("────")).unwrap();
    assert!(
        rows[rule + 1].starts_with(" Previewing Blue Mist."),
        "{:?}",
        rows[rule + 1]
    );
    let said = rows[rule + 1..].join(" ");
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        said.ends_with(
            "Enter keeps it and writes it to your config file; esc puts Blue Graphite back."
        ),
        "{said}"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(settings(&mut app).previewed_scheme(), None, "esc ends it");
    assert_eq!(
        app.runtime.config().ui.color_scheme,
        ashyo::config::ColorScheme::BlueGraphite,
        "and keeps the scheme"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Violet Mist");
    assert_eq!(settings(&mut app).previewed_scheme(), None);
    assert_eq!(
        app.runtime.config().ui.color_scheme,
        ashyo::config::ColorScheme::VioletMist,
        "enter keeps it"
    );
    assert_eq!(value_of(&mut app, "Theme colors", 0).0, "Violet Mist");
}

#[test]
fn the_endpoints_under_the_test_row_refresh_each_tick() {
    let (mut app, _events) = start("settings-endpoints");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    let listed = |app: &mut App| {
        (settings(app).rows.iter())
            .filter(|row| row.label.starts_with("127.0.0.1:"))
            .count()
    };
    assert_eq!(listed(&mut app), 0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = format!("http://127.0.0.1:{port}/");
    let _ = app
        .runtime
        .claim_endpoint(&url, ashyo::runtime::Gate::Immediate);
    assert_eq!(listed(&mut app), 0, "not until the tick");
    app.tick();
    assert!(listed(&mut app) >= 1, "the endpoint under the Test row");
    let rows = &settings(&mut app).rows;
    let test = rows
        .iter()
        .position(|row| row.label == "Connection")
        .unwrap();
    assert_eq!(rows[test + 1].label, "Endpoints");
    let endpoint = &rows[test + 2];
    assert_eq!(endpoint.label, format!("127.0.0.1:{port}"));
    assert!(endpoint.color.is_some(), "in status color");
}

// The library, in its box.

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
    let shown = library.content.shown[library.category].clone();
    shown.unwrap_or_default()
}

/// The item of `kind` named `name` as the config holds it, each field in its JSON form.
fn item(app: &App, kind: Kind, name: &str) -> Map<String, Value> {
    app.runtime
        .config()
        .current_fields(kind, Some(name))
        .unwrap()
}

#[test]
fn the_library_box_lists_the_kinds_over_the_item_s_rows() {
    let (mut app, _events) = start("library-box");
    command(&mut app, "/library");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "library — ← →: switch pane, esc: close");
    let kinds: Vec<&str> = (rows.iter().take(8))
        .map(|row| row.split('│').next().unwrap())
        .map(|kind| kind.trim_start_matches('❯').trim())
        .collect();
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
    let item = rows[0].split('│').nth(1).unwrap().trim_end();
    assert!(
        item.starts_with("    Connection preset ") && item.ends_with(" Local"),
        "the row naming the item shown: {item:?}"
    );
    assert!(
        (rows.iter()).any(|row| row.contains("  Provider ") && row.ends_with(" KoboldCPP")),
        "the item's fields, each its display text:\n{}",
        rows.join("\n")
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        box_title(&mut app),
        "library — enter: change, tab: actions, esc: close"
    );
    select_row(&mut app, "Port", 0);
    assert!(
        description_row(&mut app).starts_with(" min 1 · max 65535"),
        "the field's note in the description rows"
    );
    let before = (library(&mut app).category, library(&mut app).cursor);
    for c in "qhjklnirxm".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(
            matches!(board_mode(&mut app), BoardMode::Rows),
            "{c} asks nothing"
        );
    }
    assert!(
        matches!(app.boxes.last(), Some(Surface::Library(_))),
        "q closes nothing"
    );
    let library = library(&mut app);
    assert_eq!(
        (library.category, library.cursor),
        before,
        "no letter moves"
    );
    assert_eq!(app.runtime.config().item_names(Kind::Connection), ["Local"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_item_row_lists_the_kind_s_items_in_place_and_shows_the_one_chosen() {
    let (mut app, _events) = start("library-items");
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    (app.runtime)
        .save_library_object(
            Kind::Connection,
            None,
            "Router",
            values.as_object().unwrap(),
        )
        .unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        library(&mut app).current().unwrap().label,
        "Connection preset"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Local", "Router"]);
    assert_eq!(box_list(&mut app).cursor, 0, "on the item shown");
    assert_eq!(
        box_title(&mut app),
        "library — Connection preset — enter: choose, esc: back"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_eq!(shown(&mut app), "Local", "esc chooses nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Router");
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_eq!(shown(&mut app), "Router");
    assert_eq!(failure(&mut app), None);
    assert!(
        (library(&mut app).rows.iter()).any(|row| row.label == "Model"),
        "the chosen item's fields"
    );
    press(
        &mut app,
        &[KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right],
    );
    assert_eq!(
        shown(&mut app),
        "Router",
        "each kind keeps the item it shows"
    );
}

#[test]
fn the_title_row_runs_the_toolbar() {
    let (mut app, _events) = start("library-toolbar");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    assert_eq!(
        acts(&mut app),
        ["New", "Rename", "Delete"],
        "no Import card but on the characters"
    );
    run_act(&mut app, "New");
    assert!(
        box_title(&mut app).starts_with("library — new persona: "),
        "{}",
        box_title(&mut app)
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app).as_deref(), Some("Name is required."));
    assert!(matches!(board_mode(&mut app), BoardMode::Name { .. }));
    type_text(&mut app, "Ada");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app).as_deref(), Some("Name already exists."));
    assert!(
        matches!(board_mode(&mut app), BoardMode::Name { .. }),
        "the question stays until a name is taken"
    );
    press(&mut app, &[KeyCode::Backspace; 4]);
    type_text(&mut app, "Bob");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_eq!(shown(&mut app), "Bob", "the new item shown");
    let names = |app: &App, kind| app.runtime.config().item_names(kind);
    assert!(names(&app, Kind::Persona).contains(&"Bob".to_owned()));

    run_act(&mut app, "Rename");
    assert_eq!(box_title(&mut app), "library — rename: Bob — enter: rename, esc: cancel", "the name to change");
    press(&mut app, &[KeyCode::Backspace; 3]);
    type_text(&mut app, "Robert");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(shown(&mut app), "Robert");
    assert!(!names(&app, Kind::Persona).contains(&"Bob".to_owned()));

    run_act(&mut app, "Delete");
    assert_eq!(
        box_title(&mut app),
        format!("library — {DELETE_ITEM} [y/N] — y: delete, n / esc: keep")
    );
    assert_eq!(description_row(&mut app), " Robert");
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert!(names(&app, Kind::Persona).contains(&"Robert".to_owned()));
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(failure(&mut app), None);
    assert!(!names(&app, Kind::Persona).contains(&"Robert".to_owned()));
    assert_eq!(
        shown(&mut app),
        names(&app, Kind::Persona)[0],
        "the first item shown"
    );

    highlight_kind(&mut app, Kind::Character);
    assert_eq!(acts(&mut app), ["New", "Import card", "Rename", "Delete"]);
    run_act(&mut app, "Import card");
    assert!(box_title(&mut app).starts_with("library — import card: "));
    assert_eq!(description_row(&mut app), " Path to a .json or .png file.");
    type_text(&mut app, "/nonexistent/card.png");
    press(&mut app, &[KeyCode::Enter]);
    let refusal = failure(&mut app).unwrap();
    assert!(refusal.starts_with("/nonexistent/card.png: "), "{refusal}");
    assert!(matches!(board_mode(&mut app), BoardMode::Name { .. }));
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Import card");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        matches!(board_mode(&mut app), BoardMode::Rows) && take_report(&mut app).is_none(),
        "no path imports nothing, as dialog closed with no file"
    );
    let card =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/library-toolbar/card.json");
    fs::write(&card, r#"{"name": "Nova", "description": "A star."}"#).unwrap();
    run_act(&mut app, "Import card");
    type_text(&mut app, card.to_str().unwrap());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(take_report(&mut app), None, "no success is reported");
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_eq!(shown(&mut app), "Nova", "the imported card shown");
    assert_eq!(
        item(&app, Kind::Character, "Nova")["description"],
        "A star."
    );
}

#[test]
fn an_empty_kind_reads_two_lines_over_its_new_item() {
    let (mut app, _events) = start("library-empty");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::ChatCompletions);
    let (_, rows) = picker_box(&mut app);
    let right: Vec<&str> = (rows.iter().take(3))
        .map(|row| row.split('│').nth(1).unwrap().trim())
        .collect();
    assert_eq!(
        right,
        [
            "No sampler presets (chat)",
            EMPTY,
            &format!("❯   {NEW_ITEM}")
        ]
    );
    assert_eq!(acts(&mut app), ["New"]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(box_title(&mut app).starts_with("library — new sampler preset: "));
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(shown(&mut app), "Warm");
    assert_eq!(
        library(&mut app).current().unwrap().label,
        "Sampler preset",
        "the item row, the highlight kept on the first row"
    );
    assert_hides(&mut app, EMPTY);
}

#[test]
fn the_library_edits_a_field_of_each_control_in_its_row_and_saves_it_to_the_item() {
    let (mut app, _events) = start("library-controls");
    (app.runtime)
        .save_library_object(Kind::TextCompletions, None, "Cold", &Map::new())
        .unwrap();
    command(&mut app, "/library");

    highlight_kind(&mut app, Kind::Character);
    let character = shown(&mut app);
    select_row(&mut app, "Description", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        box_title(&mut app),
        "library — Description: editing — enter: save, esc: cancel"
    );
    replace(&mut app, "A pilot.");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_ne!(
        item(&app, Kind::Character, &character)["description"],
        "A pilot."
    );
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "A pilot.");
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(board_mode(&mut app), BoardMode::Rows));
    assert_eq!(
        item(&app, Kind::Character, &character)["description"],
        "A pilot.",
        "a text area"
    );
    select_row(&mut app, "Greetings", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Hi.");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "Hey.");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        item(&app, Kind::Character, &character)["greetings"],
        json!(["Hi.", "Hey."]),
        "a list, one entry a line"
    );
    assert_shows(&mut app, "Greeting 1: Hi. Greeting 2: Hey.");

    highlight_kind(&mut app, Kind::ContextTemplate);
    let template = shown(&mut app);
    let fields = |app: &App| item(app, Kind::ContextTemplate, &template);
    let trim = fields(&app)["trim_spaces"].clone();
    select_row(&mut app, "Trim spaces", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        fields(&app)["trim_spaces"],
        json!(!trim.as_bool().unwrap()),
        "a boolean flips"
    );
    select_row(&mut app, "Prompt post-processing", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        [
            "None",
            "Merge consecutive",
            "Semi-strict",
            "Strict",
            "Single user message"
        ],
        "an enum's options, in place"
    );
    choose(&mut app, "Strict");
    assert_eq!(fields(&app)["prompt_post_processing"], "strict");
    set_field(&mut app, "Example separator", 0, "***");
    assert_eq!(fields(&app)["example_separator"], "***", "a text");
    set_field(&mut app, "Rows", 0, "[");
    let refusal = failure(&mut app).unwrap();
    assert!(refusal.starts_with("Invalid JSON: "), "{refusal}");
    assert!(
        matches!(board_mode(&mut app), BoardMode::Edit(_)),
        "a refused value stays in its field"
    );
    press(&mut app, &[KeyCode::Esc]);

    highlight_kind(&mut app, Kind::TextCompletions);
    set_field(&mut app, "Temperature", 0, "warm");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("\"warm\" is not a number.")
    );
    replace(&mut app, "0.25");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        item(&app, Kind::TextCompletions, "Cold")["temperature"],
        json!(0.25),
        "a number"
    );

    highlight_kind(&mut app, Kind::Connection);
    set_field(&mut app, "Port", 0, "5003");
    assert_eq!(item(&app, Kind::Connection, "Local")["port"], json!(5003));
}

#[test]
fn the_library_lists_a_connection_s_models_and_providers_in_place() {
    let (mut app, _events) = start("library-models");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    app.list_model_providers = Arc::new(|_, _| Ok(listed_providers()));
    stage_stub_account(&app.runtime);
    let values = json!({"provider": "openrouter", "protocol": "chat_completions",
                        "account": STUB_ACCOUNT});
    (app.runtime)
        .save_library_object(
            Kind::Connection,
            None,
            "Router",
            values.as_object().unwrap(),
        )
        .unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right, KeyCode::Enter]);
    choose(&mut app, "Router");
    let listed = |app: &App| item(app, Kind::Connection, "Router")["model_providers"].clone();

    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Model One", "Auto Router", "Model Three"],
        "the preset's models, in place"
    );
    type_text(&mut app, "three");
    assert_eq!(list_labels(&mut app), ["Model Three"], "typing narrows");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        item(&app, Kind::Connection, "Router")["model"],
        "test/model-3"
    );

    select_row(&mut app, "Model providers", 0);
    assert_eq!(
        library(&mut app).current().unwrap().value.as_deref(),
        Some("Any provider")
    );
    assert_eq!(acts(&mut app), Vec::<String>::new());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud", "Chutes", "nameless"]);
    choose(&mut app, "Chutes");
    assert_eq!(listed(&app), json!(["chutes"]));
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "AtlasCloud");
    assert_eq!(listed(&app), json!(["chutes", "atlas-cloud"]));
    assert_eq!(
        acts(&mut app),
        ["Remove chutes", "Remove atlas-cloud"],
        "each provider's removal, as chips"
    );
    run_act(&mut app, "Remove chutes");
    assert_eq!(listed(&app), json!(["atlas-cloud"]));
    pick(&mut app, "Model providers", 0, "Chutes");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "nameless");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), Vec::<String>::new());
    assert!(
        picker_box(&mut app)
            .1
            .iter()
            .any(|row| row.contains(NOTHING_TO_ADD)),
        "words when every provider is listed"
    );
    press(&mut app, &[KeyCode::Esc]);

    select_row(&mut app, "Model quantizations", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "fp8");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "bf16");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        item(&app, Kind::Connection, "Router")["model_quantizations"],
        json!(["fp8", "bf16"]),
        "a multi-select, one a line"
    );
}

/// As `Runtime::list_model_providers` decodes them.
fn listed_providers() -> Vec<ModelProvider> {
    [
        ("atlas-cloud", "AtlasCloud"),
        ("chutes", "Chutes"),
        ("nameless", "nameless"),
    ]
    .into_iter()
    .map(|(id, name)| ModelProvider {
        id: id.to_owned(),
        name: name.to_owned(),
    })
    .collect()
}

#[test]
fn quitting_closes_the_open_chat() {
    let (mut app, _events) = start("quit");
    let id = new_chat(&mut app);
    let runtime = Arc::clone(&app.runtime);
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(app.quit);
    drop(app);
    assert!(runtime.catalog().contains_key(&id));
    assert!(matches!(runtime.chat_view(&id), Err(Error::ChatNotLoaded)));
}

#[test]
fn shutdown_returns_a_failure_to_close_the_chat_for_main_to_report() {
    let (mut app, _events) = start("shutdown-failure");
    let id = new_chat(&mut app);
    let chats =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/shutdown-failure/chats");
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.contains(&id), "{message}");
    assert!(app.chat.is_none());
    assert_eq!(app.shutdown(), Ok(()));
}

#[test]
fn a_click_on_the_activity_row_focuses_the_transcript_and_selects_nothing() {
    let (mut app, _events) = start("activity-click");
    chat_with_turns(&mut app, 30);
    set_live(&mut app, Generate::Send(String::new()));
    draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(layout.activity, 2);
    for y in [layout.transcript, layout.transcript + 1] {
        app.focus = Focus::Composer;
        drag(&mut app, (10, y), (20, y));
        assert_eq!(app.focus, Focus::Transcript);
        assert!(!app.selection.on && app.selected_text().is_none());
    }
    drag(&mut app, (4, 0), (10, layout.transcript + 1));
    let (_, head) = app.selection_bounds();
    let last = app.transcript.offset + usize::from(layout.transcript) - 1;
    assert!(
        head.0 <= last,
        "the drag stays on the transcript's drawn rows"
    );
}

// The chat picker and the open chats.

#[test]
fn the_picker_lists_the_open_chats_a_rule_and_the_chats_on_disk_and_narrows_by_typing() {
    let (mut app, _events) = start("picker-rows");
    for name in ["Tea party", "Picnic", "Garden tea"] {
        saved_chat(&app, name);
    }
    ctrl(&mut app, 's');
    assert_eq!(
        picker_rows(&mut app),
        ["Garden tea", "Picnic", "Tea party"],
        "newest modified first"
    );
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "chats — enter: open, tab: actions, esc: close");
    assert_eq!(rows[..3], ["❯ Garden tea", "  Picnic", "  Tea party"]);
    let buffer = draw(&mut app, 80, 24);
    let (_, _, window) = box_areas(buffer.area);
    assert_eq!(fg_at(&buffer, window.x, window.y), P.accent);
    assert_eq!(buffer[(window.x + 4, window.y)].bg, P.selected_bg);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).name(), "Garden tea");
    assert!(app.boxes.is_empty(), "opening takes the picker down");
    let temporary = {
        command(&mut app, "/new");
        command(&mut app, "/chat temp");
        shown_chat(&app).id.clone()
    };
    command(&mut app, "/chat");
    assert_eq!(
        picker_rows(&mut app),
        ["User / Assistant", "Garden tea", "─", "Picnic", "Tea party"],
        "the open chats pinned, the one shown last first, a temporary chat never listed"
    );
    assert!(
        picker(&mut app)
            .rows()
            .iter()
            .all(|row| !matches!(row, Row::Chat(entry) if entry.id == temporary))
    );
    let (_, rows) = picker_box(&mut app);
    assert_eq!(rows[2], format!("  {}", "─".repeat(80)));
    let buffer = draw(&mut app, 80, 24);
    let (_, _, window) = box_areas(buffer.area);
    assert_eq!(fg_at(&buffer, window.x + 2, window.y + 2), P.border);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).cursor, 3, "the rule is stepped over");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(picker(&mut app).cursor, 1);
    type_text(&mut app, "TEA");
    assert_eq!(picker_rows(&mut app), ["Garden tea", "─", "Tea party"]);
    assert_eq!(
        picker(&mut app).chosen().unwrap().label,
        "Garden tea",
        "the highlight stays on its chat"
    );
    let (title, _) = picker_box(&mut app);
    assert_eq!(title, "chats — search: TEA — enter: open, esc: clear");
    type_text(&mut app, " x");
    assert!(picker_rows(&mut app).is_empty());
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "chats — search: TEA x — enter: create, esc: clear");
    assert_eq!(
        rows[0],
        "  (nothing here says \"TEA x\" — enter creates it, esc clears it)"
    );
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    assert_eq!(
        picker_rows(&mut app),
        ["Garden tea", "─", "Tea party"],
        "backspace widens"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(picker(&mut app).text, "", "esc clears the text first");
    assert_eq!(picker_rows(&mut app).len(), 5);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then closes");
    ctrl(&mut app, 's');
    ctrl(&mut app, 's');
    assert!(app.boxes.is_empty(), "ctrl+s closes what it opened");
}

#[test]
fn the_picker_opens_creates_by_name_and_does_nothing_with_nothing_and_chat_temp_is_temporary() {
    let (mut app, _events) = launch("picker-open");
    let (_, rows) = picker_box(&mut app);
    assert_eq!(rows[0], "  (no known chats)");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        app.chat.is_none() && !app.boxes.is_empty(),
        "nothing with nothing"
    );
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.chat.is_none(), "blanks name nothing");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "Book  club");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    let book = shown_chat(&app).id.clone();
    assert_eq!(
        app.runtime.chat_view(&book).unwrap().name.as_deref(),
        Some("Book club")
    );
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Book club");
    let id = saved_chat(&app, "Picnic");
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["Book club", "─", "Picnic"]);
    type_text(&mut app, "pic");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, id, "enter opens the highlighted chat");
    assert_eq!(app.focus, Focus::Composer);
    assert_eq!(app.parked[0].0.id, book, "the other stays open");
    command(&mut app, "/chat");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, id, "the shown chat is shown");
    assert!(app.boxes.is_empty());
    command(&mut app, "/chat temp");
    let chat = shown_chat(&app);
    assert!(chat.view.temporary);
    assert!(app.runtime.chat_view(&chat.id).unwrap().temporary);
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "User / Assistant (temp)");
}

#[test]
fn details_and_delete_run_from_the_title_row() {
    let (mut app, _events) = start("picker-actions");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Shall we  have\ntea?");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    new_chat(&mut app);
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        picker(&mut app).mode,
        Mode::Rows,
        "a chat never saved has no actions"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Tab]);
    assert_eq!(
        picker_box(&mut app).0,
        "chats — Tea party: details — enter: show, tab: delete, esc: back"
    );
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(picker(&mut app).text, "", "the title row owns the keys");
    press(&mut app, &[KeyCode::Enter]);
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "chats — Tea party: details — esc: back");
    let size = app.runtime.catalog()[&id].file_size;
    assert_eq!(
        rows[..10],
        [
            "Tea party".to_owned(),
            "Shall we have tea?".to_owned(),
            String::new(),
            "Persona: User".to_owned(),
            "Character: Assistant".to_owned(),
            "Turns: 1".to_owned(),
            format!("Size: {}", super::format::size(size)),
            format!(
                "Created: {}",
                super::format::time(app.runtime.catalog()[&id].meta.time_created)
            ),
            format!(
                "Modified: {}",
                super::format::maybe_time(app.runtime.catalog()[&id].meta.time_modified)
            ),
            "Duration: —".to_owned(),
        ]
    );
    assert_eq!(
        super::format::duration(3903),
        "     1h  5m  3s",
        "duration"
    );
    assert_eq!(super::format::duration(42), "            42s");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "esc returns to the rows");
    assert_eq!(picker(&mut app).chosen().unwrap().id, id);
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(
        picker_box(&mut app).0,
        "chats — Tea party: delete — enter: delete, tab: details, esc: back"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "esc backs out");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(
        picker_box(&mut app).0,
        "chats — Tea party — Delete? [y/N] y: delete, n / esc: keep"
    );
    press(&mut app, &[KeyCode::Char('Y'), KeyCode::Char('n')]);
    assert_eq!(picker(&mut app).mode, Mode::Rows);
    press(
        &mut app,
        &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter, KeyCode::Esc],
    );
    assert!(app.runtime.catalog().contains_key(&id), "kept");
    press(
        &mut app,
        &[
            KeyCode::Tab,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Char('y'),
        ],
    );
    assert!(!app.runtime.catalog().contains_key(&id), "deleted");
    assert_eq!(picker_rows(&mut app), ["User / Assistant"]);
    assert_eq!(picker(&mut app).mode, Mode::Rows);

    press(&mut app, &[KeyCode::Esc]);
    let id = saved_chat(&app, "Doomed");
    let shown = shown_chat(&app).id.clone();
    app.perform(Action::OpenChat(id.clone()));
    ctrl(&mut app, 's');
    press(
        &mut app,
        &[
            KeyCode::Tab,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Char('y'),
        ],
    );
    assert_eq!(
        shown_chat(&app).id,
        shown,
        "the shown chat deleted, the one shown before it is shown"
    );
    assert!(
        matches!(app.boxes.last(), Some(Surface::Picker(_))),
        "the picker stays up"
    );
    assert!(matches!(
        app.runtime.chat_view(&id),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn new_close_and_rename_do_as_asked_and_refuse_as_and_go_do() {
    let (mut app, _events) = start("chat-commands");
    for text in ["/close", "/rename Tea"] {
        command(&mut app, text);
        assert_eq!(
            app.notice,
            Some(Report::Notice(NO_CHAT.to_owned())),
            "{text}"
        );
        assert_eq!(composer(&app), "");
    }
    let first = new_chat(&mut app);
    assert!(app.boxes.is_empty());
    assert_eq!(shown_chat(&app).view.name, None, "unnamed");
    command(&mut app, "/new now");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /new"));
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(failure(&mut app), None);
    assert_eq!(shown_chat(&app).view.name.as_deref(), Some("Tea time"));
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Tea time");
    assert_eq!(
        app.runtime.catalog()[&first].display_name,
        "Tea time",
        "saved"
    );
    for text in ["/rename", "/rename    "] {
        command(&mut app, text);
        assert_eq!(failure(&mut app).as_deref(), Some("Chat name is required."));
    }
    command(&mut app, "/close now");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /close"));
    command(&mut app, "/chat nope");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /chat [temp]"));
    let second = new_chat(&mut app);
    assert_ne!(second, first);
    assert_eq!(app.parked[0].0.id, first, "the first left as it is");
    app.runtime
        .with_chat(&second, |chat| chat.streaming = true)
        .unwrap();
    command(&mut app, "/close");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Cannot close chat while streaming is in progress.")
    );
    assert_eq!(shown_chat(&app).id, second);
    app.runtime
        .with_chat(&second, |chat| chat.streaming = false)
        .unwrap();
    command(&mut app, "/close");
    assert_eq!(shown_chat(&app).id, first, "the one shown before");
    assert!(matches!(
        app.runtime.chat_view(&second),
        Err(Error::ChatNotLoaded)
    ));
    assert!(
        app.runtime.catalog().contains_key(&second),
        "closed as closes: saved"
    );
    command(&mut app, "/chat temp");
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    let dock = app.dock.as_ref().unwrap();
    assert!(
        dock.rows.iter().all(|row| row.value != "/rename"),
        "the dock leaves /rename out on a temporary chat"
    );
    type_text(&mut app, "re");
    assert!(app.dock.is_none());
    type_text(&mut app, "name Tea");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(composer(&app), "", "emptied as after any command");
    assert_eq!(take_report(&mut app), None, "typed anyway it runs nothing");
    let temporary = shown_chat(&app).id.clone();
    assert_eq!(shown_chat(&app).view.name, None);
    assert_eq!(app.runtime.chat_view(&temporary).unwrap().name, None);
}

#[test]
fn switching_between_open_chats_keeps_each_with_its_state_and_its_generation() {
    let (mut app, _events) = start("switching");
    let first = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    let offset = app.transcript.offset;
    command(&mut app, "/inspector");
    set_live(&mut app, Generate::Send(String::new()));
    let second = new_chat(&mut app);
    assert!(app.live().is_none());
    draw(&mut app, 80, 24);
    assert_eq!(
        app.layout.activity, 0,
        "the activity row is the shown chat's"
    );
    let reply = add_model_turn(&app, &first, "", "");
    app.handle_event(turn_event!(Start, &first, reply.clone()));
    app.handle_event(delta(&first, &reply.id, "Once upon"));
    let (parked, _) = &app.parked[0];
    assert_eq!(
        parked.live.as_ref().unwrap().content,
        "Once upon",
        "it goes on"
    );
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(
        !app.quit && app.quit_prompt.is_some(),
        "a generation in any chat asks"
    );
    press(&mut app, &[KeyCode::Char('n')]);
    app.handle_event(StreamEvent::Failed {
        chat_id: second.clone(),
        error: Error::ApiKeyRequired,
    });
    ctrl(&mut app, 's');
    assert_eq!(
        picker_rows(&mut app),
        ["User / Assistant", "User / Assistant"]
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, first);
    assert!(shown_chat(&app).inspector, "its state kept");
    assert_eq!(app.transcript.offset, offset, "its window kept");
    assert!(!app.transcript.pinned);
    assert_shows(&mut app, "  Once upon");
    assert_eq!(app.parked[0].0.id, second);
    assert_eq!(
        app.parked[0].0.notes.last().map(|note| &note.report),
        Some(&Report::Failure("API key is required.".to_owned())),
        "a failure in a parked chat is its transcript's row"
    );
    let mut kept = reply;
    kept.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(turn_event!(Finished, &first, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app).last().unwrap(), "Once upon a time.");
}

#[test]
fn a_temporary_chat_is_deleted_on_close_and_on_switch() {
    let (mut app, _events) = start("temporary");
    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    command(&mut app, "/close");
    assert!(matches!(
        app.runtime.chat_view(&temporary),
        Err(Error::ChatNotLoaded)
    ));
    assert!(!app.runtime.catalog().contains_key(&temporary));
    press(&mut app, &[KeyCode::Esc]);

    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    let id = new_chat(&mut app);
    assert!(
        matches!(app.runtime.chat_view(&temporary), Err(Error::ChatNotLoaded)),
        "switching away deletes it"
    );
    assert!(app.parked.is_empty());
    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["User / Assistant"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, id);
    assert!(matches!(
        app.runtime.chat_view(&temporary),
        Err(Error::ChatNotLoaded)
    ));
    assert!(app.parked.is_empty());
}

#[test]
fn the_picker_is_up_at_start_and_after_the_last_close() {
    let (mut app, _events) = launch("picker-start");
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]));
    assert_eq!(app.focus, Focus::Composer);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "", "with no chat only messages");
    assert!(
        (0..3).all(|y| row(&buffer, y).is_empty()),
        "the transcript's region empty"
    );
    type_text(&mut app, "q");
    assert!(!app.quit, "the box owns the keys");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        !app.quit && app.boxes.is_empty(),
        "esc with nothing open closes nothing"
    );
    type_text(&mut app, "q");
    assert_eq!(composer(&app), "q", "no letter is bound");
    let first = new_chat(&mut app);
    new_chat(&mut app);
    command(&mut app, "/close");
    assert_eq!(shown_chat(&app).id, first);
    assert!(app.boxes.is_empty(), "another open chat is shown instead");
    command(&mut app, "/close");
    assert!(app.chat.is_none());
    assert!(
        matches!(app.boxes[..], [Surface::Picker(_)]),
        "the last close opens it"
    );
    assert_eq!(app.focus, Focus::Composer);
    assert_eq!(
        picker_rows(&mut app),
        ["User / Assistant", "User / Assistant"]
    );
}

// Input history and the model picker.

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

/// The dock's rows as drawn at 80 by 24, trailing blanks trimmed.
fn dock_rows(app: &mut App) -> Vec<String> {
    settle(app);
    let buffer = draw(app, 80, 24);
    let top = app.layout.dock_top();
    (top..top + app.layout.dock)
        .map(|y| row(&buffer, y))
        .collect()
}

fn dock_values(app: &mut App) -> Vec<String> {
    settle(app);
    let dock = app.dock.as_ref().expect("the dock is up");
    dock.rows.iter().map(|row| row.value.clone()).collect()
}

#[test]
fn the_history_file_keeps_each_text_sent_once_at_its_newest_send_and_the_newest_thousand() {
    let (mut app, _events) = start("history-file");
    send_all(&mut app, &["hello", "/keys"]);
    press(&mut app, &[KeyCode::Esc]);
    send_all(&mut app, &["  hello  ", "/nope"]);
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/history-file/history.jsonl");
    let file = fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = file
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let texts: Vec<&str> = lines
        .iter()
        .map(|line| line["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        ["hello", "/keys", "hello", "/nope"],
        "every send a line, trimmed"
    );
    for line in &lines {
        let keys: Vec<&String> = line.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["text", "at"]);
        line["at"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap();
    }
    let read: Vec<String> = (app.runtime.history().read().unwrap().into_iter())
        .map(|entry| entry.text)
        .collect();
    assert_eq!(
        read,
        ["/nope", "hello", "/keys"],
        "one per text, newest first"
    );
    let held: Vec<&str> = app
        .history
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(held, ["/nope", "hello", "/keys"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        file,
        "blank text records nothing"
    );

    let history = app.runtime.history();
    let at = app.wall_now();
    fs::write(&path, format!("{file}{{\"text\":\"torn")).unwrap();
    let entries = history.append("after the tear", at, 1000).unwrap();
    assert_eq!(entries[0].text, "after the tear", "a torn line is skipped");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("torn\n{\"text\":\"after the tear\"")
    );
    for text in ["a", "b", "a", "c"] {
        history.append(text, at, 3).unwrap();
    }
    let kept: Vec<String> = (history.read().unwrap().into_iter())
        .map(|entry| entry.text)
        .collect();
    assert_eq!(kept, ["c", "a", "b"], "the newest three kept");
    let texts: Vec<String> = (fs::read_to_string(&path).unwrap().lines())
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(texts, ["b", "a", "c"], "rewritten oldest first");
    assert_eq!(history.append("  ", at, 3).unwrap().len(), 3);
    assert_eq!(
        crate::tui::completion::entry_age(ago(&app, 0), app.wall_now()),
        "now"
    );
}

#[test]
fn up_and_down_walk_the_history_from_an_empty_composer() {
    let (mut app, _events) = start("history-walk");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "", "nothing to recall");
    send_all(&mut app, &["first", "second\nline", "third"]);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "third");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "second\nline", "an entry recalled whole");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(
        composer(&app),
        "first",
        "the oldest takes the press and stays"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(composer(&app), "third");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(composer(&app), "", "past the newest empties the composer");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!((composer(&app), app.recall.clone()), ("", None));
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(composer(&app), "second\nline");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "third", "a recall is a step");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "second\nline");
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace]);
    press(&mut app, &[KeyCode::Up]);
    type_text(&mut app, "!");
    assert_eq!(composer(&app), "third!");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "third!", "an edit ends the walk");
    assert_eq!(app.recall, None);
    replace(&mut app, "/k");
    assert!(app.dock.is_some());
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace, KeyCode::Up]);
    assert_eq!(
        composer(&app),
        "third",
        "an empty composer starts from the newest"
    );
    command(&mut app, "fourth");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(
        composer(&app),
        "fourth",
        "a send ends the walk and leads it"
    );
    to_transcript(&mut app);
    ctrl(&mut app, 'a');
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
    let entries = [
        ("an old one", 400 * 86_400),
        ("two\nlines", 3 * 86_400),
        ("hours", 7 * 3600),
        ("minutes", 180),
        ("seconds", 42),
        ("just now", 2),
    ];
    for (text, seconds) in entries {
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
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(
        fg_at(&buffer, 75, top),
        P.muted,
        "the age muted, highlighted too"
    );
    assert_eq!(buffer[(10, top)].bg, P.selected_bg);
    type_text(&mut app, "ES");
    assert_eq!(
        dock_values(&mut app),
        ["minutes", "two\nlines"],
        "a substring, any case"
    );
    press(
        &mut app,
        &[KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Down],
    );
    assert_eq!(app.dock.as_ref().unwrap().cursor, 1);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        composer(&app),
        "two\nlines",
        "enter puts the entry in the composer"
    );
    assert!(app.dock.is_none());
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "ES", "a step");
    alt_h(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        composer(&app),
        "minutes",
        "tab takes the row and keeps the dock"
    );
    assert_eq!(dock_values(&mut app), ["minutes"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none());
    assert_eq!(composer(&app), "minutes");
    ctrl(&mut app, 'a');
    type_text(&mut app, "zzz");
    alt_h(&mut app);
    assert!(app.dock.is_none(), "nothing holds the text");
    press(&mut app, &[KeyCode::Backspace; 3]);
    alt_h(&mut app);
    type_text(&mut app, "zzz");
    assert!(app.dock.is_none(), "narrowed to nothing, it closes");
    let d = |seconds: i64| crate::tui::completion::entry_age(ago(&app, seconds), app.wall_now());
    assert_eq!(
        [
            d(9),
            d(10),
            d(59),
            d(60),
            d(3599),
            d(3600),
            d(86_399),
            d(86_400),
            d(365 * 86_400)
        ],
        ["now", "10s", "59s", "1m", "59m", "1h", "23h", "1d", "1y"]
    );
}

fn serve(status: u16, body: String) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            while std::io::BufRead::read_line(&mut reader, &mut line).unwrap() > 0 && line != "\r\n"
            {
                line.clear();
            }
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = std::io::Write::write_all(&mut stream, head.as_bytes());
            let _ = std::io::Write::write_all(&mut stream, body.as_bytes());
        }
    });
    port
}

/// Reads each request's body, answering with what `answer` gives for its path.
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
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let (status, body) = answer(&path);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, head.as_bytes());
                let _ = std::io::Write::write_all(&mut stream, body.as_bytes());
            });
        }
    });
    port
}

/// A gate a provider's answers wait behind until the test opens it.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Gate {
    /// Wait until the gate is open, at most five seconds; returns whether it opened in time.
    fn pass(&self) -> bool {
        let (open, opened) = &*self.0;
        let open = open.lock().unwrap();
        let (open, _) = opened
            .wait_timeout_while(open, Duration::from_secs(5), |open| !*open)
            .unwrap();
        *open
    }

    fn open(&self) {
        let (open, opened) = &*self.0;
        *open.lock().unwrap() = true;
        opened.notify_all();
    }
}

/// Answers as `answer` does only once released, telling the test each path as it arrives.
struct Held {
    port: u16,
    gate: Gate,
    arrivals: mpsc::Receiver<String>,
    /// Whether a request was answered for want of a release: its caller waited on it.
    waited_out: Arc<std::sync::atomic::AtomicBool>,
}

impl Held {
    fn arrived(&self) -> String {
        self.arrivals
            .recv_timeout(Duration::from_secs(10))
            .expect("a request arrives")
    }

    /// Whether no request was answered for want of a release, as a waiting caller would force.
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
            // An endpoint probe's connect, which sends no request.
            return (200, String::new());
        }
        let _ = arrive.lock().unwrap().send(path.to_owned());
        if !held.pass() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        answer(path)
    });
    Held {
        port,
        gate,
        arrivals,
        waited_out,
    }
}

/// A koboldcpp answering its connection test and reporting a context window of 13312.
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

/// Via OpenRouter on the loopback `port`; the provider is code-owned, out of any config's reach.
fn loopback_models(port: u16) -> ListModels {
    Arc::new(move |runtime, listing| {
        let mut config = runtime.config();
        let provider = (config.providers.iter_mut())
            .find(|provider| provider.key == openrouter::KEY)
            .unwrap();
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

/// OpenRouter's account [`STUB_ACCOUNT`], holding a key.
fn stage_stub_account(runtime: &Runtime) {
    let credential = json!({"type": "api_key", "api_key": "stub-key"});
    (runtime.set_credential(openrouter::KEY, STUB_ACCOUNT, credential)).unwrap();
}

const STUB_ACCOUNT: &str = "Stub";

/// On the model, through the account [`STUB_ACCOUNT`].
fn on_openrouter(app: &mut App, model: &str) {
    let id = shown_chat(app).id.clone();
    stage_stub_account(&app.runtime);
    let connection = json!({"model": model, "account": STUB_ACCOUNT});
    let connection = connection.as_object().unwrap().clone();
    let patch = settings_patch!(
        connection_provider: Some(Some(openrouter::KEY)),
        connection_overrides: connection,
    );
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
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(
        fg_at(&buffer, 17, top + 1),
        P.muted,
        "the id muted off the highlight"
    );
    assert_eq!(fg_at(&buffer, 70, top), P.muted, "the context muted on it");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "", "tab takes no model");
    type_text(&mut app, "AUTO");
    assert_eq!(
        dock_values(&mut app),
        ["openrouter/auto"],
        "by name or id, any case"
    );
    ctrl(&mut app, 'a');
    type_text(&mut app, "model-");
    assert_eq!(dock_values(&mut app), ["test/model-1", "test/model-3"]);
    type_text(&mut app, "x");
    assert_eq!(
        dock_rows(&mut app),
        ["  no model matches"],
        "up with no row"
    );
    press(&mut app, &[KeyCode::Backspace, KeyCode::Down]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.dock.is_none());
    assert_eq!(composer(&app), "", "enter empties the composer");
    let chat = shown_chat(&app);
    assert_eq!(chat.status.model.as_deref(), Some("test/model-3"));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "model-", "the emptying a step");

    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace]);
    command(&mut app, "/model");
    assert_eq!(dock_values(&mut app).len(), 3, "a bare /model opens it too");
    press(&mut app, &[KeyCode::Down]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none(), "esc closes it");
    assert_eq!(
        shown_chat(&app).status.model.as_deref(),
        Some("test/model-3")
    );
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
    assert_eq!(
        shown_chat(&app).status.model.as_deref(),
        Some("test/model-1")
    );
    assert_eq!(
        app.history[0].text, "/model",
        "the command is recorded; the chord is not"
    );
}

#[test]
fn the_model_picker_is_refused() {
    let (mut app, _events) = start("model-picker-refusals");
    ctrl(&mut app, 'p');
    assert_eq!(notice(&mut app).as_deref(), Some(NO_CHAT));
    for text in ["/model", "/model test/model-1"] {
        command(&mut app, text);
        assert_eq!(notice(&mut app).as_deref(), Some(NO_CHAT));
    }
    let id = new_chat(&mut app);
    ctrl(&mut app, 'p');
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first.")
    );
    let local = settings_patch!(connection_preset: Some(Some("Local".to_owned())));
    app.runtime.update_chat_settings(&id, &local).unwrap();
    command(&mut app, "/model");
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Model picker is not available for provider \"KoboldCPP\".")
    );
    on_openrouter(&mut app, "test/model-1");
    app.list_models = loopback_models(serve(500, String::new()));
    ctrl(&mut app, 'p');
    assert_eq!(failure(&mut app).as_deref(), Some("Model listing failed."));
    assert!(app.dock.is_none());
}

#[test]
fn a_model_named_after_model_is_set_outright() {
    let (mut app, _events) = start("model-command");
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-1");
    command(&mut app, "/model some/unlisted-model");
    assert!(app.dock.is_none());
    assert_eq!(composer(&app), "");
    let chat = shown_chat(&app);
    assert_eq!(chat.status.model.as_deref(), Some("some/unlisted-model"));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        row(&buffer, 23),
        "User / Assistant · openrouter/some/unlisted-model"
    );
    command(&mut app, "/model two words");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /model <id>"));
    assert_eq!(
        shown_chat(&app).status.model.as_deref(),
        Some("some/unlisted-model")
    );
}

// The turn tree.

fn tree(app: &mut App) -> &mut Tree {
    match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => tree,
        _ => panic!("the turn tree is open"),
    }
}

/// Rows up to the last drawn, as drawn at 120 by 30.
fn tree_box(app: &mut App) -> (String, Vec<String>) {
    let (title, mut rows) = box_at(app, 120, 30);
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    (title, rows)
}

fn leaf(app: &App) -> Option<String> {
    let id = &shown_chat(app).id;
    app.runtime.tree_view(id).unwrap().leaf
}

/// Q&A, a second question with two answers (older branch left), then another Q&A; ids in order.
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

const TREE_ROWS: [&str; 6] = [
    "  • chat",
    "  ▶ user: first question",
    "  ├─ • user: second question",
    "  │  ├─ • assistant: second answer",
    "  │  • assistant: second answer again",
    "❯ ▶ user: other question",
];

#[test]
fn the_tree_draws_its_rows_folds_and_depth_over_a_forked_chat() {
    let (mut app, _events) = start("tree-rows");
    forked_chat(&mut app);
    command(&mut app, "/tree");
    let (title, rows) = tree_box(&mut app);
    assert_eq!(title, "turn tree — all — enter: switch, → open, esc: close");
    assert_eq!(
        rows, TREE_ROWS,
        "the keeper on the leaf's path, the older branches stepped in first"
    );
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = box_areas(buffer.area);
    let (x, y) = (window.x, window.y);
    assert_eq!(fg_at(&buffer, x + 2, y + 1), P.user, "the glyph");
    assert_eq!(fg_at(&buffer, x + 4, y + 1), P.user, "the role");
    assert_eq!(fg_at(&buffer, x + 9, y + 1), P.text, "the content");
    assert_eq!(fg_at(&buffer, x + 2, y + 2), P.muted, "the prefix");
    assert_eq!(fg_at(&buffer, x + 8, y + 3), P.assistant);
    assert_eq!(fg_at(&buffer, x + 2, y), P.muted, "the root");
    assert_eq!(fg_at(&buffer, x, y + 5), P.accent, "the marker");
    assert_eq!(buffer[(x + 30, y + 5)].bg, P.selected_bg, "the band");
    assert_eq!(buffer[(x + 30, y + 4)].bg, P.base);

    press(&mut app, &[KeyCode::Right]);
    let (_, rows) = tree_box(&mut app);
    assert_eq!(
        rows[5..],
        ["❯ ▼ user: other question", "  • assistant: other answer"],
        "an opened turn in its own column"
    );

    let (_, rows) = {
        press(&mut app, &[KeyCode::Esc]);
        let chat = shown_chat(&app).id.clone();
        let long = app.runtime.create_chat(None);
        for n in 0..3 {
            add_user_turn(&app, &long, &format!("question {n}"));
            add_model_turn(&app, &long, &format!("answer {n}"), "");
        }
        app.perform(Action::OpenChat(long));
        command(&mut app, "/tree");
        let drawn = tree_box(&mut app);
        app.perform(Action::OpenChat(chat));
        drawn
    };
    assert_eq!(
        rows,
        [
            "  • chat",
            "  ▶ user: question 0",
            "  ▶ user: question 1",
            "❯ ▶ user: question 2",
        ],
        "a chat that never branched: one column, a row a question"
    );
}

#[test]
fn every_key_of_the_tree_moves_folds_narrows_and_acts() {
    let (mut app, _events) = start("tree-keys");
    forked_chat(&mut app);
    command(&mut app, "/tree");
    assert_eq!(
        tree(&mut app).cursor,
        5,
        "the highlight opens on the leaf's turn"
    );
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(tree(&mut app).cursor, 4);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(tree(&mut app).cursor, 5, "down stops at the last row");
    press(&mut app, &[KeyCode::Home]);
    assert_eq!(tree(&mut app).cursor, 0);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(tree(&mut app).cursor, 0, "up stops at the first");
    press(&mut app, &[KeyCode::End]);
    assert_eq!(tree(&mut app).cursor, 5);

    // Right opens a folded turn, left folds it back from any of its rows.
    press(&mut app, &[KeyCode::Right, KeyCode::Down]);
    assert_eq!(tree(&mut app).cursor, 6);
    press(&mut app, &[KeyCode::Left]);
    let (_, rows) = tree_box(&mut app);
    assert_eq!(
        rows, TREE_ROWS,
        "left folds the turn and takes the highlight to its first row"
    );
    // Left folds a branch away, right unfolds it.
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Up]);
    assert_eq!(tree(&mut app).cursor, 2);
    press(&mut app, &[KeyCode::Left]);
    let (_, rows) = tree_box(&mut app);
    assert_eq!(
        rows,
        [
            "  • chat",
            "  ▶ user: first question",
            "❯ ├─ • user: second question",
            "  ▶ user: other question",
        ]
    );
    press(&mut app, &[KeyCode::Left]);
    assert_eq!(
        tree_box(&mut app).1.len(),
        4,
        "a row with nothing below it folds nothing"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(tree_box(&mut app).1.len(), 6);
    press(&mut app, &[KeyCode::Up, KeyCode::Left]);
    assert_eq!(
        tree_box(&mut app).1,
        ["  • chat", "❯ ▶ user: first question"],
        "left on a folded turn folds away what hangs below it"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1.len(),
        6,
        "right gives the branch back first"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[1..3],
        ["❯ ▼ user: first question", "  • assistant: first answer"],
        "then opens the turn"
    );
    press(&mut app, &[KeyCode::Left]);

    // Tab cycles the views.
    press(&mut app, &[KeyCode::Tab]);
    let (title, rows) = tree_box(&mut app);
    assert_eq!(
        title,
        "turn tree — assistant-only — enter: switch, → open, esc: close"
    );
    assert_eq!(
        rows[0], "❯ ▶ user: first question",
        "the root is no assistant row"
    );
    assert_eq!(rows.len(), 5);
    press(&mut app, &[KeyCode::Tab]);
    let (title, rows) = tree_box(&mut app);
    assert!(title.starts_with("turn tree — labels-only"), "{title}");
    assert_eq!(rows, ["  (no rows in this view — tab shows the next one)"]);
    press(&mut app, &[KeyCode::Tab]);
    assert!(tree_box(&mut app).0.starts_with("turn tree — all"));

    // Typing narrows by content, a turn holding a match opening on it; backspace widens.
    press(&mut app, &[KeyCode::End]);
    type_text(&mut app, "AGAIN");
    let (title, rows) = tree_box(&mut app);
    assert_eq!(
        title,
        "turn tree — all — search: AGAIN — enter: switch, esc: clear"
    );
    assert_eq!(
        rows,
        [
            "  • chat",
            "❯ ▶ user: first question",
            "  ▼ user: second question",
            "  • assistant: second answer again",
        ],
        "the match with the rows above it; the highlight's row gone, the first row under the root"
    );
    for _ in 0.."AGAIN".len() {
        press(&mut app, &[KeyCode::Backspace]);
    }
    let (_, rows) = tree_box(&mut app);
    assert_eq!(rows[1], "❯ ▶ user: first question", "the highlight kept");
    assert_eq!(rows.len(), 6);
    type_text(&mut app, "zzz");
    assert_eq!(
        tree_box(&mut app).1,
        ["  (nothing here says \"zzz\" — esc clears it)"]
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree(&mut app).search, "", "esc clears the search");
    assert_eq!(tree_box(&mut app).1.len(), 6);

    // Ctrl-L labels the row, and the label is searched.
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "x");
    assert_eq!(
        tree_box(&mut app).0,
        "turn tree — label: x — enter: save, esc: cancel"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(tree(&mut app).label.is_none(), "esc cancels");
    assert!(!app.boxes.is_empty());
    ctrl(&mut app, 'l');
    type_text(&mut app, "  keep ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[5], "❯ ▶ [keep] user: other question");
    type_text(&mut app, "kee");
    assert_eq!(
        tree_box(&mut app).1,
        [
            "  • chat",
            "  ▶ user: first question",
            "❯ • [keep] user: other question"
        ],
        "the label is searched"
    );
    press(&mut app, &[KeyCode::Esc]);

    // PageUp and PageDown drag the highlight.
    let long = app.runtime.create_chat(None);
    for n in 0..40 {
        add_model_turn(&app, &long, &format!("answer {n}"), "");
    }
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::OpenChat(long));
    command(&mut app, "/tree");
    let visible = usize::from(box_areas(ratatui::layout::Rect::new(0, 0, 80, 24)).2.height);
    draw(&mut app, 80, 24);
    assert_eq!(tree(&mut app).cursor, 40);
    press(&mut app, &[KeyCode::PageUp]);
    assert_eq!(tree(&mut app).offset, 41 - 2 * visible);
    assert_eq!(
        tree(&mut app).cursor,
        40 - visible,
        "dragged to the window's last row"
    );
    press(&mut app, &[KeyCode::PageDown]);
    assert_eq!(tree(&mut app).cursor, 41 - visible, "dragged to its first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "esc with nothing typed closes");

    // Enter switches, Ctrl-F forks: both closing the box.
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))));
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    assert_eq!(leaf(&app), None, "the root row switches to the chat itself");
    assert!(transcript(&app).is_empty());
}

#[test]
fn a_switch_from_the_tree_shows_the_path_it_leaves() {
    let (mut app, _events) = start("tree-switch");
    let (id, turns) = forked_chat(&mut app);
    assert_eq!(
        transcript(&app),
        [
            "first question",
            "first answer",
            "other question",
            "other answer"
        ]
    );
    mark(&mut app, 0);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes the box");
    assert_eq!(leaf(&app).as_ref(), Some(&turns[3]));
    assert_eq!(
        transcript(&app),
        [
            "first question",
            "first answer",
            "second question",
            "second answer"
        ],
        "the transcript re-read from the path"
    );
    let chat = shown_chat(&app);
    assert_eq!(chat.mark, None, "the mark back on the newest");
    assert!(app.transcript.pinned);
    command(&mut app, "/tree");
    assert_eq!(
        tree_box(&mut app).1,
        [
            "  • chat",
            "  ▶ user: first question",
            "  ├─ ▶ user: other question",
            "  • user: second question",
            "  ├─ • assistant: second answer again",
            "❯ • assistant: second answer",
        ],
        "the keepers follow the new leaf, which the highlight opens on"
    );
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(
        leaf(&app).as_ref(),
        Some(&turns[1]),
        "a folded turn switches to its end"
    );
    assert_eq!(transcript(&app), ["first question", "first answer"]);
    assert_eq!(
        app.runtime.chat_view(&id).unwrap().turns.len(),
        2,
        "the runtime holds the same path"
    );

    // A switch mid-generation stops it; its outcome redraws the path instead of adding its turn.
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    assert_eq!(leaf(&app).as_ref(), Some(&turns[6]));
    assert!(shown_chat(&app).live.as_ref().unwrap().switched);
    let stray = app.runtime.turn_view(&id, &turns[3]).unwrap();
    app.handle_event(turn_event!(Stopped, &id, stray));
    assert!(shown_chat(&app).live.is_none());
    assert_eq!(
        transcript(&app),
        [
            "first question",
            "first answer",
            "other question",
            "other answer"
        ]
    );
}

#[test]
fn a_label_saved_in_the_title_row_is_shown_and_kept() {
    let (mut app, _events) = start("tree-label");
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'l');
    assert!(
        tree(&mut app).label.is_none(),
        "the root has no turn to label"
    );
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'l');
    assert_eq!(
        tree_box(&mut app).0,
        "turn tree — label:  — enter: save, esc: cancel"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        tree(&mut app).label.is_none(),
        "an empty label saves nothing"
    );
    ctrl(&mut app, 'l');
    type_text(&mut app, "startx");
    press(&mut app, &[KeyCode::Backspace]);
    chord(&mut app, KeyCode::Char('Q'), KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯ ▶ [startQ] user: first question");
    let view = app.runtime.tree_view(&id).unwrap();
    assert_eq!(
        view.turns[0].id, turns[0],
        "a folded turn is labeled on its first row"
    );
    assert_eq!(view.turns[0].label.as_deref(), Some("startQ"));
    ctrl(&mut app, 'l');
    type_text(&mut app, &"x".repeat(81));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Label is 81 characters; at most 80 are allowed."),
        "a refusal on the status row, under the box"
    );
    assert_eq!(tree_box(&mut app).1[1], "❯ ▶ [startQ] user: first question");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(
        tree_box(&mut app).1,
        ["  • chat", "❯ • [startQ] user: first question"],
        "labels-only"
    );
}

#[test]
fn a_fork_from_the_tree_opens_the_copy_and_is_refused_on_the_root() {
    let (mut app, _events) = start("tree-fork");
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'f');
    assert!(
        matches!(app.boxes.last(), Some(Surface::Tree(_))),
        "the box stays open"
    );
    assert_eq!(tree(&mut app).cursor, 0, "on the root row");
    assert_eq!(shown_chat(&app).id, id, "nothing forked");
    assert_eq!(take_report(&mut app), None);
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'f');
    assert!(app.boxes.is_empty(), "a fork closes the box");
    let fork = shown_chat(&app).id.clone();
    assert_ne!(fork, id);
    assert_eq!(
        transcript(&app),
        ["first question", "first answer"],
        "the copy, down to the folded turn's end"
    );
    assert_eq!(leaf(&app).as_ref(), Some(&turns[1]));
    assert_eq!(app.parked.len(), 1, "the original left open");
    assert_eq!(app.parked[0].0.id, id);
    assert_eq!(
        app.runtime.tree_view(&id).unwrap().leaf.as_ref(),
        Some(&turns[6]),
        "the original as it was"
    );
}

#[test]
fn the_tree_opens_by_command_and_esc_and_closes_by_esc_and_switch() {
    let (mut app, _events) = start("tree-ways");
    command(&mut app, "/tree");
    assert_eq!(notice(&mut app).as_deref(), Some(NO_CHAT));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "no chat, no tree");
    forked_chat(&mut app);
    command(&mut app, "/tree now");
    assert_eq!(notice(&mut app).as_deref(), Some("usage: /tree"));
    type_text(&mut app, "draft");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "not with text in the composer");
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace, KeyCode::Esc]);
    assert!(
        matches!(app.boxes.last(), Some(Surface::Tree(_))),
        "esc on an empty composer"
    );

    // Opening resets the view, the search, and the folds, and finds the leaf again.
    press(&mut app, &[KeyCode::Tab, KeyCode::Home, KeyCode::Right]);
    type_text(&mut app, "q");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.boxes.is_empty(), "the first esc clears the search");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "the second closes");
    command(&mut app, "/tree");
    let tree = tree(&mut app);
    assert_eq!((tree.view.name(), tree.search.as_str()), ("all", ""));
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes");
}

// Markdown rendering.

fn reply_chat(app: &mut App, content: &str) -> String {
    let id = app.runtime.create_chat(None);
    add_model_turn(app, &id, content, "");
    app.perform(Action::OpenChat(id.clone()));
    id
}

/// Less the card's header, its footer, and the blank after it.
fn rendered(app: &App) -> Vec<String> {
    let rows = app.transcript_rows().rows;
    let texts: Vec<String> = (rows.iter())
        .map(|row| super::transcript::line_text(&row.line))
        .collect();
    texts[1..texts.len() - 2].to_vec()
}

/// The spans of the first row saying `text`, the card's indent left out, each with its style.
fn spans_of(app: &App, text: &str) -> Vec<(String, Style)> {
    let rows = app.transcript_rows().rows;
    let row = (rows.iter())
        .find(|row| super::transcript::line_text(&row.line).contains(text))
        .unwrap_or_else(|| panic!("no row says {text:?}"));
    (row.line.spans[1..].iter())
        .map(|span| (span.content.to_string(), span.style))
        .collect()
}

/// The style of the first span saying `text` exactly.
fn style_of(app: &App, text: &str) -> Style {
    let rows = app.transcript_rows().rows;
    (rows.iter().flat_map(|row| row.line.spans.iter()))
        .find(|span| span.content == text)
        .unwrap_or_else(|| panic!("no span says {text:?}"))
        .style
}

/// How many blocks the transcript turns into lines while `f` runs.
fn blocks_rendered(f: impl FnOnce()) -> usize {
    let before = super::markdown::RENDERED_BLOCKS.with(Cell::get);
    f();
    super::markdown::RENDERED_BLOCKS.with(Cell::get) - before
}

fn italic() -> Style {
    Style::new().add_modifier(Modifier::ITALIC)
}

/// An action: italic and dimmed.
fn action() -> Style {
    Style::new().add_modifier(Modifier::ITALIC | Modifier::DIM)
}

/// Dialogue: the accent.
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
    let rule = format!("  {}", "─".repeat(app.text_width() - 2));
    let fence = format!("   plain  code{}", " ".repeat(app.text_width() - 14));
    assert_eq!(
        rendered(&app),
        [
            "  # Title",
            "  ",
            "  ## Sub",
            "  ",
            "  Some em, strong, gone, and code.",
            "  Next line.",
            "  ",
            &fence,
            "  ",
            "  │ quoted",
            "  │ more",
            "  ",
            "  • one",
            "  • two",
            "    ◦ nested",
            "  ",
            "  1. first",
            "  2. second",
            "  ",
            "  [ ] todo",
            "  [✓] done",
            "  ",
            &rule,
            "  ",
            "  A link (https://example.com), alt (https://img.png), and <b>html</b>.",
            "  ",
            "  a         │ bb",
            "  ──────────┼───",
            "  1         │  2",
            "  long cell │  x",
        ]
    );
    let muted = Style::new().fg(P.muted);
    assert_eq!(style_of(&app, "# "), muted, "a heading's marks");
    assert_eq!(
        style_of(&app, "Title"),
        Style::new().add_modifier(Modifier::BOLD)
    );
    assert_eq!(style_of(&app, "em"), italic());
    assert_eq!(
        style_of(&app, "strong"),
        Style::new().add_modifier(Modifier::BOLD)
    );
    assert_eq!(
        style_of(&app, "gone"),
        Style::new().add_modifier(Modifier::CROSSED_OUT)
    );
    assert_eq!(style_of(&app, "code"), Style::new().fg(P.success));
    assert_eq!(
        style_of(&app, "plain  code"),
        Style::new().bg(P.selected_bg),
        "a fence with no language is plain on the selectedBg"
    );
    assert_eq!(style_of(&app, "│ "), muted, "a quote's bar");
    assert_eq!(style_of(&app, "quoted"), Style::new().fg(P.dim));
    assert_eq!(style_of(&app, "• "), muted);
    assert_eq!(style_of(&app, "◦ "), muted);
    assert_eq!(style_of(&app, "1. "), muted);
    assert_eq!(style_of(&app, "[ ] "), muted);
    assert_eq!(style_of(&app, "✓"), Style::new().fg(P.accent));
    assert_eq!(style_of(&app, &rule[2..]), Style::new().fg(P.border));
    let link = Style::new().fg(P.user).add_modifier(Modifier::UNDERLINED);
    assert_eq!(style_of(&app, "link"), link);
    assert_eq!(style_of(&app, " (https://example.com)"), muted);
    assert_eq!(style_of(&app, "alt"), link, "an image is its link");
    assert_eq!(
        style_of(&app, "a"),
        Style::new().add_modifier(Modifier::BOLD),
        "a header cell"
    );
    assert_eq!(style_of(&app, " │ "), Style::new().fg(P.border));
}

#[test]
fn a_fence_is_highlighted_on_its_theme_s_background_or_else_plain() {
    let (mut app, _events) = start("markdown-fences");
    let theme = Color::Rgb(0x2b, 0x30, 0x3b);
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```");
    let spans = spans_of(&app, "fn main");
    assert_eq!(spans[0], (" ".to_owned(), Style::new().bg(theme)));
    assert!(
        (spans[1..spans.len() - 1].iter())
            .all(|(_, style)| style.bg == Some(theme) && style.fg.is_some()),
        "{spans:?}"
    );
    let keyword = &spans[1];
    assert_eq!(keyword.0, "fn");
    assert_ne!(keyword.1.fg, spans[3].1.fg, "fn and main are told apart");
    let pad = spans.last().unwrap();
    assert!(
        pad.0.trim().is_empty() && pad.1.bg == Some(theme),
        "painted to the width"
    );
    let quote = spans_of(&app, "\"hi\"");
    assert!(
        quote.iter().all(|(_, style)| style.fg != Some(P.accent)),
        "dialogue is left alone in code: {quote:?}"
    );
    assert_eq!(
        rendered(&app)[1],
        "       \"hi\";".to_owned() + &" ".repeat(app.text_width() - 12)
    );

    app.ui.highlight_code_syntax = false;
    let plain = Style::new().bg(P.selected_bg);
    assert_eq!(
        spans_of(&app, "fn main")[1],
        ("fn main() {".to_owned(), plain)
    );

    app.ui.highlight_code_syntax = true;
    reply_chat(&mut app, "```nosuchlanguage\nfn main() {}\n```");
    assert_eq!(
        spans_of(&app, "fn main")[1],
        ("fn main() {}".to_owned(), plain)
    );
}

#[test]
fn a_streamed_reply_parses_only_its_pending_block_as_deltas_arrive() {
    let (mut app, events) = start("markdown-streaming");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    // The live card has no footer: its rows but its header.
    let streamed = |app: &App| -> Vec<String> {
        (app.transcript_rows().rows.iter().skip(1))
            .map(|row| super::transcript::line_text(&row.line))
            .collect()
    };
    let send = |text: &str| {
        events.send(delta(&chat_id, "t", text)).unwrap();
    };
    send("# Head\n\nFirst paragraph.\n\n```rust\nfn main");
    app.drain_events();
    let first = blocks_rendered(|| {
        app.transcript_rows();
    });
    assert_eq!(
        first, 3,
        "the heading, the paragraph, and the pending fence"
    );
    let before = streamed(&app);
    assert_eq!(&before[..4], ["  # Head", "  ", "  First paragraph.", "  "]);
    let fence = spans_of(&app, "fn main");
    assert_eq!(
        fence[1].0, "fn",
        "the open fence is terminated and highlighted"
    );
    assert_eq!(
        blocks_rendered(|| {
            app.transcript_rows();
        }),
        0,
        "nothing new, nothing parsed"
    );
    for text in ["() {", "\n    body();", "\n}"] {
        send(text);
        app.drain_events();
        let parsed = blocks_rendered(|| {
            app.transcript_rows();
        });
        assert_eq!(parsed, 1, "only the pending fence after {text:?}");
        assert_eq!(
            streamed(&app)[..4],
            before[..4],
            "the committed blocks unchanged"
        );
    }
    assert_eq!(
        (streamed(&app).iter())
            .filter(|row| row.contains("fn main() {") || row.contains("body();"))
            .count(),
        2
    );
}

#[test]
fn with_markdown_off_paragraphs_split_on_blank_lines() {
    let (mut app, _events) = start("markdown-plain");
    app.ui.render_markdown = false;
    app.ui.highlight_dialogue = false;
    reply_chat(
        &mut app,
        "# Not *a* heading\nsecond line\n\n\n\n[x](y)\r\n\r\n  indented",
    );
    assert_eq!(
        rendered(&app),
        [
            "  # Not *a* heading",
            "  second line",
            "  ",
            "  [x](y)",
            "  ",
            "    indented",
        ]
    );
}

#[test]
fn dialogue_is_highlighted_as_the_parser_reads_it() {
    let (mut app, _events) = start("markdown-dialogue");
    let plain = Style::new();
    let s = |text: &str, style: Style| (text.to_owned(), style);
    reply_chat(&mut app, "\"Hi,\" she said.");
    assert_eq!(
        spans_of(&app, "she said"),
        [
            s("\"", dialogue()),
            s("Hi,", dialogue()),
            s("\"", dialogue()),
            s(" she said.", plain)
        ]
    );
    reply_chat(&mut app, "He said \"hi and left.");
    assert_eq!(
        spans_of(&app, "left"),
        [s("He said \"hi and left.", plain)],
        "no closer"
    );
    reply_chat(&mut app, "\u{201c}Hi\" x \u{201d} done");
    assert_eq!(
        spans_of(&app, "done"),
        [
            s("\u{201c}", dialogue()),
            s("Hi", dialogue()),
            s("\"", dialogue()),
            s(" x \u{201d} done", plain),
        ],
        "a quote opens only before its own closer, and any quote closes dialogue"
    );
    reply_chat(&mut app, "\"Look *here* now\" and _waves_ at _\"you\"_.");
    assert_eq!(
        spans_of(&app, "waves"),
        [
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
        "markdown's emphasis: in dialogue, an action, and quoted"
    );
    reply_chat(&mut app, "- \"Item,\" she said.\n\n> *sighs* \"Quote.\"");
    assert_eq!(
        spans_of(&app, "Item")[2],
        s("Item,", dialogue()),
        "a list item"
    );
    let quote = Style::new().fg(P.dim);
    assert_eq!(
        spans_of(&app, "sighs")[1..],
        [
            s("sighs", quote.patch(action())),
            s(" ", quote),
            s("\"", quote.patch(dialogue())),
            s("Quote.", quote.patch(dialogue())),
            s("\"", quote.patch(dialogue())),
        ],
        "a block quote"
    );
    reply_chat(&mut app, "```\n\"code\" *stars*\n```");
    assert_eq!(
        spans_of(&app, "code")[1],
        s("\"code\" *stars*", Style::new().bg(P.selected_bg)),
        "a fence is left alone"
    );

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
    assert_eq!(
        spans_of(&app, "two"),
        [s("One \"two", plain)],
        "each paragraph on its own"
    );
}

#[test]
fn a_rendering_is_cached_until_its_text_or_a_flag_changes() {
    let (mut app, _events) = start("markdown-cache");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "One.\n\nTwo.", "*Thinks.*");
    app.perform(Action::OpenChat(id));
    shown_chat_mut(&mut app).open = Some(true);
    assert_eq!(blocks_rendered(|| draw_default(&mut app)), 3);
    assert_shows(&mut app, "    Thinks.");
    assert_eq!(blocks_rendered(|| draw_default(&mut app)), 0, "cached");
    app.ui.highlight_dialogue = false;
    assert_eq!(
        blocks_rendered(|| draw_default(&mut app)),
        3,
        "a flag changed"
    );
    assert_eq!(blocks_rendered(|| draw_default(&mut app)), 0);
    let message = shown_chat(&app).turns()[0].message.clone().unwrap();
    app.perform(Action::EditMessage(
        message.id.clone(),
        "One.\n\nThree.".to_owned(),
    ));
    assert_eq!(
        blocks_rendered(|| draw_default(&mut app)),
        2,
        "the content changed"
    );
    assert_eq!(blocks_rendered(|| draw_default(&mut app)), 0);
    app.perform(Action::EditReasoning(message.id, "Thinks more.".to_owned()));
    assert_eq!(
        blocks_rendered(|| draw_default(&mut app)),
        1,
        "the reasoning changed"
    );
    assert_shows(&mut app, "    Thinks more.");
}

fn draw_default(app: &mut App) {
    draw(app, 80, 24);
}

#[test]
fn an_appearance_change_renders_the_transcript_again() {
    let (mut app, _events) = start("markdown-appearance");
    reply_chat(&mut app, "A [link](https://example.com).");
    assert_shows(&mut app, "  A link (https://example.com).");
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Render markdown", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(!app.runtime.config().ui.render_markdown);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    assert_shows(&mut app, "  A [link](https://example.com).");
}

#[test]
fn a_drag_over_rendered_rows_copies_the_markdown_as_it_was_said() {
    let (mut app, _events) = start("markdown-selection");
    let said = "**Bold** start of a line that wraps across rows at forty columns.\n\n\
                - An item.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n\nThe end.";
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    assert_eq!(
        row(&buffer, at("Bold")),
        "    Bold start of a line that wraps"
    );
    assert_eq!(row(&buffer, at("An item")), "    • An item.");
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(
        drag_select(&mut app, (2, at("Bold")), (39, at("The end"))),
        said,
        "from before the first row's text to past the last's, marks, bullet, table, and rule \
         and all"
    );
    assert_eq!(
        drag_select(&mut app, (5, at("Bold")), (9, at("Bold"))),
        "old** s",
        "a drag inside a line copies the markdown between the two characters"
    );
    assert_eq!(
        drag_select(&mut app, (4, at("Bold")), (7, at("Bold"))),
        "Bold"
    );
    let across = row(&buffer, at("across")).find("across").unwrap() as u16;
    assert_eq!(
        drag_select(&mut app, (across, at("across")), (6, at("An item"))),
        &said[from("across")..from("- An") + 3],
        "across rows, from the first character's byte to the last's"
    );
    assert_eq!(
        drag_select(&mut app, (4, at("─┼─")), (8, at("─┼─"))),
        "",
        "a table's border has no text of its own"
    );
    assert_eq!(
        drag_select(&mut app, (4, at("a │ b")), (4, at("1 │ 2"))),
        &said[from("a |")..from("1 |") + 1],
        "the border keeps the selection whole"
    );
}

#[test]
fn crlf_text_with_non_ascii_renders_and_copies_the_span_it_was_said_in() {
    let (mut app, events) = start("markdown-crlf");
    let said = "# Café ☕\r\n\r\nNaïve **bôld** téxt\r\nsécond line\r\n\r\n- ítem\r\n\r\n\
                ```\r\ncödé\r\n```\r\n\r\nÉnd.";
    reply_chat(&mut app, said);
    let fence = format!("   cödé{}", " ".repeat(app.text_width() - 7));
    assert_eq!(
        rendered(&app),
        [
            "  # Café ☕",
            "  ",
            "  Naïve bôld téxt",
            "  sécond line",
            "  ",
            "  • ítem",
            "  ",
            &fence,
            "  ",
            "  Énd.",
        ]
    );
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(
        drag_select(&mut app, (2, at("Café")), (39, at("Énd"))),
        said
    );
    assert_eq!(
        drag_select(&mut app, (6, at("Naïve")), (11, at("Naïve"))),
        &said[from("ïve")..from("bôld") + "bô".len()]
    );
    assert_eq!(
        drag_select(&mut app, (8, at("Naïve")), (6, at("sécond"))),
        &said[from("e **")..from("sécond") + "séc".len()],
        "across a line ending said as \\r\\n"
    );
    assert_eq!(
        drag_select(&mut app, (6, at("cödé")), (7, at("cödé"))),
        "öd"
    );

    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["Ünï **cödé** one\r", "\ntwo é\r", "\r", "\nthree"] {
        events.send(delta(&chat_id, "t", text)).unwrap();
        app.drain_events();
        app.transcript_rows();
    }
    let rows: Vec<String> = (app.transcript_rows().rows.iter().skip(1))
        .map(|row| super::transcript::line_text(&row.line))
        .collect();
    assert_eq!(rows, ["  Ünï cödé one", "  two é", "  ", "  three"]);
}

/// What a model message on a card holds, for the card's preferences to show or hide.
#[derive(Clone, Copy, Default)]
struct Figures {
    content_tokens: Option<u64>,
    completion_tokens: u64,
    reasoning_tokens: u64,
    content_duration: f64,
    reasoning_duration: f64,
    /// Seconds after it was queued that its reply was received.
    received: Option<f64>,
}

fn queued() -> ashyo::chat::Timestamp {
    ashyo::chat::Timestamp("2026-03-04T09:05:07Z".parse().unwrap())
}

/// From `koboldcpp - m`, queued at [`queued`], holding `figures`.
fn add_figured_turn(app: &App, id: &str, content: &str, reasoning: &str, figures: Figures) {
    add_turn(app, id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = content.to_owned();
        message.reasoning = reasoning.to_owned();
        message.provider = Some("koboldcpp".to_owned());
        message.model = Some("m".to_owned());
        message.time_created = queued();
        message.content_tokens = figures.content_tokens;
        message.completion_tokens = figures.completion_tokens;
        message.reasoning_tokens = figures.reasoning_tokens;
        message.content_duration = figures.content_duration;
        message.reasoning_duration = figures.reasoning_duration;
        message.reply_received_time = figures.received.map(|seconds| {
            let at = queued().0 + jiff::SignedDuration::from_secs_f64(seconds);
            ashyo::chat::Timestamp(at)
        });
        Message::Model(message)
    });
}

fn figured_chat(app: &mut App, figures: Figures) -> String {
    let id = app.runtime.create_chat(None);
    add_figured_turn(app, &id, "Answer.", "", figures);
    app.perform(Action::OpenChat(id.clone()));
    id
}

fn card_rows(app: &App) -> Vec<String> {
    (app.transcript_rows().rows.iter())
        .map(|row| super::transcript::line_text(&row.line))
        .collect()
}

fn header(app: &App) -> String {
    card_rows(app)[0].clone()
}

fn participant_and_time(app: &App) -> (String, String) {
    let message = shown_chat(app).view.turns[0].message.clone();
    let message = message.unwrap();
    (
        message.participant,
        super::format::time(message.time_created),
    )
}

/// `timestamp` as the timing lines write it, from its fields in the system's time zone.
fn timing_stamp(timestamp: ashyo::chat::Timestamp) -> String {
    let zoned = timestamp.0.to_zoned(jiff::tz::TimeZone::system());
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {}, {}, {}:{:02}:{:02}",
        months[zoned.month() as usize - 1],
        zoned.day(),
        zoned.year(),
        zoned.hour(),
        zoned.minute(),
        zoned.second()
    )
}

#[test]
fn each_card_switch_hides_and_shows_its_element() {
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
    assert_eq!(
        header(&app),
        format!("#1 {name} · {time} · koboldcpp - m"),
        "defaults: indices and timestamps on, the count and the duration off"
    );
    app.ui.show_message_token_count = true;
    assert_eq!(
        header(&app),
        format!("#1 {name} · {time} · koboldcpp - m · 15t")
    );
    app.ui.show_message_duration = true;
    assert_eq!(
        header(&app),
        format!("#1 {name} · {time} · koboldcpp - m · 15t · 1.75s")
    );
    app.ui.show_message_indices = false;
    assert_eq!(
        header(&app),
        format!("{name} · {time} · koboldcpp - m · 15t · 1.75s")
    );
    app.ui.show_message_timestamps = false;
    assert_eq!(
        header(&app),
        format!("{name} · koboldcpp - m · 15t · 1.75s")
    );
    app.ui.show_message_token_count = false;
    assert_eq!(header(&app), format!("{name} · koboldcpp - m · 1.75s"));
    app.ui.show_message_duration = false;
    assert_eq!(header(&app), format!("{name} · koboldcpp - m"));
    app.ui.show_message_duration = true;
    let chat = shown_chat_mut(&mut app);
    let model = chat.view.turns[0].message.as_mut().unwrap().model.as_mut();
    let model = model.unwrap();
    (model.content_duration, model.reasoning_duration) = (0.0, -1.0);
    assert_eq!(
        header(&app),
        format!("{name} · koboldcpp - m"),
        "no duration above zero, none shown"
    );
}

#[test]
fn the_token_count_picks_the_content_tokens_else_the_completion_tokens() {
    let (mut app, _events) = start("card-count");
    app.ui.show_message_indices = false;
    app.ui.show_message_timestamps = false;
    app.ui.show_message_token_count = true;
    let count = |app: &mut App, figures: Figures| {
        figured_chat(app, figures);
        let name = participant_and_time(app).0;
        let header = header(app);
        header
            .strip_prefix(&format!("{name} · koboldcpp - m"))
            .unwrap()
            .to_owned()
    };
    let content = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        ..Figures::default()
    };
    assert_eq!(count(&mut app, content), " · 15t", "content plus reasoning");
    let completion = Figures {
        content_tokens: Some(0),
        ..content
    };
    assert_eq!(
        count(&mut app, completion),
        " · 23t",
        "completion plus reasoning"
    );
    let uncounted = Figures {
        content_tokens: None,
        ..content
    };
    assert_eq!(count(&mut app, uncounted), " · 23t");
    let neither = Figures {
        content_tokens: None,
        completion_tokens: 0,
        ..content
    };
    assert_eq!(
        count(&mut app, neither),
        "",
        "neither above zero, nothing shown"
    );
    let alone = Figures {
        content_tokens: Some(7),
        ..Figures::default()
    };
    assert_eq!(count(&mut app, alone), " · 7t");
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
    assert_eq!(card_rows(&app)[1], "  Answer.", "hidden by default");
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    let received = shown_chat(&app).view.turns[0].message.as_ref();
    let received = received.unwrap().model.as_ref().unwrap();
    let received_at = timing_stamp(received.reply_received_time.unwrap());
    assert_eq!(
        card_rows(&app)[1..8],
        [
            format!("  Generation queued: {queued_at}"),
            format!("  Reply received: {received_at}"),
            "  Time to first token: 0.75s".to_owned(),
            "  Generation time: 1.50s".to_owned(),
            "  Thinking time: 0.25s".to_owned(),
            "  Token rate: 13.1 t/s".to_owned(),
            "  Answer.".to_owned(),
        ],
        "the rate the completion and reasoning tokens over the summed seconds"
    );
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Generation queued");
    assert_eq!(fg_at(&buffer, 4, y), P.dim, "dimmed");
    // Nothing measured: `unknown`, `0s`, no rate; a duration tie rounds up, as `toFixed` does.
    let sparse = Figures {
        content_tokens: Some(12),
        content_duration: 0.125,
        ..Figures::default()
    };
    figured_chat(&mut app, sparse);
    assert_eq!(
        card_rows(&app)[1..7],
        [
            format!("  Generation queued: {queued_at}"),
            "  Reply received: unknown".to_owned(),
            "  Time to first token: 0s".to_owned(),
            "  Generation time: 0.13s".to_owned(),
            "  Thinking time: 0s".to_owned(),
            "  Answer.".to_owned(),
        ]
    );
    let early = Figures {
        received: Some(-2.0),
        ..sparse
    };
    figured_chat(&mut app, early);
    assert_eq!(
        card_rows(&app)[3],
        "  Time to first token: 0s",
        "a reply before its queueing"
    );
    figured_chat(&mut app, Figures::default());
    assert_eq!(
        card_rows(&app)[1],
        "  Answer.",
        "no duration, no timing lines"
    );
    // A continue's deltas carry when its reply was received.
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
    assert_eq!(
        rows[2],
        format!("  Reply received: {}", timing_stamp(later))
    );
    assert_eq!(rows[3], "  Time to first token: 4.00s");
    assert_eq!(rows[4], "  Generation time: 2.00s");
}

#[test]
fn the_reasoning_blocks_open_by_the_display_ctrl_o_toggles_them_and_a_new_display_resyncs() {
    let (mut app, _events) = start("card-reasoning");
    let id = app.runtime.create_chat(None);
    for n in 1..=3 {
        add_model_turn(&app, &id, &format!("Answer {n}."), &format!("Thought {n}."));
    }
    add_user_turn(&app, &id, "No reasoning here.");
    app.perform(Action::OpenChat(id));
    let open = |app: &App| -> Vec<usize> {
        let rows = card_rows(app);
        (1..=3)
            .filter(|n| rows.contains(&format!("    Thought {n}.")))
            .collect()
    };
    assert_eq!(open(&app), [0usize; 0], "always collapsed by default");
    let display = |app: &mut App, label: &str| {
        open_settings(app, Category::Appearance);
        pick(app, "Reasoning display", 0, label);
        press(app, &[KeyCode::Esc]);
        assert!(app.boxes.is_empty());
    };
    display(&mut app, "Always expanded");
    assert_eq!(open(&app), [1, 2, 3]);
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [0usize; 0], "Ctrl-O folds every block");
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [1, 2, 3]);
    ctrl(&mut app, 'o');
    display(&mut app, "Only last expanded");
    assert_eq!(
        open(&app),
        [3],
        "the new display re-syncs what Ctrl-O did: the last turn with reasoning, past the \
         turn without"
    );
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [1, 2, 3], "Ctrl-O opens every block");
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [0usize; 0], "and folds every one");
    display(&mut app, "Only last expanded");
    assert_eq!(open(&app), [0usize; 0], "the same display changes nothing");
    display(&mut app, "Always collapsed");
    assert_eq!(open(&app), [0usize; 0]);
    ctrl(&mut app, 'o');
    assert_eq!(open(&app), [1, 2, 3]);
    display(&mut app, "Only last expanded");
    assert_eq!(open(&app), [3]);
    display(&mut app, "Always collapsed");
    assert_eq!(open(&app), [0usize; 0]);
}

#[test]
fn an_appearance_change_redraws_the_cards() {
    let (mut app, _events) = start("card-appearance");
    let figures = Figures {
        completion_tokens: 20,
        content_duration: 2.0,
        ..Figures::default()
    };
    figured_chat(&mut app, figures);
    let (name, time) = participant_and_time(&app);
    assert_shows(&mut app, &format!("#1 {name} · {time} · koboldcpp - m"));
    open_settings(&mut app, Category::Appearance);
    for label in [
        "Show message indices",
        "Show message token count",
        "Show message duration",
    ] {
        select_row(&mut app, label, 0);
        press(&mut app, &[KeyCode::Enter]);
    }
    pick(&mut app, "Message timing", 0, "Under header");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    assert_shows(
        &mut app,
        &format!("{name} · {time} · koboldcpp - m · 20t · 2.00s"),
    );
    assert_hides(&mut app, "#1 ");
    assert_shows(&mut app, "  Token rate: 10.0 t/s");
}

// Color schemes.

/// Each scheme, with its base and text and its highlight 35% into its base.
const SCHEMES: [(ColorScheme, Color, Color, Color); 8] = {
    const DARK: Color = Color::Rgb(0x0c, 0x0e, 0x12);
    const LIGHT: Color = Color::Rgb(0xd6, 0xdb, 0xe3);
    [
        (
            ColorScheme::BlueGraphite,
            DARK,
            LIGHT,
            Color::Rgb(0x2a, 0x46, 0x5f),
        ),
        (
            ColorScheme::BlueMist,
            LIGHT,
            DARK,
            Color::Rgb(0xad, 0xcc, 0xe7),
        ),
        (
            ColorScheme::RoseGraphite,
            DARK,
            LIGHT,
            Color::Rgb(0x54, 0x2f, 0x46),
        ),
        (
            ColorScheme::RoseMist,
            LIGHT,
            DARK,
            Color::Rgb(0xd7, 0xb4, 0xce),
        ),
        (
            ColorScheme::VioletGraphite,
            DARK,
            LIGHT,
            Color::Rgb(0x37, 0x2f, 0x58),
        ),
        (
            ColorScheme::VioletMist,
            LIGHT,
            DARK,
            Color::Rgb(0xba, 0xb4, 0xe0),
        ),
        (
            ColorScheme::Graphite,
            DARK,
            LIGHT,
            Color::Rgb(0x2a, 0x2c, 0x2f),
        ),
        (ColorScheme::Mist, LIGHT, DARK, Color::Rgb(0xad, 0xb1, 0xb7)),
    ]
};

/// Nothing is drawn at the top left with no chat shown, so it is the base.
fn base_of(buffer: &Buffer) -> Color {
    buffer[(0, 0)].bg
}

#[test]
fn each_scheme_paints_its_base_its_text_and_its_selection_band() {
    let (mut app, _events) = start("scheme-each");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "The quick brown fox");
    app.perform(Action::OpenChat(id));
    for (scheme, base, text, selection) in SCHEMES {
        app.ui.color_scheme = scheme;
        app.selection = Default::default();
        let buffer = draw(&mut app, 40, 20);
        let y = row_of(&buffer, "The quick");
        assert!(
            buffer.content.iter().all(|cell| cell.bg == base
                || cell.bg == palette(scheme).selected_bg
                || cell.bg == selection),
            "{scheme:?}: every cell on the base but the bands"
        );
        assert_eq!(buffer[(0, y)].bg, base, "{scheme:?}");
        assert_eq!(buffer[(4, y)].fg, text, "{scheme:?}: the message's text");
        assert_eq!(buffer[(4, y)].bg, base, "{scheme:?}");
        drag(&mut app, (4, y), (12, y));
        assert!(app.selection.on);
        let buffer = draw(&mut app, 40, 20);
        assert_eq!(buffer[(8, y)].bg, selection, "{scheme:?}: the band");
        assert_eq!(buffer[(8, y)].fg, text, "{scheme:?}");
        assert_eq!(buffer[(20, y)].bg, base, "{scheme:?}: past the band");
    }
}

#[test]
fn each_role_under_blue_graphite_follows_its_rule() {
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let p = palette(ColorScheme::BlueGraphite);
    assert_eq!(p.base, rgb(0x0c0e12), "the base");
    assert_eq!(p.text, rgb(0xd6dbe3), "the text");
    assert_eq!(p.muted, rgb(0x676a70), "the text 45% into the base");
    assert_eq!(p.dim, rgb(0x9599a0), "the text 68% into the base");
    assert_eq!(p.accent, rgb(0x61afef), "the highlight");
    assert_eq!(p.border, rgb(0x3e4349), "the undertone");
    assert_eq!(
        p.border_accent,
        rgb(0x41729b),
        "the highlight 62% into the base"
    );
    assert_eq!(p.success, rgb(0x98c379), "the success");
    assert_eq!(p.error, rgb(0xe06c75), "the error");
    assert_eq!(
        p.selected_bg,
        rgb(0x23262b),
        "the undertone 45% into the base"
    );
    assert_eq!(
        p.selection,
        rgb(0x2a465f),
        "the highlight 35% into the base"
    );
    assert_eq!(p.user, rgb(0x61afef), "the highlight");
    assert_eq!(p.assistant, rgb(0x98c379), "the success");
    assert_eq!(p.warning, rgb(0xe5c07b), "the warning");
}

#[test]
fn the_scheme_previewed_and_the_scheme_chosen_repaint_the_next_frame() {
    let (mut app, _events) = start("scheme-preview");
    reply_chat(&mut app, "A [link](https://example.com).");
    let link = |app: &App| style_of(app, "link").fg;
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::BlueGraphite).base);
    assert_eq!(link(&app), Some(Color::Rgb(0x61, 0xaf, 0xef)));
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Right, KeyCode::Enter, KeyCode::Down]);
    assert_eq!(
        settings(&mut app).previewed_scheme(),
        Some(ColorScheme::BlueMist)
    );
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::BlueMist).base);
    let (border, title, _) = box_areas(buffer.area);
    assert_eq!(
        buffer[(border.x, border.y)].fg,
        palette(ColorScheme::BlueMist).border_accent,
        "the box too"
    );
    assert_eq!(
        buffer[(title.x, title.y)].bg,
        palette(ColorScheme::BlueMist).base
    );
    assert_eq!(
        buffer[(title.x, title.y)].fg,
        palette(ColorScheme::BlueMist).text
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::RoseMist).base);
    assert_eq!(
        link(&app),
        Some(Color::Rgb(0xda, 0x6b, 0xa6)),
        "the transcript is rendered again in it"
    );
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(
        base_of(&buffer),
        palette(ColorScheme::BlueGraphite).base,
        "esc puts the scheme back"
    );
    assert_eq!(link(&app), Some(Color::Rgb(0x61, 0xaf, 0xef)));
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Violet Graphite");
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(app.ui.color_scheme, ColorScheme::VioletGraphite);
    assert_eq!(
        buffer[(border.x, border.y)].fg,
        palette(ColorScheme::VioletGraphite).border_accent,
        "enter keeps it"
    );
    assert_eq!(link(&app), Some(Color::Rgb(0x86, 0x6b, 0xda)));
    press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(
        buffer[(border.x, border.y)].fg,
        palette(ColorScheme::VioletGraphite).border_accent,
        "esc puts back the scheme chosen"
    );
}

#[test]
fn the_scheme_at_start_follows_the_config() {
    let mut config = config();
    config["ui"] = json!({"color_scheme": "rose_mist"});
    let (mut app, _events) = launch_on(runtime_with("scheme-start", config));
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    let rose_mist = palette(ColorScheme::RoseMist);
    assert_eq!(base_of(&buffer), Color::Rgb(0xd6, 0xdb, 0xe3));
    let top = app.layout.composer_top();
    assert_eq!(buffer[(0, top)].fg, rose_mist.border, "the composer's rule");
    assert_eq!(rose_mist.border, Color::Rgb(0xab, 0xb2, 0xbf));
    assert_eq!(
        buffer[(0, top + 1)].fg,
        Color::Rgb(0xda, 0x6b, 0xa6),
        "the focused ❯ in the highlight"
    );
}

#[test]
fn a_highlighted_code_block_keeps_its_theme_s_colors_under_a_light_scheme() {
    let (mut app, _events) = start("scheme-code");
    reply_chat(&mut app, "```rust\nfn main() {}\n```");
    draw(&mut app, 80, 24);
    let dark = spans_of(&app, "fn main");
    app.ui.color_scheme = ColorScheme::Mist;
    let buffer = draw(&mut app, 80, 24);
    let light = spans_of(&app, "fn main");
    assert_eq!(light, dark, "the same colors under either scheme");
    let theme = Color::Rgb(0x2b, 0x30, 0x3b);
    assert!(light.iter().all(|(_, style)| style.bg == Some(theme)));
    let y = row_of(&buffer, "fn main");
    let x = (0..80).find(|&x| buffer[(x, y)].symbol() == "f").unwrap();
    assert_eq!(buffer[(x, y)].bg, theme);
    assert_ne!(buffer[(x, y)].fg, palette(ColorScheme::Mist).text);
    assert_eq!(
        buffer[(0, y)].bg,
        palette(ColorScheme::Mist).base,
        "the gutter"
    );
}

// Accounts.

/// Erase the text asked for in the title row, one character at a time.
fn erase(app: &mut App) {
    while let BoardMode::Name { text, .. } = board_mode(app) {
        if text.is_empty() {
            break;
        }
        press(app, &[KeyCode::Backspace]);
    }
}

#[test]
fn the_account_row_lists_adds_renames_and_deletes_the_providers_accounts() {
    let (mut app, _events) = start("settings-accounts");
    let id = new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(
        &mut app,
        "Preset",
        0,
        "Local · KoboldCPP · Text Completions",
    );
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    select_row(&mut app, "Credential", 0);
    assert_eq!(
        description_row(&mut app).trim(),
        NO_ACCOUNT,
        "inert, saying why"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));

    app.runtime.add_account(koboldcpp::KEY, "Work").unwrap();
    select_row(&mut app, "Account", 0);
    assert_eq!(
        acts(&mut app),
        Vec::<String>::new(),
        "none to rename or delete"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Work", "None", ADD_ACCOUNT],
        "the provider's accounts, read as the list opens"
    );
    choose(&mut app, ADD_ACCOUNT);
    type_text(&mut app, " Home  Base ");
    assert_eq!(
        box_title(&mut app),
        "settings — account:  Home  Base  — enter: add, esc: cancel"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(
        value_of(&mut app, "Account", 0),
        ("Home Base".to_owned(), true)
    );
    assert_eq!(
        app.runtime.accounts(koboldcpp::KEY).unwrap(),
        ["Home Base", "Work"]
    );
    let config = app.runtime.config();
    let account = app
        .runtime
        .with_chat(&id, |chat| {
            chat.setting(&config, Kind::Connection, "account")
        })
        .unwrap();
    assert_eq!(account.unwrap().value, json!("Home Base"));

    assert_eq!(
        value_of(&mut app, "API key", 0),
        ("No key".to_owned(), false)
    );
    select_row(&mut app, "API key", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "sk");
    app.handle_input(Event::Paste("-x".to_owned()));
    let (_, rows) = picker_box(&mut app);
    assert!(
        rows.iter().any(|row| row.contains("API key  ••••")),
        "a key masked, and the terminal's paste lands in it"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(value_of(&mut app, "API key", 0).0, "Saved key");
    let key = |app: &App| app.runtime.api_key(koboldcpp::KEY, "Home Base").unwrap();
    assert_eq!(key(&app).as_deref(), Some("sk-x"));
    press(&mut app, &[KeyCode::Enter, KeyCode::Enter]);
    assert_eq!(
        value_of(&mut app, "API key", 0).0,
        "No key",
        "a blank removes it"
    );
    assert_eq!(key(&app), None);

    select_row(&mut app, "Account", 0);
    assert_eq!(
        acts(&mut app),
        ["Rename account", "Delete account", "Reset"]
    );
    run_act(&mut app, "Rename account");
    assert_eq!(
        box_title(&mut app),
        "settings — rename: Home Base — enter: rename, esc: cancel"
    );
    erase(&mut app);
    type_text(&mut app, "Office");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        value_of(&mut app, "Account", 0),
        ("Office".to_owned(), true)
    );
    assert_eq!(
        app.runtime.accounts(koboldcpp::KEY).unwrap(),
        ["Office", "Work"]
    );

    run_act(&mut app, "Delete account");
    assert_eq!(
        box_title(&mut app),
        "settings — Delete Office? [y/N] — y: delete, n / esc: keep"
    );
    assert_eq!(description_row(&mut app).trim(), ACCOUNT_DELETION);
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(app.runtime.accounts(koboldcpp::KEY).unwrap(), ["Work"]);
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
}

#[test]
fn an_account_the_provider_lacks_shows_an_inert_credential_row() {
    let (mut app, _events) = start("settings-unknown-account");
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_preset: Some(Some("Local".to_owned())));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: Map::from_iter([(
        "account".to_owned(),
        json!("Gone")
    )]));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Account", 0).0, "Gone");
    assert_eq!(value_of(&mut app, "Credential", 0).0, "Unknown account");
    select_row(&mut app, "Credential", 0);
    assert_eq!(
        description_row(&mut app).trim(),
        "KoboldCPP has no account named Gone; choose another or add it."
    );
    assert_eq!(acts(&mut app), Vec::<String>::new());
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
}

#[test]
fn the_librarys_connection_preset_chooses_among_accounts_without_a_key_row() {
    let (mut app, _events) = start("library-accounts");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Connection);
    press(&mut app, &[KeyCode::Right]);
    let rows: Vec<String> = (library(&mut app).rows.iter())
        .map(|row| row.label.clone())
        .collect();
    assert!(rows.contains(&"Account".to_owned()));
    assert!(
        !rows
            .iter()
            .any(|row| row == "API key" || row == "Credential")
    );
    let account = |app: &App| item(app, Kind::Connection, "Local")["account"].clone();
    select_row(&mut app, "Account", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["None", ADD_ACCOUNT]);
    choose(&mut app, ADD_ACCOUNT);
    type_text(&mut app, "Home");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(account(&app), json!("Home"));
    select_row(&mut app, "Account", 0);
    assert_eq!(
        library(&mut app).current().unwrap().value.as_deref(),
        Some("Home")
    );
    assert_eq!(acts(&mut app), ["Rename account", "Delete account"]);
    run_act(&mut app, "Rename account");
    erase(&mut app);
    type_text(&mut app, "Office");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(account(&app), json!("Office"));
    select_row(&mut app, "Account", 0);
    run_act(&mut app, "Delete account");
    assert_eq!(
        box_title(&mut app),
        "library — Delete Office? [y/N] — y: delete, n / esc: keep"
    );
    press(&mut app, &[KeyCode::Char('y')]);
    assert_eq!(account(&app), Value::Null);
    assert_eq!(
        app.runtime.accounts(koboldcpp::KEY).unwrap(),
        Vec::<String>::new()
    );
}

/// The shown chat on Codex for its account `Work`, its issuer on the loopback `issuer`; the
/// settings open on its connection.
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
    let values = Map::from_iter([("account".to_owned(), json!("Work"))]);
    let patch = settings_patch!(connection_overrides: values);
    runtime.update_chat_settings(&id, &patch).unwrap();
    open_settings(app, Category::Connection);
}

/// Codex's account `Work` holds a login good for an hour.
fn stage_codex_login(runtime: &Runtime) {
    let expires = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(3600))
        .unwrap();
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

fn login_note(app: &mut App) -> Option<String> {
    let row = (settings(app).rows.iter()).find(|row| row.label == "Login" && !row.is_heading());
    row.and_then(|row| row.note.clone())
}

#[test]
fn the_login_row_reads_the_accounts_login_and_lists_what_it_can_do_in_place() {
    let (mut app, _events) = start("settings-login-row");
    new_chat(&mut app);
    on_codex(&mut app, 1);
    assert_eq!(value_of(&mut app, "Account", 0).0, "Work");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        [LOG_IN_BROWSER, LOG_IN_DEVICE],
        "the list opens in place"
    );
    assert_eq!(
        box_title(&mut app),
        "settings — Login — enter: choose, esc: back"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));

    stage_codex_login(&app.runtime);
    app.refresh();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT]);
    press(&mut app, &[KeyCode::Esc]);

    settings(&mut app).content.logging_in = Some(PendingLogin {
        request: u64::MAX,
        provider: codex::KEY,
        account: "Work".to_owned(),
    });
    settings(&mut app).rebuild();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logging in…");
    let row = (settings(&mut app).rows.iter())
        .find(|row| row.label == "Login")
        .unwrap();
    assert_eq!(row.color, Some(P.muted));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [CANCEL_LOGIN]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        (settings(&mut app).rows.iter()).all(|row| row.label != "API key"),
        "a login provider has no key row"
    );
}

#[test]
fn a_device_login_holds_its_notice_in_the_login_row_until_it_is_cancelled() {
    let (mut app, _events) = start("settings-login-device");
    new_chat(&mut app);
    let issuer = serve_held(|path| match path {
        "/api/accounts/deviceauth/usercode" => (
            200,
            json!({"device_auth_id": "device-1", "user_code": "ABCD-1234", "interval": 1})
                .to_string(),
        ),
        _ => (403, String::new()),
    });
    on_codex(&mut app, issuer.port);
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    assert!(matches!(settings(&mut app).mode, BoardMode::Rows));
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/usercode");
    assert_eq!(
        value_of(&mut app, "Login", 0).0,
        "Logging in…",
        "the input thread waits on nothing"
    );
    assert_eq!(login_note(&mut app), None);
    issuer.release();
    wait_until(&mut app, |app| match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.content.login_note.is_some(),
        _ => false,
    });
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(login_note(&mut app).as_deref(), Some(notice));
    assert_eq!(description_row(&mut app).trim(), notice);
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/token");

    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_until(&mut app, |app| match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.content.logging_in.is_none(),
        _ => false,
    });
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert_eq!(login_note(&mut app), None, "the answer clears the note");
    assert!(issuer.holding());
}

#[test]
fn logging_out_revokes_the_login_and_reads_the_account_logged_out() {
    let (mut app, _events) = start("settings-logout");
    new_chat(&mut app);
    let issuer = serve_held(|_| (200, "{}".to_owned()));
    on_codex(&mut app, issuer.port);
    stage_codex_login(&app.runtime);
    app.refresh();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_OUT);
    assert_eq!(issuer.arrived(), "/oauth/revoke");
    assert_eq!(
        value_of(&mut app, "Login", 0).0,
        "Logged in",
        "until it answers"
    );
    issuer.release();
    wait_until(&mut app, |app| match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.content.logging_out.is_none(),
        _ => false,
    });
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert_eq!(failure(&mut app), None);
    let entry = app.runtime.credential(codex::KEY, "Work").unwrap();
    assert_eq!(entry, Some(json!({"type": "none"})));
    assert!(issuer.holding());
}

#[test]
fn while_one_login_is_pending_no_other_account_offers_to_start_one() {
    let (mut app, _events) = start("settings-login-one-at-a-time");
    new_chat(&mut app);
    let issuer = serve_held(|path| match path {
        "/api/accounts/deviceauth/usercode" => (
            200,
            json!({"device_auth_id": "device-1", "user_code": "ABCD-1234", "interval": 1})
                .to_string(),
        ),
        _ => (403, String::new()),
    });
    issuer.release();
    on_codex(&mut app, issuer.port);
    app.runtime.add_account(codex::KEY, "Home").unwrap();
    stage_codex_login(&app.runtime);
    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    wait_until(&mut app, |app| match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.content.login_note.is_some(),
        _ => false,
    });

    let under_way = "A login for Home is under way; it must finish or be cancelled first.";
    pick(&mut app, "Account", 0, "Work");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT], "logging out stays");
    press(&mut app, &[KeyCode::Esc]);
    let generation = app.runtime.credential_generation(codex::KEY, "Work");
    (app.runtime
        .remove_credential(codex::KEY, "Work", generation))
    .unwrap();
    app.refresh();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        Vec::<String>::new(),
        "no log-in choice"
    );
    assert_eq!(description_row(&mut app).trim(), under_way);
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        matches!(settings(&mut app).mode, BoardMode::List(_)),
        "nothing to choose"
    );
    press(&mut app, &[KeyCode::Esc]);

    app.perform(Action::Login {
        provider: codex::KEY,
        account: "Work".to_owned(),
        method: ashyo::auth::Method::Device,
    });
    assert_eq!(
        failure(&mut app).as_deref(),
        Some(under_way),
        "a stale list is refused"
    );
    let pending = settings(&mut app).content.logging_in.clone().unwrap();
    assert_eq!(pending.account, "Home", "the pending login stays tracked");

    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_until(&mut app, |app| match app.boxes.last() {
        Some(Surface::Settings(settings)) => settings.content.logging_in.is_none(),
        _ => false,
    });
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    pick(&mut app, "Account", 0, "Work");
    select_row(&mut app, "Login", 0);
    assert_eq!(description_row(&mut app).trim(), "");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        [LOG_IN_BROWSER, LOG_IN_DEVICE],
        "the choices are back"
    );
}
