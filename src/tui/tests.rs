//! The application at its seam: its state, keys, and mouse against a runtime prepared on a
//! temporary data directory, and its drawing through `ratatui`'s test backend. No terminal and
//! no network: a generation's events are fed to the application as the runtime sends them.

use std::cell::Cell;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ashyo::chat::{HumanMessage, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Kind, ProviderKey};
use ashyo::provider::ModelProvider;
use ashyo::runtime::{Error, Paths, Runtime, StreamEvent};
use ashyo::view::{ContextUsage, Control, TurnView};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use serde_json::{Map, Value, json};

use super::app::{
    Action, App, Command, Docked, Focus, Generate, ListModels, Live, Modal, Report, Submit, Surface,
};
use super::clipboard;
use super::commands::{COMMANDS, Command as SlashCommand, Kind as ArgumentKind, argument_hint};
use super::editor::Editor;
use super::field::{Field, Target};
use super::format::{wrap, wrap_ranges};
use super::frame::{Layout, QUIT_QUESTION, box_areas};
use super::input::NO_CHAT;
use super::inspector::Itemization;
use super::keyshelp;
use super::library::Pane;
use super::picker::{Mode, Row};
use super::settings::Tab;
use super::terminal;
use super::theme::P;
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

/// A runtime on a fresh data directory named `name`.
fn runtime(name: &str) -> Arc<Runtime> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("tmp")
        .join("tui")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config().to_string()).unwrap();
    Arc::new(Runtime::prepare(paths).unwrap())
}

/// An application on a fresh runtime as it starts, on the chat picker, and the sender of its
/// stream events, its clock stopped at the time [`advance`] moves, and no clipboard tool.
fn launch(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    let (sender, receiver) = mpsc::channel();
    let mut app = App::new(runtime(name), receiver);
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
    app.chat.as_ref().unwrap().id.clone()
}

/// Mark `generate` streaming into the shown chat, as its thread would run it.
fn set_live(app: &mut App, generate: Generate) {
    let started = app.now();
    app.chat.as_mut().unwrap().live = Some(Live::new(generate, started));
}

/// The chat picker, the top box.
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
    let buffer = draw(app, 120, 30);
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

/// Move the clock of the application made last on this thread by `millis`.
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

/// Move the focus to the transcript.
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

/// The buffer `app` draws on a terminal of `width` by `height` cells.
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

/// Take the last report: the status row's, or the open chat's last note.
fn take_report(app: &mut App) -> Option<Report> {
    if let Some(report) = app.notice.take() {
        return Some(report);
    }
    app.chat
        .as_mut()
        .and_then(|chat| chat.notes.pop())
        .map(|note| note.report)
}

/// Take the last report, a failure's message.
fn failure(app: &mut App) -> Option<String> {
    match take_report(app) {
        Some(Report::Failure(message)) => Some(message),
        Some(Report::Notice(message)) => panic!("a notice, {message:?}, where a failure was"),
        None => None,
    }
}

fn settings(app: &mut App) -> &mut super::settings::Settings {
    match app.boxes.last_mut() {
        Some(Surface::Settings(settings)) => settings,
        _ => panic!("the settings are open"),
    }
}

fn library(app: &mut App) -> &mut super::library::Library {
    match app.boxes.last_mut() {
        Some(Surface::Library(library)) => library,
        _ => panic!("the library is open"),
    }
}

