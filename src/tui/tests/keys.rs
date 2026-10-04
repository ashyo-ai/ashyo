use super::*;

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
fn the_editor_steps_over_and_deletes_a_cluster_whole() {
    let heart = "\u{2665}\u{FE0F}";
    let mut editor = Editor::new(format!("a{heart}b"));
    for code in [KeyCode::Home, KeyCode::Right, KeyCode::Right] {
        editor.handle_key(key(code));
    }
    assert_eq!((editor.cursor(), editor.place(80, editor.cursor())), (1 + heart.len(), (0, 3)));
    editor.handle_key(key(KeyCode::Backspace));
    assert_eq!((editor.text(), editor.cursor()), ("ab", 1));
    let mut editor = Editor::new(format!("a{heart}b"));
    for code in [KeyCode::Home, KeyCode::Right, KeyCode::Delete] {
        editor.handle_key(key(code));
    }
    assert_eq!(editor.text(), "ab");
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
        "scroll by a page: the completion dock, the focused settings or library list, the prompt inspector or prompt itemization box, the composer once it holds more rows than it shows, or the transcript"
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
fn shutdown_closes_the_open_chat_or_reports_the_failure() {
    let (mut app, _events) = start("quit");
    let id = new_chat(&mut app);
    let runtime = Arc::clone(&app.runtime);
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(app.quit);
    drop(app);
    assert!(runtime.list_chats().iter().any(|entry| entry.meta.id == id));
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
fn a_quit_names_each_chat_until_its_journal_is_merged() {
    let (mut app, _events) = start("quit-merging");
    let id = new_chat(&mut app);
    let empty = draw(&mut app, 80, 24);
    let y = row_of(&empty, "No messages yet.");
    let x = column_of(&row(&empty, y), "No messages yet.");
    command(&mut app, "/rename Tea");
    add_user_turn(&app, &id, "Hello.");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the merge is waited on");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, y), format!("{}Saving Tea…", " ".repeat(x.into())));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&empty, x, y), "muted as the empty transcript is");
    wait_until(&mut app, |app| app.quit);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/quit-merging/chats").join(&id);
    assert!(!dir.join("journal.jsonl").exists());
    let turns = Bundle::read(&dir).unwrap().turns;
    assert_eq!(turns.last().unwrap().alternates[0].content(), "Hello.");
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
    wait_until(&mut app, |app| app.quit);
    let started = Instant::now();
    assert_eq!(app.shutdown(), Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1), "shut down in {:?}", started.elapsed());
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
