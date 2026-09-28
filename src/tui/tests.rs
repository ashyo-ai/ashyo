//! The application at its seam: its state and key handling against a runtime prepared on a
//! temporary data directory, and its drawing through `ratatui`'s test backend. No terminal and
//! no network: a generation's events are fed to the application as the runtime sends them.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use ashyo::chat::{HumanMessage, Message, ModelMessage, Turn};
use ashyo::config::Kind;
use ashyo::provider::ModelProvider;
use ashyo::runtime::{Error, Paths, Runtime, StreamEvent};
use ashyo::view::{Control, TurnView};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use super::app::{
    Action, App, Command, Generate, Live, Modal, Screen, Status, model_provider_picker,
};
use super::chat::Focus;
use super::editor::Editor;
use super::field::{Field, Target};
use super::format::wrap;
use super::inspector::{Inspector, Itemization};
use super::library::Pane;
use super::settings::Tab;

fn config() -> serde_json::Value {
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

/// An application on a fresh runtime, and the sender of its stream events.
fn app(name: &str) -> (App, mpsc::Sender<StreamEvent>) {
    let (sender, receiver) = mpsc::channel();
    (App::new(runtime(name), receiver), sender)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, codes: &[KeyCode]) {
    for &code in codes {
        app.handle_key(key(code));
    }
}

fn char_keys(text: &str) -> Vec<KeyCode> {
    text.chars().map(KeyCode::Char).collect()
}

fn type_text(app: &mut App, text: &str) {
    press(app, &char_keys(text));
}

/// Clear the prompt's text and type `text` into it.
fn replace(app: &mut App, text: &str) {
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(app, text);
}

/// The screen as `app` draws it on a terminal of 120 by 40 cells, one line per row.
fn screen(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| super::render(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut lines = Vec::new();
    for y in 0..buffer.area.height {
        let line: String = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

fn assert_shows(app: &App, text: &str) {
    let screen = screen(app);
    assert!(screen.contains(text), "{text:?} not on screen:\n{screen}");
}

fn assert_hides(app: &App, text: &str) {
    let screen = screen(app);
    assert!(!screen.contains(text), "{text:?} on screen:\n{screen}");
}

fn error(app: &App) -> Option<&str> {
    match &app.status {
        Some(Status::Error(message)) => Some(message),
        _ => None,
    }
}

/// Open a new chat and seed it with the character's greetings through the settings screen.
fn chat_with_greetings(app: &mut App) -> String {
    press(app, &[KeyCode::Char('n'), KeyCode::Tab, KeyCode::Char('s')]);
    let Screen::Settings(settings) = app.screens.last_mut().unwrap() else {
        panic!("the settings are open");
    };
    settings.tab = Tab::Participants;
    app.refresh();
    select_row(app, "Preset", 1);
    press(app, &[KeyCode::Enter]);
    type_text(app, "Aria");
    press(app, &[KeyCode::Enter, KeyCode::Esc]);
    app.chat().unwrap().id.clone()
}

/// Put the settings or library cursor on the `nth` row labeled `label`, from 0.
fn select_row(app: &mut App, label: &str, nth: usize) {
    let (rows, cursor) = match app.screens.last_mut().unwrap() {
        Screen::Settings(settings) => (&settings.rows, &mut settings.cursor),
        Screen::Library(library) => (&library.rows, &mut library.cursor),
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
    let turns = &app.chat().unwrap().view.turns;
    turns
        .iter()
        .map(|turn| {
            turn.message
                .as_ref()
                .map_or_else(String::new, |m| m.content.clone())
        })
        .collect()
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
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(editor.text(), "hll\n");
    editor.handle_key(key(KeyCode::Home));
    editor.handle_key(key(KeyCode::Up));
    assert_eq!(editor.take(), "hll\n");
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
}

#[test]
fn home_lists_the_catalog_with_the_selected_chats_details() {
    let (mut app, _events) = app("home-list");
    let runtime = Arc::clone(&app.runtime);
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea party").unwrap();
    runtime.close_chat(&id).unwrap();
    app.refresh();
    assert_shows(&app, "Showing all 1 chat");
    assert_shows(&app, "Tea party");
    assert_shows(&app, "Selected chat");
    assert_shows(&app, "Character: Assistant");
    assert_shows(&app, "No message excerpt.");
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "nothing like it");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "No matching chats");
    assert_shows(&app, "Select a chat to view details.");
    press(&mut app, &[KeyCode::Char('/')]);
    replace(&mut app, "tea");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Showing all 1 matching chat");
    press(&mut app, &[KeyCode::Char('s'), KeyCode::Char('o')]);
    assert_shows(&app, "s Turns · o Ascending");
}

#[test]
fn home_creates_opens_renames_and_deletes_chats() {
    let (mut app, _events) = app("home-crud");
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(matches!(app.screens.last(), Some(Screen::Chat(_))));
    assert_shows(&app, "Untitled chat · Prompt inspector: Off");
    press(&mut app, &[KeyCode::Tab, KeyCode::Char('q')]);
    assert_eq!(app.screens.len(), 1);
    assert_shows(&app, "User / Assistant");
    press(&mut app, &[KeyCode::Char('r')]);
    type_text(&mut app, "Picnic");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), None);
    assert_shows(&app, "Picnic");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Picnic · Prompt inspector: Off");
    press(
        &mut app,
        &[KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('d')],
    );
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    press(&mut app, &[KeyCode::Char('n')]);
    assert_shows(&app, "Picnic");
    press(&mut app, &[KeyCode::Char('d'), KeyCode::Char('y')]);
    assert_shows(&app, "No chats");
    press(&mut app, &[KeyCode::Char('r')]);
    assert!(app.modal.is_none());
}

#[test]
fn temporary_chat_is_discarded_when_closed() {
    let (mut app, _events) = app("temporary");
    press(&mut app, &[KeyCode::Char('t')]);
    assert_shows(&app, "Temporary chat · Prompt inspector: Off");
    press(&mut app, &[KeyCode::Tab, KeyCode::Char('n')]);
    assert!(app.modal.is_none(), "a temporary chat is not renamed");
    press(&mut app, &[KeyCode::Char('q')]);
    assert_shows(&app, "No chats");
}

#[test]
fn transcript_shows_turns_and_swipes_through_alternates() {
    let (mut app, _events) = app("transcript-swipe");
    let id = chat_with_greetings(&mut app);
    assert!(matches!(app.screens.last(), Some(Screen::Chat(_))));
    assert_eq!(transcript(&app), ["Hi."]);
    assert_shows(&app, "#1 Aria");
    assert_shows(&app, "  Hi.");
    assert_shows(&app, "‹ 1/2 ›");
    assert_shows(&app, "x Delete swipe");
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&app, "  Hello.");
    assert_shows(&app, "‹ 2/2 ›");
    let swiped = &app.chat().unwrap().view.turns[0];
    assert_eq!(swiped, &app.runtime.turn_view(&id, &swiped.id).unwrap());
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(error(&app), Some("Choose a connection provider first."));
    press(&mut app, &[KeyCode::Left]);
    assert_shows(&app, "‹ 1/2 ›");
    press(&mut app, &[KeyCode::Char('x'), KeyCode::Char('y')]);
    assert_shows(&app, "  Hello.");
    assert_hides(&app, "‹ 1/2 ›");
    assert_hides(&app, "Delete swipe");
    assert_eq!(
        app.chat().unwrap().view.turns,
        app.runtime.chat_view(&id).unwrap().turns
    );
}