/// Open a new chat and seed it with the character's greetings through the settings box.
fn chat_with_greetings(app: &mut App) -> String {
    new_chat(app);
    command(app, "/settings");
    settings(app).tab = Tab::Participants;
    app.refresh();
    select_row(app, "Preset", 1);
    press(app, &[KeyCode::Enter]);
    type_text(app, "Aria");
    press(app, &[KeyCode::Enter, KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    app.chat.as_ref().unwrap().id.clone()
}

/// Put the settings or library cursor on the `nth` row labeled `label`, from 0.
fn select_row(app: &mut App, label: &str, nth: usize) {
    let (rows, cursor) = match app.boxes.last_mut().unwrap() {
        Surface::Settings(settings) => (&settings.rows, &mut settings.cursor),
        Surface::Library(library) => (&library.rows, &mut library.cursor),
        _ => panic!("no rows"),
    };
    let found = (rows.iter().enumerate())
        .filter(|(_, row)| row.label == label && !row.is_heading())
        .nth(nth)
        .unwrap_or_else(|| panic!("no row {label:?}"))
        .0;
    *cursor = found;
}

/// Register a turn holding what `message` makes in the chat `id` behind the application's back,
/// returning the turn as the runtime shows it.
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

/// A delta of `content` into the turn `turn_id` of the chat `chat_id`.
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

/// The contents of the transcript's active messages, in order.
fn transcript(app: &App) -> Vec<String> {
    let turns = &app.chat.as_ref().unwrap().view.turns;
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

/// The composer's text.
fn composer(app: &App) -> &str {
    app.composer.text()
}

/// The foreground of the cell at `x`, `y`.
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
    let masked = Editor::new("key").view(true);
    assert_eq!(masked.lines[0].to_string(), "••• ");
}

#[test]
fn field_values_parse_as_their_control_edits_them() {
    let number = |integer| Field {
        integer,
        ..Field::new(Target::Sampler("top_k"), Control::Number, json!(40))
    };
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
    assert_eq!(wrap(" b", 10), ["b"]);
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
    assert_eq!(fg_at(&buffer, 0, 0), Color::Reset);
    command(&mut app, "/keys");
    let buffer = draw(&mut app, 200, 160);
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
    let first = (0..20)
        .find(|&y| row(&buffer, y).contains("The quick"))
        .unwrap();
    assert_eq!(
        row(&buffer, first),
        "    The quick brown fox jumps over the"
    );
    assert_eq!(
        row(&buffer, first + 1),
        "    lazy dog and keeps running far"
    );
    assert_eq!(row(&buffer, first + 2), "    away");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, first);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        30,
        first + 2,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        30,
        first + 2,
    );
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
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, first);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 13, first);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 13, first);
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
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 10, y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 10, y);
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
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("unknown command /nope".to_owned()))
    );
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
        app.chat.as_ref().unwrap().view.temporary,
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
        let buffer = draw(&mut app, 200, 40);
        let (_, _, window) = box_areas(buffer.area);
        for y in window.y..window.bottom() {
            let text: String = (window.x..window.right() - 1)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            shown.push(text.trim_end().to_owned());
        }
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
        "T / U / N (settings)",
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
    app.chat.as_mut().unwrap().live = None;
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
            &SettingsPatch {
                connection_provider: Some(Some(ProviderKey::Openrouter)),
                connection_overrides: connection,
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    app.chat.as_mut().unwrap().view.name = Some("Picnic".to_owned());
    app.refresh();
    let status = &app.chat.as_ref().unwrap().status;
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
    app.chat.as_mut().unwrap().status.usage = Some(ContextUsage {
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
    let bar_start = line
        .find('█')
        .map(|at| line[..at].chars().count() as u16)
        .unwrap();
    assert_eq!(fg_at(&buffer, bar_start, 23), P.success);
    let rail = line
        .find('░')
        .map(|at| line[..at].chars().count() as u16)
        .unwrap();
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
    app.chat.as_mut().unwrap().status.usage = Some(ContextUsage {
        used: Some(7000),
        size: Some(8192),
    });
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    let bar_start = line
        .find('█')
        .map(|at| line[..at].chars().count() as u16)
        .unwrap();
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
    command(&mut app, "/settings");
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
    command(&mut app, "/settings");
    let buffer = draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Char('T')]);
    let buffer_after = draw(&mut app, 80, 24);
    let status = row(&buffer_after, 23);
    assert!(status.starts_with("User / Assistant "), "{status:?}");
    assert!(
        status.ends_with("Choose a connection provider first."),
        "{status:?}"
    );
    let x = status
        .find("Choose")
        .map(|at| status[..at].chars().count() as u16)
        .unwrap();
    assert_eq!(fg_at(&buffer_after, x, 23), P.error);
    assert_eq!(row(&buffer, 23), "User / Assistant");
    press(&mut app, &[KeyCode::Esc]);
    let notes = &app.chat.as_ref().unwrap().notes;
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
    app.modal = Some(Modal::prompt("Import", "", Submit::ImportCard));
    app.handle_input(Event::Paste("card.png".to_owned()));
    let Some(Modal::Prompt { editor, .. }) = &app.modal else {
        panic!("the prompt is open");
    };
    assert_eq!(editor.text(), "card.png", "a prompt takes the paste");
    press(&mut app, &[KeyCode::Esc]);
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
    app.chat.as_mut().unwrap().live.as_mut().unwrap().started = app.now();
    advance(1900);
    let buffer = draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(layout.activity, 2);
    assert_eq!(row(&buffer, layout.transcript), "");
    assert_eq!(row(&buffer, layout.transcript + 1), "⠴ Generating… 1s");
    assert_eq!(fg_at(&buffer, 0, layout.transcript + 1), P.accent);
    assert_eq!(fg_at(&buffer, 2, layout.transcript + 1), P.muted);
    for content in ["Once upon", " a time"] {
        events
            .send(StreamEvent::Delta {
                chat_id: chat_id.clone(),
                turn_id: "t".to_owned(),
                content: content.to_owned(),
                reasoning: String::new(),
                content_duration: 0.5,
                reasoning_duration: 0.0,
                reply_received_time: None,
            })
            .unwrap();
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
    app.handle_event(StreamEvent::Discarded {
        chat_id: chat_id.clone(),
        turn: None,
    });
    assert!(app.live().is_none());
    assert_shows(&mut app, "No messages yet.");
}

#[test]
fn a_sent_reply_is_patched_in_from_its_events_without_reading_the_chat() {
    let (mut app, events) = start("send-events");
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    let sent = add_user_turn(&app, &id, "Hi.");
    events
        .send(StreamEvent::Append {
            chat_id: id.clone(),
            turn: sent.clone(),
        })
        .unwrap();
    app.drain_events();
    assert_eq!(transcript(&app), ["Hi."]);
    add_user_turn(&app, &id, "Unseen.");
    app.refresh();
    assert_hides(&mut app, "Unseen.");
    let mut reply = add_model_turn(&app, &id, "", "");
    let mut start = reply.clone();
    start.index = 1;
    app.handle_event(StreamEvent::Start {
        chat_id: id.clone(),
        turn: start,
    });
    for content in ["Once upon", " a time."] {
        app.handle_event(delta(&id, &reply.id, content));
    }
    assert_shows(&mut app, "#2 Assistant");
    assert_shows(&mut app, "  Once upon a time.");
    assert_eq!(transcript(&app), ["Hi."]);
    reply.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(StreamEvent::Finished {
        chat_id: id.clone(),
        turn: reply,
    });
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Hi.", "Once upon a time."]);
    assert_eq!(app.chat.as_ref().unwrap().view.turns[1].index, 1);
    assert_hides(&mut app, "Unseen.");
}

#[test]
fn a_swipe_shows_its_preview_and_puts_the_outcomes_turn_in_place() {
    let (mut app, _events) = start("swipe-events");
    let id = chat_with_greetings(&mut app);
    let greetings = app.chat.as_ref().unwrap().view.turns[0].clone();
    let mut preview = greetings.clone();
    preview.message_count = 3;
    preview.active_message = Some(2);
    preview.message.as_mut().unwrap().content = String::new();
    set_live(&mut app, Generate::Swipe(greetings.id.clone()));
    assert_shows(&mut app, "‹ 3/3 ›");
    app.handle_event(StreamEvent::Start {
        chat_id: id.clone(),
        turn: preview.clone(),
    });
    app.handle_event(delta(&id, &greetings.id, "Howdy."));
    assert_shows(&mut app, "  Howdy.");
    assert_shows(&mut app, "‹ 3/3 ›");
    assert_eq!(transcript(&app), ["Hi."]);
    app.handle_event(StreamEvent::Discarded {
        chat_id: id.clone(),
        turn: Some(greetings.clone()),
    });
    assert!(app.live().is_none());
    assert_shows(&mut app, "‹ 1/2 ›");
    assert_hides(&mut app, "Howdy.");
    set_live(&mut app, Generate::Swipe(greetings.id.clone()));
    app.handle_event(StreamEvent::Start {
        chat_id: id.clone(),
        turn: preview.clone(),
    });
    app.handle_event(delta(&id, &greetings.id, "Howdy."));
    let mut kept = preview;
    kept.message.as_mut().unwrap().content = "Howdy.".to_owned();
    app.handle_event(StreamEvent::Stopped {
        chat_id: id.clone(),
        turn: kept,
    });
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
    app.handle_event(StreamEvent::Start {
        chat_id: id.clone(),
        turn: start,
    });
    for content in [" The dawn", " lingered."] {
        app.handle_event(delta(&id, &continued.id, content));
    }
    assert_eq!(
        transcript(&app),
        ["Go on.", "It was late. The dawn lingered."]
    );
    let model = app.chat.as_ref().unwrap().view.turns[1]
        .message
        .clone()
        .unwrap();
    assert_eq!(model.model.unwrap().content_duration, 0.5);
    assert_shows(&mut app, "  It was late. The dawn lingered.");
    let shown = app.runtime.turn_view(&id, &continued.id).unwrap();
    assert_eq!(shown.message.unwrap().content, "  It was late.  ");
}

/// Mark the message at `index` in the shown chat.
fn mark(app: &mut App, index: usize) {
    app.chat.as_mut().unwrap().set_mark(index);
}

/// The label of the action highlighted in the dock.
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

/// The actions the marked message offers, as the dock lists them.
fn offered(app: &mut App) -> Vec<String> {
    app.focus = Focus::Transcript;
    press(app, &[KeyCode::Tab]);
    let rows = docked(app);
    press(app, &[KeyCode::Esc]);
    (rows.iter())
        .map(|row| row.chars().skip(2).collect())
        .collect()
}

/// Dock the marked message's actions from the transcript and run the one labeled `label`,
/// reached by Tab.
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

/// Connect the chat `id` to the Local koboldcpp preset on a port nothing listens on, so its
/// prompts are built and its generations fail at once.
fn connect(app: &mut App, id: &str) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let patch = SettingsPatch {
        connection_preset: Some(Some("Local".to_owned())),
        connection_overrides: Map::from_iter([("port".to_owned(), json!(port))]),
        ..SettingsPatch::default()
    };
    app.runtime.update_chat_settings(id, &patch).unwrap();
    app.refresh();
}

