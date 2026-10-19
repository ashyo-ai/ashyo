use std::any::Any;
use std::cell::Cell;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ashyo::chat::{HumanMessage, LABEL_LIMIT, Message, ModelMessage, Spot, Store, Timing, TreeViewKind, Turn};
use ashyo::config::{Backend, ChatSortBy, ColorScheme, Config, ContextRow, Kind, PromptPostProcessing, Protocol};
use ashyo::context::{
    self, Budget, Collector, Estimate, Eviction, EvictionRun, Item, ItemizationStatus, ItemizedPrompt, Method, Origin,
    Overview, OverviewCategory, OverviewChild, OverviewKey, Plan, Presentation, PromptBudget, RequestType, Snapshot,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, OutletFeed, Role};
use ashyo::provider::ModelProvider;
use ashyo::provider::{codex, koboldcpp, llamacpp, openai_compatible, openrouter};
use ashyo::runtime::{Answer, Error, Paths, Preview, Previewed, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::transport::{EndpointReport, Request, Status, TransportStatus};
use ashyo::view::{ContextUsage, Control, Loading, Number, TurnView};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::app::{
    Action, App, Awaiting, Command, Failure, Focus, Generate, ListModels, Listing, Live, REFRESHED_CHATS, Report,
    Transcript, VIEWED_TREES,
};
use super::board::{
    ACCOUNT_DELETION, ADD_ACCOUNT, Board, CANCEL_LOGIN, Content, DELETE_ENTRY, LINED_ROWS, LOG_IN_BROWSER,
    LOG_IN_DEVICE, LOG_OUT, List, Mode as BoardMode, NAME_REQUIRED, NOTHING_TO_ADD,
};
use super::chat::{self, EDIT_HINT};
use super::clipboard;
use super::commands::{
    COMMANDS, Command as SlashCommand, Kind as ArgumentKind, Unnumbered, argument_hint, message_numbers,
};
use super::completion::{self, Source};
use super::editor::Editor;
use super::field::{Field, Target};
use super::format::{self, width, wrap, wrap_ranges};
use super::frame::{BOTH_QUIT_QUESTION, EDIT_QUIT_QUESTION, Layout, QUIT_QUESTION};
use super::input::{NO_CHAT, OPENING, SAVING};
use super::inspector::{Inspector, Itemization, View as ItemizationView};
use super::library::{DELETE_ITEM, EMPTY, Library, NEW_ITEM};
use super::markdown::{Flags, Rendering};
use super::picker::{EXPORT, IMPORT, Mode, Row};
use super::popup::Popup;
use super::reader::FITTED_PROMPTS;
use super::scroll::MARKER_WIDTH;
use super::session::Session;
use super::settings::{
    CARD_INSERTS_SYSTEM_PROMPT, CARD_REPLACES_SYSTEM_PROMPT, CATEGORIES, Category, FIRST_RUN, Login, NO_ACCOUNT,
    Settings,
};
use super::surface::Surface;
use super::terminal;
use super::text_editor::{ANSWERS, CLOSING, KEYS, SELECTED_KEYS, TextEditor};
use super::theme::{self, P, palette};
use super::tree::{DRAWN_ROWS, LAID_TREES, LINEAGES, LOWERED_TEXTS, Tree};
use support::staging::{self, STUB_ACCOUNT, loopback_openrouter_config, stage_stub_account};
use support::transcript::{model_message, tail_turn_id};
use support::{http, port};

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

fn runtime_with(name: &str, config: impl Into<Option<Value>>) -> Arc<Runtime> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join("tui").join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        credentials_file: root.join("auth.json"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    if let Some(config) = config.into() {
        fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
        fs::write(&paths.config_file, config.to_string()).unwrap();
    }
    Arc::new(port::offline(Runtime::prepare(paths).unwrap()))
}

fn launch(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    launch_on(runtime_with(name, config()))
}

fn launch_on(runtime: Arc<Runtime>) -> (App, mpsc::Sender<StreamEvent>) {
    ashyo::text::set_locale(Some("en-US"));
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
    app.notify = Arc::new(|_| Ok(()));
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

fn open_chat(app: &mut App, id: &str) {
    app.perform(Action::OpenChat(id.to_owned()));
    opened(app);
}

fn opened(app: &mut App) {
    wait_until(app, |app| app.opening.is_empty());
}

fn shown_chat(app: &App) -> &super::chat::Chat {
    app.chat().expect("a chat is shown")
}

fn shown_chat_mut(app: &mut App) -> &mut super::chat::Chat {
    app.chat_mut().expect("a chat is shown")
}

fn shown_transcript(app: &App) -> &Transcript {
    app.transcript().expect("a chat is shown")
}

fn shown_session(app: &App) -> &Session {
    app.shown.as_ref().expect("a chat is shown")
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
    let (_, title, _) = app.box_areas();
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
    app.runtime.flush();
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
    app.pending.values().any(|awaiting| !matches!(awaiting, Awaiting::Login(_)))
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
    app.chat_mut().and_then(|chat| chat.notes.pop()).map(|note| note.report)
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
    assert_eq!(take_report(app), None, "a refusal next to its input is no notice");
    let board = match app.boxes.last() {
        Some(Surface::Board(board)) => board.refusal.clone(),
        Some(_) => None,
        None => app.refusal.clone(),
    };
    board.or_else(|| popup(app)?.error.clone())
}

fn board(app: &mut App) -> &mut Board {
    match app.boxes.last_mut() {
        Some(Surface::Board(board)) => board,
        _ => panic!("neither the settings nor the library is open"),
    }
}

fn content<C: Content>(surface: &Surface) -> Option<&C> {
    match surface {
        Surface::Board(board) => (&*board.content as &dyn Any).downcast_ref(),
        _ => None,
    }
}

fn settings(app: &mut App) -> &mut Settings {
    (&mut *board(app).content as &mut dyn Any).downcast_mut().expect("the settings are open")
}

fn library(app: &mut App) -> &mut Library {
    (&mut *board(app).content as &mut dyn Any).downcast_mut().expect("the library is open")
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
    CATEGORIES[board(app).category]
}

fn select_row(app: &mut App, label: &str, nth: usize) {
    let board = board(app);
    board.on_rows = true;
    let found = (board.rows.iter().enumerate())
        .filter(|(_, row)| row.label == label && !row.is_heading())
        .nth(nth)
        .unwrap_or_else(|| panic!("no row {label:?}"))
        .0;
    board.cursor = found;
}

fn set_field(app: &mut App, label: &str, nth: usize, text: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    replace(app, text);
    press(app, &[KeyCode::Enter]);
}

fn write_field(app: &mut App, label: &str, nth: usize, text: &str) {
    select_row(app, label, nth);
    press(app, &[KeyCode::Enter]);
    replace(app, text);
    ctrl(app, 's');
}

fn written(app: &mut App) -> &mut TextEditor {
    match board_mode(app) {
        BoardMode::Text(text) => text,
        _ => panic!("the text editor is open"),
    }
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
    let row = (board(app).rows.iter().filter(|row| row.label == label && !row.is_heading()).nth(nth))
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
    &mut board(app).mode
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

fn search_row(app: &mut App, columns: u16) -> String {
    let buffer = draw(app, columns, 30);
    let window = app.box_content().0;
    let (from, y) = (window.y..window.bottom())
        .flat_map(|y| (window.x..window.right()).map(move |x| (x, y)))
        .find(|&(x, y)| buffer[(x, y)].symbol() == "🔍")
        .expect("a search row");
    let (mut shown, mut selected) = (String::new(), false);
    for x in (from..window.right()).filter(|&x| x == from || width(buffer[(x - 1, y)].symbol()) < 2) {
        let cell = &buffer[(x, y)];
        if (cell.bg == P.selection) != selected {
            selected = !selected;
            shown.push(if selected { '{' } else { '}' });
        }
        if cell.modifier.contains(Modifier::REVERSED) {
            shown.push('|');
        }
        shown.push_str(cell.symbol());
    }
    if selected {
        shown.push('}');
    }
    shown.trim_end().to_owned()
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
    board(app).actions().iter().map(|act| act.label()).collect()
}

fn tail_view(app: &App, id: &str) -> TurnView {
    let turn = app.runtime.with_chat(id, |chat| tail_turn_id(chat)).unwrap();
    app.runtime.turn_view(id, turn).unwrap()
}

fn add_turn(app: &App, id: &str, message: impl FnOnce(&ashyo::chat::Chat) -> Message) -> TurnView {
    staging::add_turn(&app.runtime, id, message);
    tail_view(app, id)
}

fn add_user_turn(app: &App, id: &str, content: &str) -> TurnView {
    staging::add_user_turn(&app.runtime, id, content);
    tail_view(app, id)
}

fn add_model_turn(app: &App, id: &str, content: &str, reasoning: &str) -> TurnView {
    add_turn(app, id, |chat| {
        let mut message = model_message(chat, content);
        message.reasoning = Arc::new(reasoning.into());
        Message::Model(Box::new(message))
    })
}

fn said(turn: &mut TurnView) -> &mut Message {
    let at = usize::from(turn.active_message.expect("the turn shows a message"));
    &mut Arc::make_mut(&mut turn.turn).alternates[at]
}

fn reword(turn: &mut TurnView, content: &str) {
    let content = Arc::new(content.into());
    match said(turn) {
        Message::Human(message) => message.content = content,
        Message::Model(message) => message.content = content,
    }
}

macro_rules! turn_event {
    ($variant:ident, $chat_id:expr, $turn:expr $(, $field:ident: $value:expr)*) => {
        StreamEvent::$variant { chat_id: $chat_id.to_owned(), turn: $turn $(, $field: $value)* }
    };
}

fn delta(chat_id: &str, turn_id: Uuid, content: &str) -> StreamEvent {
    StreamEvent::Delta {
        chat_id: chat_id.to_owned(),
        turn_id,
        content: content.to_owned(),
        reasoning: String::new(),
        timing: Timing { content_duration: 0.5, ..Timing::default() },
    }
}

fn transcript(app: &App) -> Vec<String> {
    let turns = &shown_chat(app).turns;
    turns.iter().map(|turn| turn.active().map_or_else(String::new, |message| message.content().to_owned())).collect()
}

fn chat_with_turns(app: &mut App, count: usize) -> String {
    let id = app.runtime.create_chat(None);
    for n in 0..count {
        add_user_turn(app, &id, &format!("message {n}"));
    }
    open_chat(app, &id);
    id
}

fn reply_chat(app: &mut App, content: &str) -> String {
    let id = app.runtime.create_chat(None);
    add_model_turn(app, &id, content, "");
    open_chat(app, &id);
    id
}

fn composer(app: &App) -> &str {
    app.composer.text()
}

fn fg_at(buffer: &Buffer, x: u16, y: u16) -> Color {
    buffer[(x, y)].fg
}

fn mark(app: &mut App, index: usize) {
    app.set_focus(Focus::Transcript);
    shown_chat_mut(app).mark = Some(index);
}

fn mark_at_top(app: &mut App, index: usize) {
    mark(app, index);
    let (session, look, visible) = app.session().expect("a chat is shown");
    session.lay_out(&look, visible);
    let blocks = &session.transcript.blocks;
    let start = blocks.start(session.chat.block_at(blocks, index).unwrap());
    session.place_window(start, &look, visible);
}

fn popup(app: &App) -> Option<&Popup> {
    match app.boxes.last() {
        Some(surface) => surface.popup(),
        None => app.menu().map(|menu| &menu.popup),
    }
}

fn highlighted(app: &App) -> Option<String> {
    popup(app).and_then(|popup| popup.items.get(popup.cursor).cloned())
}

fn offered(app: &mut App) -> Vec<String> {
    app.set_focus(Focus::Transcript);
    press(app, &[KeyCode::Tab]);
    let items = popup(app).map(|popup| popup.items.clone()).unwrap_or_default();
    press(app, &[KeyCode::Esc]);
    items
}

fn act(app: &mut App, label: &str) {
    app.set_focus(Focus::Transcript);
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
    let port = port::closed_port();
    let patch = settings_patch!(
        connection_preset: Some(Some("Local".to_owned())),
        connection_overrides: Map::from_iter([("port".to_owned(), json!(port))]),
    );
    app.runtime.update_chat_settings(id, &patch).unwrap();
    app.refresh();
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

fn synthetic_inputs() -> Inputs {
    Inputs {
        provider: koboldcpp::KEY,
        model: Some("tiny".into()),
        protocol: Protocol::TextCompletions,
        samplers: Vec::new(),
        routing: Vec::new(),
        base_url: None,
        extra_fields: Vec::new(),
        instruct_template: None,
        instruct: None,
        rows: Vec::new(),
        example_separator: String::new(),
        chat_start: String::new(),
        squash_system_messages: false,
        prompt_post_processing: PromptPostProcessing::None,
        persona: String::new(),
        character: String::new(),
        prefix_outlets: Vec::new(),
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
    let mut snapshot =
        Snapshot::from_plan(Plan::new(Vec::new()), synthetic_inputs(), None, RequestType::Completion, None);
    let dragons = context::EvictedEntry { header: "Lore (early) · Dragons".to_owned(), estimate: 120 };
    let lore = EvictionRun {
        kind: context::RejectionKind::EvictedLore,
        count: 1,
        estimate_sum: 120,
        strategy: context::EvictionStrategy::Priority,
        entries: vec![dragons],
        ..EvictionRun::default()
    };
    snapshot.plan.rejected = vec![EvictionRun { count: 2, estimate_sum: 1500, ..EvictionRun::default() }, lore];
    let skipped = |label: &str, reason| context::SkippedEntry {
        book: "World".to_owned(),
        entry: 3,
        kind: CandidateKind::LoreLate,
        label: label.to_owned(),
        reason,
    };
    snapshot.lore.skipped = vec![
        skipped("Wyverns", context::SkipReason::OverBudget { budget: 1920 }),
        skipped("Bells", context::SkipReason::DelayedUntilRecursion { level: 1 }),
        skipped("Ships", context::SkipReason::DelayedUntilRecursion { level: 2 }),
        skipped("Fog", context::SkipReason::FailedRoll(context::Roll { roll: 71, probability: 30 })),
        skipped("Mist", context::SkipReason::LostGroup { group: "Weather".to_owned(), winner: "Rain".to_owned() }),
        skipped("Ember", context::SkipReason::OnCooldown { remaining: 3 }),
        skipped("Gale", context::SkipReason::Delayed { messages: 10 }),
        context::SkippedEntry {
            kind: CandidateKind::LoreOutlet,
            ..skipped("Lost", context::SkipReason::OutletUnused { name: "Nowhere".to_owned() })
        },
        context::SkippedEntry {
            kind: CandidateKind::LoreOutlet,
            ..skipped("Nameless", context::SkipReason::NoOutletName)
        },
        context::SkippedEntry {
            kind: CandidateKind::LoreAfterExamples,
            ..skipped("Duel", context::SkipReason::ExamplesNotInPrompt)
        },
    ];
    let rain = Candidate {
        source_id: Some("World".to_owned()),
        provenance: context::Provenance {
            collector: Collector::LoreBook,
            trigger: context::Trigger::Matched { key: "rain".to_owned(), found_in: None },
            groups: Vec::new(),
            roll: Some(context::Roll { roll: 23, probability: 30 }),
        },
        ..candidate(CandidateKind::LoreLate, "Rain falls.", 3)
    };
    let category = |key, total, count, children| OverviewCategory { key, total, count: Some(count), children };
    ItemizedPrompt {
        snapshot,
        artifact: "the prompt".to_owned(),
        overview: Overview {
            total: 1200,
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
        budget: Some(PromptBudget {
            budget: Budget::new(4512, 512, 0),
            used: 1200,
            remaining: 2800,
            over: false,
            lore: Some(context::LoreBudget { used: 340, budget: 1920 }),
        }),
        items: vec![
            Item {
                candidate: candidate(CandidateKind::ChatMessage, "Hello there", 4),
                presentation: presentation("Chat Message", Origin::ChatHistory, Eviction::Overflow),
            },
            Item {
                candidate: Candidate {
                    outlets: vec![OutletFeed {
                        name: "Trophies".to_owned(),
                        book: "World".to_owned(),
                        entry: 5,
                        label: "Medal".to_owned(),
                    }],
                    ..candidate(CandidateKind::SystemPrompt, "Be kind.", 3)
                },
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
            Item {
                candidate: rain,
                presentation: presentation("Lore (late) · Rain", Origin::LoreBook, Eviction::Overflow),
            },
        ],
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

fn view(app: &mut App) -> ItemizationView {
    match app.boxes.last() {
        Some(Surface::Itemization(itemization)) => itemization.view,
        _ => panic!("the itemization is open"),
    }
}

fn library_kind(app: &mut App) -> Kind {
    let category = board(app).category;
    library(app).kinds[category].key
}

fn highlight_kind(app: &mut App, kind: Kind) {
    press(app, &[KeyCode::Left]);
    let count = library(app).kinds.len();
    for _ in 0..count {
        press(app, &[KeyCode::Up]);
    }
    for _ in 0..count {
        if library_kind(app) == kind {
            break;
        }
        press(app, &[KeyCode::Down]);
    }
    assert_eq!(library_kind(app), kind);
    press(app, &[KeyCode::Right]);
}

fn shown(app: &mut App) -> String {
    let category = board(app).category;
    library(app).shown[category].clone().unwrap_or_default()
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

fn listed_providers() -> Vec<ModelProvider> {
    [("atlas-cloud", "AtlasCloud"), ("chutes", "Chutes"), ("nameless", "nameless")]
        .into_iter()
        .map(|(id, name)| ModelProvider { id: id.to_owned(), name: name.to_owned() })
        .collect()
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

fn serve(status: u16, body: String) -> u16 {
    http::serve(move |_, _| (status, body.clone())).0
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
    let (port, _) = http::serve(move |path, _| {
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
        let config = loopback_openrouter_config(runtime, port);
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

const SETTINGS: &str = concat!("Settings — ", env!("ASHYO_VERSION"));

const MODELS: &str = r#"{"data":[
    {"id":"test/model-1","name":"Model One","context_length":1000000,"top_provider":{"context_length":262144}},
    {"id":"openrouter/auto","name":"Auto Router"},
    {"id":"test/model-3","name":"Model Three","context_length":8192}
]}"#;

fn chmod_auth(test: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui").join(test).join("auth.json");
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

fn on_openrouter(app: &mut App, model: &str) {
    let id = shown_chat(app).id.clone();
    stage_stub_account(&app.runtime);
    let connection = json!({"model": model, "account": STUB_ACCOUNT}).as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
}

fn on_openrouter_defaults(app: &App) {
    stage_stub_account(&app.runtime);
    let account = Map::from_iter([("account".to_owned(), json!(STUB_ACCOUNT))]);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: account);
    app.runtime.update_defaults(&patch).unwrap();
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

fn forked_chat(app: &mut App) -> (String, Vec<Uuid>) {
    let id = app.runtime.create_chat(None);
    let mut turns = Vec::new();
    let user = |app: &App, text: &str| add_user_turn(app, &id, text).id;
    let model = |app: &App, text: &str| add_model_turn(app, &id, text, "").id;
    turns.push(user(app, "first question"));
    turns.push(model(app, "first answer"));
    turns.push(user(app, "second question"));
    turns.push(model(app, "second answer"));
    app.runtime.switch_leaf(&id, Some(&Spot::owned(turns[2]))).unwrap();
    turns.push(model(app, "second answer again"));
    app.runtime.switch_leaf(&id, Some(&Spot::owned(turns[1]))).unwrap();
    turns.push(user(app, "other question"));
    turns.push(model(app, "other answer"));
    open_chat(app, &id);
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
    let (_, _, window) = app.box_areas();
    (rows.iter().zip(window.y + 1..))
        .map(|(row, y)| {
            let name = row.chars().position(|c| c.is_alphabetic() || c == '[').unwrap() as u16;
            let last = row.chars().count() as u16 - 1;
            (fg_at(&buffer, window.x + name, y), fg_at(&buffer, window.x + last, y) == P.muted)
        })
        .collect()
}

enum After {
    Cursor(usize),
    Rows(&'static [&'static str]),
    Len(usize),
    View(TreeViewKind),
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

fn reach(buffer: &Buffer, text: &str, last: bool) -> (u16, u16) {
    let y = row_of(buffer, text);
    let x = column_of(&row(buffer, y), text);
    (if last { x + text.chars().count() as u16 - 1 } else { x }, y)
}

#[derive(Clone, Copy, Default)]
struct Figures {
    content_tokens: Option<u32>,
    completion_tokens: u32,
    reasoning_tokens: u32,
    content_duration: f64,
    reasoning_duration: f64,
    received: Option<f64>,
}

fn queued() -> ashyo::chat::Timestamp {
    ashyo::chat::Timestamp::from_jiff("2026-03-04T09:05:07Z".parse::<jiff::Timestamp>().unwrap()).unwrap()
}

fn add_figured_turn(app: &App, id: &str, figures: Figures) {
    add_turn(app, id, |chat| {
        let mut message = ModelMessage::new(chat, &Config::default());
        message.content = Arc::new("Answer.".into());
        message.provider = Some("koboldcpp".into());
        message.model = Some("m".into());
        message.time_created = queued();
        message.content_tokens = figures.content_tokens;
        message.completion_tokens = figures.completion_tokens;
        message.reasoning_tokens = figures.reasoning_tokens;
        message.timing = Timing {
            content_duration: figures.content_duration,
            reasoning_duration: figures.reasoning_duration,
            reply_received_time: figures.received.map(|seconds| {
                ashyo::chat::Timestamp::from_jiff(queued().jiff() + jiff::SignedDuration::from_secs_f64(seconds))
                    .unwrap()
            }),
        };
        Message::Model(Box::new(message))
    });
}

fn figured_chat(app: &mut App, figures: Figures) -> String {
    let id = app.runtime.create_chat(None);
    add_figured_turn(app, &id, figures);
    open_chat(app, &id);
    id
}

fn card_rows(app: &App) -> Vec<String> {
    (all_rows(app).iter()).map(|row| super::format::spans_text(&row.line.spans)).collect()
}

fn header(app: &App) -> String {
    card_rows(app)[0].clone()
}

fn participant_and_time(app: &App) -> (String, String) {
    let message = shown_chat(app).turns[0].active().unwrap();
    (message.participant().to_owned(), super::format::time(message.time_created()))
}

fn timing_stamp(timestamp: ashyo::chat::Timestamp) -> String {
    let zoned = timestamp.jiff().to_zoned(jiff::tz::TimeZone::system());
    let (month, day, year) = (zoned.month(), zoned.day(), zoned.year());
    format!("{month:02}/{day:02}/{year} {}", zoned.strftime("%I:%M:%S%P"))
}

const MEASURED: &str = "Reading formats center the prose at measures, so a long line of said text wraps where the \
                        standard puts it, never at the far edge of a wide terminal screen.";

fn measured_chat(app: &mut App) {
    app.ui.show_message_timestamps = false;
    let id = app.runtime.create_chat(None);
    add_user_turn(app, &id, "Hello.");
    add_user_turn(app, &id, MEASURED);
    open_chat(app, &id);
    to_transcript(app);
}

fn measured_rows(x: usize, measure: usize) -> Vec<String> {
    (wrap(MEASURED, measure).iter())
        .map(|line| format!("{}┃    {line}", " ".repeat(x - 5)).trim_end().to_owned())
        .collect()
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
    let noted = |login: &Option<Login>| login.as_ref().is_some_and(|login| login.note.is_some());
    wait_until(app, |app| {
        app.boxes.last().and_then(content::<Settings>).is_some_and(|settings| noted(&settings.login))
    });
}

fn wait_for_login_end(app: &mut App) {
    wait_until(app, |app| {
        app.boxes.last().and_then(content::<Settings>).is_some_and(|settings| settings.login.is_none())
    });
}

fn entry_text(app: &mut App) -> Option<String> {
    board(app).current().and_then(|row| row.entry.as_ref()).map(|entry| entry.text.clone())
}

fn drawn_rows(app: &mut App) -> Vec<String> {
    let (_, rows) = picker_box(app);
    rows.iter().filter_map(|row| row.split('│').nth(1)).map(|row| row.trim_end().to_owned()).collect()
}

fn add_long_turns(app: &App, id: &str, turns: std::ops::Range<usize>) {
    for n in turns {
        add_model_turn(app, id, &format!("Turn {n} opens.\n\nIt goes on.\n\nIt closes."), &format!("Thinks {n}."));
    }
}

fn long_chat(app: &mut App, count: usize) -> String {
    let id = app.runtime.create_chat(None);
    add_long_turns(app, &id, 0..count);
    open_chat(app, &id);
    id
}

fn costs(app: &mut App, width: u16, height: u16) -> (usize, usize) {
    let wraps = super::chat::WRAPPED_BODIES.with(Cell::get);
    let rendered = blocks_rendered(|| {
        draw(app, width, height);
    });
    (rendered, super::chat::WRAPPED_BODIES.with(Cell::get) - wraps)
}

fn turn_id(app: &App, said: &str) -> Uuid {
    let turns = &shown_chat(app).turns;
    let turn = turns.iter().find(|turn| turn.active().is_some_and(|message| message.content().contains(said)));
    turn.unwrap_or_else(|| panic!("no turn says {said:?}")).id
}

fn fenced_chat(app: &mut App, count: usize) {
    let id = app.runtime.create_chat(None);
    for n in 0..count {
        add_user_turn(app, &id, &format!("Turn {n} opens.\n\n```\ncode\n```\n\nIt closes."));
    }
    open_chat(app, &id);
}

fn find(app: &mut App, query: &str) {
    press(app, &[KeyCode::Char('/')]);
    type_text(app, query);
    press(app, &[KeyCode::Enter]);
}

fn window_blocks(app: &mut App) -> usize {
    let scheme = app.scheme();
    let (session, look, visible) = app.session().expect("a chat is shown");
    let mut shown: Vec<usize> = session.window(&look, visible, scheme).iter().map(|((at, _), ..)| *at).collect();
    shown.dedup();
    shown.len()
}

#[test]
fn each_test_stages_its_own_runtime_directory() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tui/tests");
    let mut names = Vec::new();
    let helpers = ["start", "launch", "runtime_with"];
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let source = fs::read_to_string(&path).unwrap();
        let definitions: Vec<_> = helpers
            .iter()
            .filter_map(|helper| {
                let at = source.find(&format!("\nfn {helper}("))?;
                Some(at..at + source[at..].find("\n}\n")?)
            })
            .collect();
        for helper in helpers {
            let call = format!("{helper}(");
            for (at, _) in source.match_indices(&call) {
                let before = source[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                    || definitions.iter().any(|definition| definition.contains(&at))
                {
                    continue;
                }
                let name = source[at + call.len()..].strip_prefix('"').and_then(|rest| rest.split_once('"'));
                let line = source[..at].matches('\n').count() + 1;
                let shown = source[at..].lines().next().unwrap();
                let (name, _) = name.unwrap_or_else(|| {
                    panic!("{}:{line}: {shown} names its runtime directory with no string literal", path.display())
                });
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    let mut shared: Vec<&String> = names.windows(2).filter(|pair| pair[0] == pair[1]).map(|pair| &pair[0]).collect();
    shared.dedup();
    assert!(shared.is_empty(), "tests sharing a runtime directory race on it: {shared:?}");
}

#[path = "../../../tests/support"]
mod support {
    #[path = "codex.rs"]
    pub(crate) mod codex_support;
    pub(crate) mod http;
    pub(crate) mod json;
    pub(crate) mod port;
    pub(crate) mod scratch;
    pub(crate) mod staging;
    pub(crate) mod transcript;
}

mod files;
#[path = "format.rs"]
mod formats;
mod inspector;
mod keys;
mod library;
mod logs;
mod picker;
mod settings;
mod text_editor;
mod transcript;
mod tree;