#[test]
fn composer_sends_or_reports_why_it_cannot() {
    let (mut app, _events) = app("composer");
    press(&mut app, &[KeyCode::Char('n')]);
    type_text(&mut app, "Hello there");
    assert_shows(&app, "Hello there");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), Some("Choose a connection provider first."));
    assert_shows(&app, "Choose a connection provider first.");
    assert_eq!(app.chat().unwrap().composer.text(), "Hello there");
    assert_shows(&app, "No messages yet.");
}

#[test]
fn transcript_edits_toggles_moves_and_deletes_turns() {
    let (mut app, _events) = app("transcript-turns");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "first");
    add_user_turn(&app, &id, "second");
    app.perform(Action::OpenChat(id.clone()));
    assert_eq!(transcript(&app), ["first", "second"]);
    press(&mut app, &[KeyCode::Tab, KeyCode::Home]);
    assert_eq!(app.chat().unwrap().focus, Focus::Transcript);
    press(&mut app, &[KeyCode::Char('e')]);
    type_text(&mut app, " edited");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "  first edited");
    assert_shows(&app, "*");
    press(&mut app, &[KeyCode::Char('t')]);
    assert_shows(&app, "· Disabled");
    let toggled = &app.chat().unwrap().view.turns[0];
    assert!(!toggled.enabled);
    assert_eq!(toggled, &app.runtime.turn_view(&id, &toggled.id).unwrap());
    press(&mut app, &[KeyCode::Char('t')]);
    assert_hides(&app, "· Disabled");
    press(&mut app, &[KeyCode::Char('J')]);
    let view = app.runtime.chat_view(&id).unwrap();
    let contents: Vec<_> = (view.turns.iter())
        .map(|turn| turn.message.as_ref().unwrap().content.clone())
        .collect();
    assert_eq!(contents, ["second", "first edited"]);
    assert_eq!(transcript(&app), contents);
    assert_eq!(app.chat().unwrap().view.turns, view.turns);
    assert_eq!(app.chat().unwrap().cursor, 1);
    press(&mut app, &[KeyCode::Char('n')]);
    replace(&mut app, "Tea  time");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Tea time · Prompt inspector: Off");
    press(&mut app, &[KeyCode::Char('d'), KeyCode::Char('y')]);
    assert_hides(&app, "first edited");
    assert_eq!(transcript(&app), ["second"]);
    press(&mut app, &[KeyCode::Char('v'), KeyCode::Char(' ')]);
    assert_shows(&app, "1 selected.");
    assert_shows(&app, "Enter Delete 1 message");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "No messages yet.");
    assert!(app.chat().unwrap().selection.is_none());
}