/// The index of the first drawn row of the transcript that says `text`.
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
    assert_eq!(app.chat.as_ref().unwrap().marked(), Some(29));

    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(app.chat.as_ref().unwrap().marked(), Some(28));
    let spans = app.transcript.rows.spans.clone();
    let last = app.transcript.rows.rows.len() - usize::from(app.layout.transcript);
    assert_eq!(app.transcript.offset, spans[28].start.min(last));
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(
        app.chat.as_ref().unwrap().mark,
        None,
        "the newest is followed"
    );

    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Composer, "from any focus");
    assert_eq!(app.chat.as_ref().unwrap().marked(), Some(0));
    assert_eq!(app.transcript.offset, 0);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(app.chat.as_ref().unwrap().marked(), Some(2));
    assert_eq!(
        app.transcript.offset, spans[2].start,
        "its first row at the top"
    );
    assert!(row(&draw(&mut app, 80, 24), 0).contains("#3 User"));
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(app.chat.as_ref().unwrap().marked(), Some(0));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    type_text(&mut app, "ab");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(
        app.chat.as_ref().unwrap().marked(),
        Some(0),
        "the composer's"
    );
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
        assert_eq!(
            app.chat.as_ref().unwrap().marked(),
            Some(0),
            "{code:?} scrolls only"
        );
    }
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(app.transcript.offset, 2, "down scrolls a row");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(app.transcript.offset, 1);

    press(&mut app, &[KeyCode::End]);
    draw(&mut app, 80, 24);
    let top = app.transcript.offset;
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    let marked = app.chat.as_ref().unwrap().marked().unwrap();
    assert!(
        marked > 20,
        "off screen, the jump counts from the window's top: {marked}"
    );
    assert!(app.transcript.offset <= top);

    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!(app.chat.as_ref().unwrap().mark, None);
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
    assert_eq!(
        buffer[(13, y)].bg,
        Color::Reset,
        "only the run that matches"
    );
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
    events
        .send(StreamEvent::Start {
            chat_id: id.clone(),
            turn: reply.clone(),
        })
        .unwrap();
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
    let toggled = &app.chat.as_ref().unwrap().view.turns[0];
    assert!(!toggled.enabled);
    assert_eq!(toggled, &app.runtime.turn_view(&id, &toggled.id).unwrap());
    act(&mut app, "Enable");
    assert_hides(&mut app, "· Disabled");

    act(&mut app, "Move down");
    assert_eq!(transcript(&app), ["second", "first", "Answer."]);
    assert_eq!(
        app.chat.as_ref().unwrap().marked(),
        Some(1),
        "the mark goes along"
    );
    act(&mut app, "Move up");
    assert_eq!(transcript(&app), ["first", "second", "Answer."]);
    assert_eq!(
        app.chat.as_ref().unwrap().view.turns,
        app.runtime.chat_view(&id).unwrap().turns
    );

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
    app.chat.as_mut().unwrap().live = None;
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.docked.is_none(), "none while selecting");
    press(&mut app, &[KeyCode::Esc]);

    let (mut app, _events) = start("actions-swipes");
    let id = chat_with_greetings(&mut app);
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
    assert_eq!(
        app.chat.as_ref().unwrap().view.turns,
        app.runtime.chat_view(&id).unwrap().turns
    );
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
    assert!(app.chat.as_ref().unwrap().edit.is_none());
    assert_hides(&mut app, "editing (enter");
    assert_eq!(transcript(&app), ["first edited\nline", "Answer."]);
    assert_eq!(
        app.chat.as_ref().unwrap().view.turns,
        app.runtime.chat_view(&id).unwrap().turns
    );
    assert_shows(&mut app, "*");

    act(&mut app, "Edit");
    ctrl(&mut app, 'a');
    type_text(&mut app, "gone");
    assert_shows(&mut app, "  gone");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.chat.as_ref().unwrap().edit.is_none());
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
    let turn = &app.chat.as_ref().unwrap().view.turns[1];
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
    app.chat.as_mut().unwrap().live = None;
    assert_shows(&mut app, "‹ 1/2 ›");
}

#[test]
fn delete_selects_messages_by_tick_and_range_and_deletes_them() {
    let (mut app, _events) = start("selecting");
    command(&mut app, "/delete");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice(NO_CHAT.to_owned()))
    );
    let id = chat_with_turns(&mut app, 5);
    command(&mut app, "/delete now");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /delete".to_owned()))
    );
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
    let y = (0..app.layout.transcript)
        .find(|&y| row(&buffer, y).contains("✔ #5"))
        .unwrap();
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
    assert!(app.chat.as_ref().unwrap().selecting.is_none());
    assert_eq!(transcript(&app), ["message 0"]);
    assert_eq!(
        app.chat.as_ref().unwrap().view.turns,
        app.runtime.chat_view(&id).unwrap().turns
    );
    command(&mut app, "/delete");
    press(&mut app, &[KeyCode::Char(' ')]);
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        app.chat.as_ref().unwrap().selecting.is_none(),
        "esc leaves it"
    );
    assert_hides(&mut app, "selected.");
    assert_eq!(transcript(&app), ["message 0"]);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/delete");
    assert!(
        app.chat.as_ref().unwrap().selecting.is_none(),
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
    assert!(app.chat.as_ref().unwrap().inspector);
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
        let model = SettingsPatch {
            connection_overrides: Map::from_iter([("model".to_owned(), json!("tiny"))]),
            ..SettingsPatch::default()
        };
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
        let (title, window) = {
            let buffer = draw(&mut app, 120, 40);
            let (_, title, window) = box_areas(buffer.area);
            let rows: Vec<String> = (window.y..window.bottom())
                .map(|y| {
                    cells(&buffer, y, window.x, window.right())
                        .trim_end()
                        .to_owned()
                })
                .collect();
            (
                cells(&buffer, title.y, title.x, title.right())
                    .trim_end()
                    .to_owned(),
                rows,
            )
        };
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
    let title = |app: &mut App| {
        let buffer = draw(app, 120, 40);
        let (_, title, _) = box_areas(buffer.area);
        cells(&buffer, title.y, title.x, title.right())
            .trim_end()
            .to_owned()
    };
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
        assert!(app.modal.is_none(), "{c} opens no prompt");
        assert!(app.boxes.is_empty(), "{c} opens no box");
        assert!(app.docked.is_none(), "{c} asks nothing");
    }
    let chat = app.chat.as_ref().unwrap();
    assert_eq!(chat.id, id, "q closes nothing");
    assert_eq!(transcript(&app), before);
    assert!(chat.edit.is_none() && chat.selecting.is_none());
    assert!(!chat.inspector && !chat.open);
    assert_eq!(
        chat.view.turns[0].active_message,
        Some(0),
        "h and l swipe nothing"
    );
    assert!(chat.view.turns[0].enabled);
    assert_eq!(app.focus, Focus::Transcript);
}