#[test]
fn a_streamed_reply_shows_its_deltas_until_it_finishes() {
    let (mut app, events) = app("streaming");
    press(&mut app, &[KeyCode::Char('n')]);
    let chat_id = app.chat().unwrap().id.clone();
    app.live = Some(Live::new(chat_id.clone(), Generate::Send(String::new())));
    assert_shows(&app, "Esc Stop generation");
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
    assert_shows(&app, "#1 Assistant");
    assert_shows(&app, "  Once upon a time");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(error(&app), Some("Chat is not streaming."));
    assert!(app.live.as_ref().unwrap().stopping);
    assert_shows(&app, "Stopping generation");
    events
        .send(StreamEvent::Failed {
            chat_id: chat_id.clone(),
            error: Error::ApiKeyRequired,
        })
        .unwrap();
    app.drain_events();
    assert!(app.live.is_none());
    assert_eq!(error(&app), Some("API key is required."));
    assert_hides(&app, "Once upon a time");
    app.live = Some(Live::new(chat_id.clone(), Generate::Send(String::new())));
    app.handle_event(StreamEvent::Discarded {
        chat_id: chat_id.clone(),
        turn: None,
    });
    assert!(app.live.is_none());
    assert_shows(&app, "No messages yet.");
}

#[test]
fn a_sent_reply_is_patched_in_from_its_events_without_reading_the_chat() {
    let (mut app, events) = app("send-events");
    press(&mut app, &[KeyCode::Char('n')]);
    let id = app.chat().unwrap().id.clone();
    app.live = Some(Live::new(id.clone(), Generate::Send("Hi.".to_owned())));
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
    press(&mut app, &[KeyCode::Char('p'), KeyCode::Char('p')]);
    assert_hides(&app, "Unseen.");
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
    assert_shows(&app, "#2 Assistant");
    assert_shows(&app, "  Once upon a time.");
    assert_eq!(transcript(&app), ["Hi."]);
    reply.message.as_mut().unwrap().content = "Once upon a time.".to_owned();
    app.handle_event(StreamEvent::Finished {
        chat_id: id.clone(),
        turn: reply,
    });
    assert!(app.live.is_none());
    assert_eq!(transcript(&app), ["Hi.", "Once upon a time."]);
    assert_eq!(app.chat().unwrap().view.turns[1].index, 1);
    assert_hides(&app, "Unseen.");
}

#[test]
fn a_swipe_shows_its_preview_and_puts_the_outcomes_turn_in_place() {
    let (mut app, _events) = app("swipe-events");
    let id = chat_with_greetings(&mut app);
    let greetings = app.chat().unwrap().view.turns[0].clone();
    let mut preview = greetings.clone();
    preview.message_count = 3;
    preview.active_message = Some(2);
    preview.message.as_mut().unwrap().content = String::new();
    app.live = Some(Live::new(id.clone(), Generate::Swipe(greetings.id.clone())));
    assert_shows(&app, "‹ 3/3 ›");
    app.handle_event(StreamEvent::Start {
        chat_id: id.clone(),
        turn: preview.clone(),
    });
    app.handle_event(delta(&id, &greetings.id, "Howdy."));
    assert_shows(&app, "  Howdy.");
    assert_shows(&app, "‹ 3/3 ›");
    assert_eq!(transcript(&app), ["Hi."]);
    app.handle_event(StreamEvent::Discarded {
        chat_id: id.clone(),
        turn: Some(greetings.clone()),
    });
    assert!(app.live.is_none());
    assert_shows(&app, "‹ 1/2 ›");
    assert_hides(&app, "Howdy.");
    app.live = Some(Live::new(id.clone(), Generate::Swipe(greetings.id.clone())));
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
    assert!(app.live.is_none());
    assert_eq!(transcript(&app), ["Howdy."]);
    assert_shows(&app, "‹ 3/3 ›");
}

#[test]
fn a_continue_appends_its_deltas_to_the_shown_message() {
    let (mut app, _events) = app("continue-events");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Go on.");
    let continued = add_model_turn(&app, &id, "  It was late.  ", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    app.live = Some(Live::new(
        id.clone(),
        Generate::Continue(continued.id.clone()),
    ));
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
    let model = app.chat().unwrap().view.turns[1].message.clone().unwrap();
    assert_eq!(model.model.unwrap().content_duration, 0.5);
    assert_shows(&app, "  It was late. The dawn lingered.");
    let shown = app.runtime.turn_view(&id, &continued.id).unwrap();
    assert_eq!(shown.message.unwrap().content, "  It was late.  ");
}

#[test]
fn editing_reasoning_patches_the_turn_from_the_operations_return() {
    let (mut app, _events) = app("edit-reasoning");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Answer.", "Hmm.");
    app.perform(Action::OpenChat(id.clone()));
    press(&mut app, &[KeyCode::Tab, KeyCode::Char('R')]);
    replace(&mut app, "Thought it through.");
    press(&mut app, &[KeyCode::Enter, KeyCode::Char('z')]);
    assert_eq!(error(&app), None);
    assert_shows(&app, "    Thought it through.");
    let turn = &app.chat().unwrap().view.turns[0];
    assert_eq!(turn, &app.runtime.turn_view(&id, &turn.id).unwrap());
}

#[test]
fn settings_set_reset_and_save_values_through_the_patch() {
    let (mut app, _events) = app("settings");
    press(
        &mut app,
        &[KeyCode::Char('n'), KeyCode::Tab, KeyCode::Char('s')],
    );
    assert_shows(&app, "Connection");
    assert_shows(&app, "No unsaved changes.");
    assert_shows(&app, "Provider: No provider selected");
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "Local");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), None);
    assert_shows(&app, "Preset: Local");
    assert_shows(&app, "Provider: KoboldCPP");
    assert_shows(&app, "Protocol: Text Completions");
    assert_shows(&app, "Port: 5002");
    assert_shows(&app, "min 1 · max 65535 · step 1");
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "5003");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "* Port: 5003");
    assert_shows(&app, "Inherits: 5002");
    assert_shows(&app, "1 unsaved change.");
    press(&mut app, &[KeyCode::Char('u')]);
    assert_shows(&app, "No unsaved changes.");
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&app, "Preset (Text Completions)");
    select_row(&mut app, "Temperature", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "abc");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "\"abc\" is not a number.");
    replace(&mut app, "9");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        error(&app),
        Some("Temperature must be between 0.0 and 2.0.")
    );
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "0.7");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "* Temperature: 0.7");
    assert_shows(&app, "Default: 1.0");
    press(&mut app, &[KeyCode::Char('s')]);
    assert_eq!(error(&app), Some("No preset is selected."));
    press(&mut app, &[KeyCode::Char('a')]);
    replace(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.status, Some(Status::Info("Saved as Warm.".to_owned())));
    assert_shows(&app, "Preset: Warm");
    assert_shows(&app, "  Temperature: 0.7");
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
    assert_shows(&app, "Switching to None will discard the current changes");
    press(&mut app, &[KeyCode::Char('s')]);
    assert_shows(&app, "Preset: None");
    assert_shows(&app, "No unsaved changes.");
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
    assert_shows(&app, "Preset: Warmer");
    press(&mut app, &[KeyCode::Char('x'), KeyCode::Char('y')]);
    assert_shows(&app, "Preset: None");
    assert_shows(&app, "No saved presets.");
}