// The settings and the library, in their boxes.

#[test]
fn settings_set_reset_and_save_values_through_the_patch() {
    let (mut app, _events) = start("settings");
    new_chat(&mut app);
    command(&mut app, "/settings");
    assert!(matches!(app.boxes.last(), Some(Surface::Settings(_))));
    assert_shows(&mut app, "settings — esc: close");
    assert_shows(&mut app, "Connection");
    assert_shows(&mut app, "No unsaved changes.");
    assert_shows(&mut app, "Provider: No provider selected");
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "Local");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_shows(&mut app, "Preset: Local");
    assert_shows(&mut app, "Provider: KoboldCPP");
    assert_shows(&mut app, "Protocol: Text Completions");
    assert_shows(&mut app, "Port: 5002");
    assert_shows(&mut app, "min 1 · max 65535 · step 1");
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "5003");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "* Port: 5003");
    assert_shows(&mut app, "Inherits: 5002");
    assert_shows(&mut app, "1 unsaved change.");
    press(&mut app, &[KeyCode::Char('u')]);
    assert_shows(&mut app, "No unsaved changes.");
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&mut app, "Preset (Text Completions)");
    select_row(&mut app, "Temperature", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "abc");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "\"abc\" is not a number.");
    replace(&mut app, "9");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Temperature must be between 0.0 and 2.0.")
    );
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "0.7");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "* Temperature: 0.7");
    assert_shows(&mut app, "Default: 1.0");
    press(&mut app, &[KeyCode::Char('s')]);
    assert_eq!(failure(&mut app).as_deref(), Some("No preset is selected."));
    press(&mut app, &[KeyCode::Char('a')]);
    replace(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        app.notice,
        Some(Report::Notice("Saved as Warm.".to_owned()))
    );
    assert_shows(&mut app, "Preset: Warm");
    assert_shows(&mut app, "  Temperature: 0.7");
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "1.2");
    press(&mut app, &[KeyCode::Enter]);
    select_row(&mut app, "Preset", 0);
    press(
        &mut app,
        &[KeyCode::Enter, KeyCode::Up, KeyCode::Up, KeyCode::Enter],
    );
    assert!(matches!(
        app.modal,
        Some(Modal::Switch { savable: true, .. })
    ));
    assert_shows(
        &mut app,
        "Switching to None will discard the current changes",
    );
    press(&mut app, &[KeyCode::Char('s')]);
    assert_shows(&mut app, "Preset: None");
    assert_shows(&mut app, "No unsaved changes.");
    let config = app.runtime.config();
    let warm = &config.sampler_presets.text_completions[0];
    assert_eq!(
        (warm.name.as_str(), warm.samplers.temperature),
        ("Warm", 1.2)
    );
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
    press(&mut app, &[KeyCode::Char('r')]);
    replace(&mut app, "Warmer");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Preset: Warmer");
    press(&mut app, &[KeyCode::Char('x'), KeyCode::Char('y')]);
    assert_shows(&mut app, "Preset: None");
    assert_shows(&mut app, "No saved presets.");
    press(&mut app, &[KeyCode::Char('q')]);
    assert!(app.boxes.is_empty());
}

#[test]
fn settings_select_participants_and_override_their_descriptions() {
    let (mut app, _events) = start("participants");
    chat_with_greetings(&mut app);
    command(&mut app, "/settings");
    settings(&mut app).tab = Tab::Participants;
    app.refresh();
    assert_shows(&mut app, "Preset: Aria");
    select_row(&mut app, "Description", 1);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Her, today.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "* Description: Her, today.");
    assert_shows(&mut app, "Preset: Her.");
    press(&mut app, &[KeyCode::Char('x')]);
    assert_shows(&mut app, "Delete Aria?");
    assert_shows(
        &mut app,
        "Chats using this character will switch to Assistant.",
    );
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Char('x')]);
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Cannot delete the default persona.")
    );
}

#[test]
fn prompt_tab_edits_the_system_prompt_and_the_template_in_the_library() {
    let (mut app, _events) = start("prompt");
    new_chat(&mut app);
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&mut app, "Context template");
    assert_hides(&mut app, "Instruct template");
    select_row(&mut app, "System prompt", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Be terse.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "* System prompt: Be terse.");
    assert_shows(&mut app, "1 unsaved change.");
    press(&mut app, &[KeyCode::Char('u')]);
    assert_hides(&mut app, "Be terse.");
    select_row(&mut app, "Trim spaces", 0);
    let before = app.runtime.config().context_templates.clone();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_ne!(app.runtime.config().context_templates, before);
}