#[test]
fn settings_select_participants_and_override_their_descriptions() {
    let (mut app, _events) = app("participants");
    chat_with_greetings(&mut app);
    press(&mut app, &[KeyCode::Char('s')]);
    let Screen::Settings(settings) = app.screens.last_mut().unwrap() else {
        panic!("the settings are open");
    };
    settings.tab = Tab::Participants;
    app.refresh();
    assert_shows(&app, "Preset: Aria");
    select_row(&mut app, "Description", 1);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Her, today.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "* Description: Her, today.");
    assert_shows(&app, "Preset: Her.");
    press(&mut app, &[KeyCode::Char('x')]);
    assert_shows(&app, "Delete Aria?");
    assert_shows(&app, "Chats using this character will switch to Assistant.");
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Char('x')]);
    assert_eq!(error(&app), Some("Cannot delete the default persona."));
}

#[test]
fn prompt_tab_edits_the_system_prompt_and_the_template_in_the_library() {
    let (mut app, _events) = app("prompt");
    press(
        &mut app,
        &[
            KeyCode::Char('n'),
            KeyCode::Tab,
            KeyCode::Char('s'),
            KeyCode::Tab,
        ],
    );
    assert_shows(&app, "Context template");
    assert_hides(&app, "Instruct template");
    select_row(&mut app, "System prompt", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "Be terse.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "* System prompt: Be terse.");
    assert_shows(&app, "1 unsaved change.");
    press(&mut app, &[KeyCode::Char('u')]);
    assert_hides(&app, "Be terse.");
    select_row(&mut app, "Trim spaces", 0);
    let before = app.runtime.config().context_templates.clone();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), None);
    assert_ne!(app.runtime.config().context_templates, before);
}

#[test]
fn library_creates_edits_renames_and_deletes_items() {
    let (mut app, _events) = app("library");
    press(&mut app, &[KeyCode::Char('L')]);
    assert_shows(&app, "Connection presets");
    assert_shows(&app, "Local");
    let Screen::Library(library) = app.screens.last_mut().unwrap() else {
        panic!("the library is open");
    };
    library.kind = 6;
    app.refresh();
    assert_shows(&app, "Personas");
    press(&mut app, &[KeyCode::Char('n')]);
    type_text(&mut app, "Bob");
    press(&mut app, &[KeyCode::Enter]);
    let Screen::Library(library) = app.screens.last().unwrap() else {
        panic!("the library is open");
    };
    assert_eq!(library.name().map(String::as_str), Some("Bob"));
    press(&mut app, &[KeyCode::Right, KeyCode::Right]);
    select_row(&mut app, "Description", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "A builder.");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Description: A builder.");
    press(&mut app, &[KeyCode::Char('r')]);
    replace(&mut app, "Robert");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Robert");
    press(&mut app, &[KeyCode::Char('x')]);
    assert_shows(&app, "Delete this item?");
    press(&mut app, &[KeyCode::Char('y')]);
    assert!(
        !app.runtime
            .config()
            .item_names(ashyo::config::Kind::Persona)
            .contains(&"Robert".to_owned())
    );
    let Screen::Library(library) = app.screens.last_mut().unwrap() else {
        panic!("the library is open");
    };
    assert_eq!(library.pane, Pane::Fields);
    library.kind = 7;
    library.pane = Pane::Items;
    app.refresh();
    press(&mut app, &[KeyCode::Char('i')]);
    type_text(&mut app, "/nonexistent/card.png");
    press(&mut app, &[KeyCode::Enter]);
    assert!(error(&app).unwrap().starts_with("/nonexistent/card.png: "));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(app.screens.len(), 1);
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
    let command = match app.screens.last_mut().unwrap() {
        Screen::Settings(settings) => settings.handle_key(m),
        Screen::Library(library) => library.handle_key(m),
        _ => panic!("no rows"),
    };
    let Command::Do(Action::PickModelProvider(field)) = command else {
        panic!("m does not pick a model provider");
    };
    app.modal = Some(model_provider_picker(field, providers).unwrap());
}

/// Clear the prompt's two lines of text, its cursor at the end.
fn clear_two_lines(app: &mut App) {
    let clear_line = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    app.handle_key(clear_line);
    press(app, &[KeyCode::Backspace]);
    app.handle_key(clear_line);
}

#[test]
fn the_model_provider_picker_appends_a_provider_in_the_settings() {
    let (mut app, _events) = app("model-provider-picker-settings");
    press(
        &mut app,
        &[KeyCode::Char('n'), KeyCode::Tab, KeyCode::Char('s')],
    );
    select_row(&mut app, "Provider", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "OpenRouter");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "  Model providers: Any provider");
    assert_shows(&app, "m Add provider · Enter edits one per line");
    select_row(&mut app, "Model providers", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "* Model providers: chutes");
    pick_model_provider(&mut app, listed_providers());
    assert_shows(&app, "AtlasCloud · atlas-cloud");
    assert_hides(&app, "Chutes · chutes");
    type_text(&mut app, "name");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), None);
    let id = app.chat().unwrap().id.clone();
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
    assert_shows(&app, "* Model providers: chutes");
    assert_shows(&app, "    nameless");
    press(&mut app, &[KeyCode::Enter]);
    clear_two_lines(&mut app);
    type_text(&mut app, "nameless");
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    type_text(&mut app, "chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), json!(["nameless", "chutes"]));
    press(&mut app, &[KeyCode::Enter]);
    clear_two_lines(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), json!([]));
    assert_shows(&app, "  Model providers: Any provider");
}

#[test]
fn the_model_provider_picker_appends_a_provider_in_the_library() {
    let (mut app, _events) = app("model-provider-picker-library");
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    app.runtime
        .save_library_object(
            Kind::Connection,
            None,
            "Router",
            values.as_object().unwrap(),
        )
        .unwrap();
    press(
        &mut app,
        &[KeyCode::Char('L'), KeyCode::Right, KeyCode::Down],
    );
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&app, "Model providers: Any provider");
    select_row(&mut app, "Model providers", 0);
    pick_model_provider(&mut app, listed_providers());
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(error(&app), None);
    let listed = |app: &App| {
        let config = app.runtime.config();
        let preset = (config.connection_presets.iter())
            .find(|preset| preset.name == "Router")
            .unwrap();
        preset.model_providers.clone()
    };
    assert_eq!(listed(&app), ["chutes"]);
    assert_shows(&app, "Model providers: chutes");
    pick_model_provider(&mut app, listed_providers());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listed(&app), ["chutes", "atlas-cloud"]);
    let field = Field::new(
        Target::Connection("model_providers"),
        Control::ModelProviderPicker,
        json!(["atlas-cloud", "chutes", "nameless"]),
    );
    let Err(message) = model_provider_picker(field, listed_providers()) else {
        panic!("a full list offers a provider to add");
    };
    assert_eq!(message, "Nothing left to add.");
}