#[test]
fn library_creates_edits_renames_and_deletes_items() {
    let (mut app, _events) = start("library");
    command(&mut app, "/library");
    assert_shows(&mut app, "library — esc: close");
    assert_shows(&mut app, "Connection presets");
    assert_shows(&mut app, "Local");
    library(&mut app).kind = 6;
    app.refresh();
    assert_shows(&mut app, "Personas");
    press(&mut app, &[KeyCode::Char('n')]);
    type_text(&mut app, "Bob");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(library(&mut app).name().map(String::as_str), Some("Bob"));
    press(&mut app, &[KeyCode::Right, KeyCode::Right]);
    select_row(&mut app, "Description", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "A builder.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Description: A builder.");
    press(&mut app, &[KeyCode::Char('r')]);
    replace(&mut app, "Robert");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Robert");
    press(&mut app, &[KeyCode::Char('x')]);
    assert_shows(&mut app, "Delete this item?");
    press(&mut app, &[KeyCode::Char('y')]);
    assert!(
        !app.runtime
            .config()
            .item_names(Kind::Persona)
            .contains(&"Robert".to_owned())
    );
    let library = library(&mut app);
    assert_eq!(library.pane, Pane::Fields);
    library.kind = 7;
    library.pane = Pane::Items;
    app.refresh();
    press(&mut app, &[KeyCode::Char('i')]);
    type_text(&mut app, "/nonexistent/card.png");
    press(&mut app, &[KeyCode::Enter]);
    assert!(
        failure(&mut app)
            .unwrap()
            .starts_with("/nonexistent/card.png: ")
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    command(&mut app, "/library");
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))));
}

/// The providers a model-provider listing returns, as `Runtime::list_model_providers` decodes
/// them.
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

/// Press `m` on the selected row of the settings or the library, as the application does, and
/// open the picker it asks for over `providers` in place of the listing, which needs the
/// network.
fn pick_model_provider(app: &mut App, providers: Vec<ModelProvider>) {
    let m = key(KeyCode::Char('m'));
    let command = match app.boxes.last_mut().unwrap() {
        Surface::Settings(settings) => settings.handle_key(m),
        Surface::Library(library) => library.handle_key(m),
        _ => panic!("no rows"),
    };
    let Command::Do(Action::PickModelProvider(field)) = command else {
        panic!("m does not pick a model provider");
    };
    app.modal = Some(super::app::model_provider_picker(field, providers).unwrap());
}

/// Clear the prompt's text.
fn clear_prompt(app: &mut App) {
    ctrl(app, 'a');
    press(app, &[KeyCode::Backspace]);
}

#[test]
fn the_model_provider_picker_appends_a_provider_in_the_settings() {
    let (mut app, _events) = start("model-provider-picker-settings");
    new_chat(&mut app);
    command(&mut app, "/settings");
    select_row(&mut app, "Provider", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "OpenRouter");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "  Model providers: Any provider");
    assert_shows(&mut app, "m Add provider · Enter edits one per line");
    select_row(&mut app, "Model providers", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "* Model providers: chutes");
    pick_model_provider(&mut app, listed_providers());
    assert_shows(&mut app, "AtlasCloud · atlas-cloud");
    assert_hides(&mut app, "Chutes · chutes");
    type_text(&mut app, "name");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    let id = app.chat.as_ref().unwrap().id.clone();
    let listed = |app: &App| {
        let config = app.runtime.config();
        app.runtime
            .with_chat(&id, |chat| {
                chat.setting(&config, Kind::Connection, "model_providers")
                    .unwrap()
                    .value
            })
            .unwrap()
    };
    assert_eq!(listed(&app), json!(["chutes", "nameless"]));
    assert_shows(&mut app, "* Model providers: chutes");
    assert_shows(&mut app, "    nameless");
    press(&mut app, &[KeyCode::Enter]);
    clear_prompt(&mut app);
    type_text(&mut app, "nameless");
    ctrl(&mut app, 'j');
    type_text(&mut app, "chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), json!(["nameless", "chutes"]));
    press(&mut app, &[KeyCode::Enter]);
    clear_prompt(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), json!([]));
    assert_shows(&mut app, "  Model providers: Any provider");
}

#[test]
fn the_model_provider_picker_appends_a_provider_in_the_library() {
    let (mut app, _events) = start("model-provider-picker-library");
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    app.runtime
        .save_library_object(
            Kind::Connection,
            None,
            "Router",
            values.as_object().unwrap(),
        )
        .unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right, KeyCode::Down]);
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&mut app, "Model providers: Any provider");
    select_row(&mut app, "Model providers", 0);
    pick_model_provider(&mut app, listed_providers());
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    let listed = |app: &App| {
        let config = app.runtime.config();
        let preset = (config.connection_presets.iter())
            .find(|preset| preset.name == "Router")
            .unwrap();
        preset.model_providers.clone()
    };
    assert_eq!(listed(&app), ["chutes"]);
    assert_shows(&mut app, "Model providers: chutes");
    pick_model_provider(&mut app, listed_providers());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), ["chutes", "atlas-cloud"]);
    let field = Field::new(
        Target::Connection("model_providers"),
        Control::ModelProviderPicker,
        json!(["atlas-cloud", "chutes", "nameless"]),
    );
    let Err(message) = super::app::model_provider_picker(field, listed_providers()) else {
        panic!("a full list offers a provider to add");
    };
    assert_eq!(message, "Nothing left to add.");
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
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 10, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 20, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 20, y);
        assert_eq!(app.focus, Focus::Transcript);
        assert!(!app.selection.on && app.selected_text().is_none());
    }
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 4, 0);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        10,
        layout.transcript + 1,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        10,
        layout.transcript + 1,
    );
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
    assert_eq!(app.chat.as_ref().unwrap().name(), "Garden tea");
    assert!(app.boxes.is_empty(), "opening takes the picker down");
    let temporary = {
        command(&mut app, "/new");
        command(&mut app, "/chat temp");
        app.chat.as_ref().unwrap().id.clone()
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
    let book = app.chat.as_ref().unwrap().id.clone();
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
    assert_eq!(
        app.chat.as_ref().unwrap().id,
        id,
        "enter opens the highlighted chat"
    );
    assert_eq!(app.focus, Focus::Composer);
    assert_eq!(app.parked[0].0.id, book, "the other stays open");
    command(&mut app, "/chat");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.chat.as_ref().unwrap().id, id, "the shown chat is shown");
    assert!(app.boxes.is_empty());
    command(&mut app, "/chat temp");
    let chat = app.chat.as_ref().unwrap();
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
    let shown = app.chat.as_ref().unwrap().id.clone();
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
        app.chat.as_ref().unwrap().id,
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
    for text in ["/close", "/rename Tea", "/settings"] {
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
    assert_eq!(app.chat.as_ref().unwrap().view.name, None, "unnamed");
    command(&mut app, "/new now");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /new".to_owned()))
    );
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(failure(&mut app), None);
    assert_eq!(
        app.chat.as_ref().unwrap().view.name.as_deref(),
        Some("Tea time")
    );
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
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /close".to_owned()))
    );
    command(&mut app, "/chat nope");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /chat [temp]".to_owned()))
    );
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
    assert_eq!(app.chat.as_ref().unwrap().id, second);
    app.runtime
        .with_chat(&second, |chat| chat.streaming = false)
        .unwrap();
    command(&mut app, "/close");
    assert_eq!(app.chat.as_ref().unwrap().id, first, "the one shown before");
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
    let temporary = app.chat.as_ref().unwrap().id.clone();
    assert_eq!(app.chat.as_ref().unwrap().view.name, None);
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
    app.handle_event(StreamEvent::Start {
        chat_id: first.clone(),
        turn: reply.clone(),
    });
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
    assert_eq!(app.chat.as_ref().unwrap().id, first);
    assert!(app.chat.as_ref().unwrap().inspector, "its state kept");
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
    app.handle_event(StreamEvent::Finished {
        chat_id: first.clone(),
        turn: kept,
    });
    assert!(app.live().is_none());
    assert_eq!(transcript(&app).last().unwrap(), "Once upon a time.");
}

#[test]
fn a_temporary_chat_is_deleted_on_close_and_on_switch() {
    let (mut app, _events) = start("temporary");
    command(&mut app, "/chat temp");
    let temporary = app.chat.as_ref().unwrap().id.clone();
    command(&mut app, "/close");
    assert!(matches!(
        app.runtime.chat_view(&temporary),
        Err(Error::ChatNotLoaded)
    ));
    assert!(!app.runtime.catalog().contains_key(&temporary));
    press(&mut app, &[KeyCode::Esc]);

    command(&mut app, "/chat temp");
    let temporary = app.chat.as_ref().unwrap().id.clone();
    let id = new_chat(&mut app);
    assert!(
        matches!(app.runtime.chat_view(&temporary), Err(Error::ChatNotLoaded)),
        "switching away deletes it"
    );
    assert!(app.parked.is_empty());
    command(&mut app, "/chat temp");
    let temporary = app.chat.as_ref().unwrap().id.clone();
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["User / Assistant"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.chat.as_ref().unwrap().id, id);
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
    assert_eq!(app.chat.as_ref().unwrap().id, first);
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

/// The time `seconds` before the application's wall clock.
fn ago(app: &App, seconds: i64) -> jiff::Timestamp {
    app.wall_now() - jiff::SignedDuration::from_secs(seconds)
}

/// Send each of `texts` from the composer, in order.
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
    let buffer = draw(app, 80, 24);
    let top = app.layout.dock_top();
    (top..top + app.layout.dock)
        .map(|y| row(&buffer, y))
        .collect()
}

/// The dock's rows' values.
fn dock_values(app: &App) -> Vec<String> {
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
        dock_values(&app),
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
    assert_eq!(dock_values(&app), ["minutes"]);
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

/// Listen on a loopback port, answering every request with `status` and `body`.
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

/// The chat's models listed by OpenRouter at the loopback `port`, the provider being
/// code-owned and so out of any config file's reach.
fn loopback_models(port: u16) -> ListModels {
    Box::new(move |runtime, id| {
        let mut config = runtime.config();
        let provider = (config.providers.iter_mut())
            .find(|provider| provider.key == ProviderKey::Openrouter)
            .unwrap();
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        let chat = runtime.with_chat(id, |chat| chat.clone())?;
        ashyo::runtime::Adapter::new(runtime, &chat, &config)?.list_models()
    })
}

/// The OpenRouter listing the picker is tested over.
const MODELS: &str = r#"{"data":[
    {"id":"test/model-1","name":"Model One","context_length":1000000,"top_provider":{"context_length":262144}},
    {"id":"openrouter/auto","name":"Auto Router"},
    {"id":"test/model-3","name":"Model Three","context_length":8192}
]}"#;