#[test]
fn inspector_shows_the_prompt_until_it_is_sent_or_canceled() {
    let (mut app, _events) = app("inspector");
    press(
        &mut app,
        &[KeyCode::Char('n'), KeyCode::Tab, KeyCode::Char('p')],
    );
    assert_shows(&app, "Prompt inspector: On");
    press(&mut app, &[KeyCode::Tab]);
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), Some("Choose a connection provider first."));
    let inspection = json!({
        "provider": "koboldcpp",
        "protocol": "text_completions",
        "model": "tiny",
        "kind": "text_completions_prompt",
        "artifact": "<|user|>Hi<|assistant|>"
    });
    let inspector =
        Inspector::new(&inspection.to_string(), Generate::Send("Hi".to_owned())).unwrap();
    app.screens.push(Screen::Inspector(inspector));
    assert_shows(&app, "Prompt inspector: Text Completions");
    assert_shows(&app, "KoboldCPP · tiny");
    assert_shows(&app, "<|user|>Hi<|assistant|>");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(error(&app), Some("Choose a connection provider first."));
    assert!(matches!(app.screens.last(), Some(Screen::Inspector(_))));
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.screens.last(), Some(Screen::Chat(_))));
}

#[test]
fn itemization_reads_back_a_message_or_says_none_was_recorded() {
    let (mut app, _events) = app("itemization");
    chat_with_greetings(&mut app);
    press(&mut app, &[KeyCode::Char('i')]);
    assert_shows(&app, "Prompt itemization");
    assert_shows(&app, "Not recorded");
    assert_shows(&app, "Nothing to show for this message.");
    press(&mut app, &[KeyCode::Esc]);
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
             "eviction_label": "Eviction: On overflow", "estimate": {"value": 4}}
        ]
    });
    let itemization = Itemization::new(&itemization.to_string()).unwrap();
    app.screens.push(Screen::Itemization(itemization));
    assert_shows(&app, "Request: Send");
    assert_shows(&app, "Chat history (3): 1,000 tokens (83%)");
    assert_shows(&app, "  Persona description: 200");
    assert_shows(&app, "Total tokens in prompt: 1,200");
    assert_shows(&app, "Remaining: 2,800");
    assert_shows(&app, "Used: 1,200 tokens (30%)");
    assert_shows(&app, "Evicted messages (2): 1,500 tokens");
    assert_shows(&app, "  Evicted oldest-first to fit the context budget.");
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&app, "▸ Chat Message Hello there · 4 tokens");
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&app, "Chat history · Eviction: On overflow");
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&app, "the prompt");
}

#[test]
fn quitting_closes_the_open_chat() {
    let (mut app, _events) = app("quit");
    press(&mut app, &[KeyCode::Char('n')]);
    let runtime = Arc::clone(&app.runtime);
    let id = app.chat().unwrap().id.clone();
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.quit);
    drop(app);
    assert!(runtime.catalog().contains_key(&id));
    assert!(matches!(runtime.chat_view(&id), Err(Error::ChatNotLoaded)));
}

#[test]
fn shutdown_returns_a_failure_to_close_the_chat_for_main_to_report() {
    let (mut app, _events) = app("shutdown-failure");
    press(&mut app, &[KeyCode::Char('n')]);
    let id = app.chat().unwrap().id.clone();
    let chats =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/shutdown-failure/chats");
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.contains(&id), "{message}");
    assert!(app.chat().is_none());
    assert_eq!(app.shutdown(), Ok(()));
}