/// Put the shown chat on OpenRouter with `model`.
fn on_openrouter(app: &mut App, model: &str) {
    let id = app.chat.as_ref().unwrap().id.clone();
    let connection = json!({"model": model}).as_object().unwrap().clone();
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Openrouter)),
        connection_overrides: connection,
        ..SettingsPatch::default()
    };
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
        dock_values(&app),
        ["openrouter/auto"],
        "by name or id, any case"
    );
    ctrl(&mut app, 'a');
    type_text(&mut app, "model-");
    assert_eq!(dock_values(&app), ["test/model-1", "test/model-3"]);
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
    let chat = app.chat.as_ref().unwrap();
    assert_eq!(chat.status.model.as_deref(), Some("test/model-3"));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "model-", "the emptying a step");

    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Backspace]);
    command(&mut app, "/model");
    assert_eq!(dock_values(&app).len(), 3, "a bare /model opens it too");
    press(&mut app, &[KeyCode::Down]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none(), "esc closes it");
    assert_eq!(
        app.chat.as_ref().unwrap().status.model.as_deref(),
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
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        app.chat.as_ref().unwrap().status.model.as_deref(),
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
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice(NO_CHAT.to_owned()))
    );
    for text in ["/model", "/model test/model-1"] {
        command(&mut app, text);
        assert_eq!(
            take_report(&mut app),
            Some(Report::Notice(NO_CHAT.to_owned()))
        );
    }
    let id = new_chat(&mut app);
    ctrl(&mut app, 'p');
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("Choose a connection provider first.")
    );
    let local = SettingsPatch {
        connection_preset: Some(Some("Local".to_owned())),
        ..SettingsPatch::default()
    };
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
    let chat = app.chat.as_ref().unwrap();
    assert_eq!(chat.status.model.as_deref(), Some("some/unlisted-model"));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        row(&buffer, 23),
        "User / Assistant · openrouter/some/unlisted-model"
    );
    command(&mut app, "/model two words");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /model <id>".to_owned()))
    );
    assert_eq!(
        app.chat.as_ref().unwrap().status.model.as_deref(),
        Some("some/unlisted-model")
    );
}

// The turn tree.

/// The turn tree, the top box.
fn tree(app: &mut App) -> &mut Tree {
    match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => tree,
        _ => panic!("the turn tree is open"),
    }
}

/// The turn tree box's title row, and its window's rows up to the last drawn, as drawn at 120
/// by 30.
fn tree_box(app: &mut App) -> (String, Vec<String>) {
    let buffer = draw(app, 120, 30);
    let (_, title, window) = box_areas(buffer.area);
    let title = cells(&buffer, title.y, title.x, title.right())
        .trim_end()
        .to_owned();
    let mut rows: Vec<String> = (window.y..window.bottom())
        .map(|y| {
            cells(&buffer, y, window.x, window.right() - 1)
                .trim_end()
                .to_owned()
        })
        .collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    (title, rows)
}

/// The shown chat's leaf as the runtime holds it.
fn leaf(app: &App) -> Option<String> {
    let id = &app.chat.as_ref().unwrap().id;
    app.runtime.tree_view(id).unwrap().leaf
}

/// A chat forked twice, opened on its newest branch: a first question and answer, then the
/// second question with two answers, the older answer's branch left, then the other question
/// and its answer, where the conversation is. Returns the chat's id and its turns' ids, in the
/// order they were made.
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
    assert_eq!(fg_at(&buffer, x + 9, y + 1), Color::Reset, "the content");
    assert_eq!(fg_at(&buffer, x + 2, y + 2), P.muted, "the prefix");
    assert_eq!(fg_at(&buffer, x + 8, y + 3), P.assistant);
    assert_eq!(fg_at(&buffer, x + 2, y), P.muted, "the root");
    assert_eq!(fg_at(&buffer, x, y + 5), P.accent, "the marker");
    assert_eq!(buffer[(x + 30, y + 5)].bg, P.selected_bg, "the band");
    assert_eq!(buffer[(x + 30, y + 4)].bg, Color::Reset);

    press(&mut app, &[KeyCode::Right]);
    let (_, rows) = tree_box(&mut app);
    assert_eq!(
        rows[5..],
        ["❯ ▼ user: other question", "  • assistant: other answer"],
        "an opened turn in its own column"
    );

    let (_, rows) = {
        press(&mut app, &[KeyCode::Esc]);
        let chat = app.chat.as_ref().unwrap().id.clone();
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
    let chat = app.chat.as_ref().unwrap();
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

    // A switch while a generation runs stops it, and its outcome shows the path afresh rather
    // than putting its turn in the transcript.
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    assert_eq!(leaf(&app).as_ref(), Some(&turns[6]));
    assert!(app.chat.as_ref().unwrap().live.as_ref().unwrap().switched);
    let stray = app.runtime.turn_view(&id, &turns[3]).unwrap();
    app.handle_event(StreamEvent::Stopped {
        chat_id: id.clone(),
        turn: stray,
    });
    assert!(app.chat.as_ref().unwrap().live.is_none());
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
    assert_eq!(app.chat.as_ref().unwrap().id, id, "nothing forked");
    assert_eq!(take_report(&mut app), None);
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'f');
    assert!(app.boxes.is_empty(), "a fork closes the box");
    let fork = app.chat.as_ref().unwrap().id.clone();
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
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice(NO_CHAT.to_owned()))
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "no chat, no tree");
    forked_chat(&mut app);
    command(&mut app, "/tree now");
    assert_eq!(
        take_report(&mut app),
        Some(Report::Notice("usage: /tree".to_owned()))
    );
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
