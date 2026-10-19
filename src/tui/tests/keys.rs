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
fn a_search_is_edited_at_its_cursor_in_the_tree_the_picker_and_a_settings_list() {
    let (mut app, _events) = start("search-line");
    let more: Vec<String> = (0..40).map(|n| format!(r#"{{"id":"test/more-{n}","name":"Model More {n}"}}"#)).collect();
    app.list_models = loopback_models(serve(200, MODELS.replace("\n]}", &format!(",{}]}}", more.join(",")))));
    for n in 0..40 {
        saved_chat(&app, &format!("Tea {n}"));
    }
    let (id, _) = forked_chat(&mut app);
    for n in 0..40 {
        add_user_turn(&app, &id, &format!("first of many {n}"));
    }
    app.refresh();
    on_openrouter(&mut app, "test/model-3");
    let cursor = |app: &mut App| match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => tree.cursor,
        Some(Surface::Picker(picker)) => picker.cursor,
        _ => box_list(app).cursor,
    };
    let place = |app: &mut App| match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => (tree.cursor, tree.offset),
        Some(Surface::Picker(picker)) => (picker.cursor, picker.offset),
        _ => (box_list(app).cursor, box_list(app).offset),
    };
    let (none, control, alt, shift) =
        (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT);
    let edits = [
        (KeyCode::Left, none, "🔍 one two thre|e"),
        (KeyCode::Left, control, "🔍 one two |three"),
        (KeyCode::Left, alt, "🔍 one |two three"),
        (KeyCode::Home, none, "🔍 |one two three"),
        (KeyCode::Right, none, "🔍 o|ne two three"),
        (KeyCode::Right, control, "🔍 one| two three"),
        (KeyCode::Right, alt, "🔍 one two| three"),
        (KeyCode::Delete, none, "🔍 one two|three"),
        (KeyCode::Delete, control, "🔍 one two|"),
        (KeyCode::Char('u'), control, "🔍 one two| three"),
        (KeyCode::Delete, alt, "🔍 one two|"),
        (KeyCode::Char('u'), control, "🔍 one two| three"),
        (KeyCode::Backspace, none, "🔍 one tw| three"),
        (KeyCode::Backspace, control, "🔍 one | three"),
        (KeyCode::Backspace, alt, "🔍 | three"),
        (KeyCode::Char('a'), none, "🔍 a| three"),
        (KeyCode::End, none, "🔍 a three|"),
        (KeyCode::Left, shift, "🔍 a thre|e"),
        (KeyCode::Left, shift, "🔍 a thr|e{e}"),
        (KeyCode::Left, control | shift, "🔍 a |t{hree}"),
        (KeyCode::Right, shift, "🔍 a t|h{ree}"),
        (KeyCode::Char('X'), shift, "🔍 a tX|"),
        (KeyCode::Char('a'), control, "🔍 {a tX}|"),
        (KeyCode::Char('b'), none, "🔍 b|"),
        (KeyCode::Char('j'), control, "🔍 b|"),
        (KeyCode::Char('c'), none, "🔍 bc|"),
        (KeyCode::Char('h'), control, "🔍 b|"),
    ];
    let unmarked =
        |app: &mut App| -> Vec<String> { box_at(app, 120, 30).1.iter().map(|row| row.replace('❯', " ")).collect() };
    for (surface, word) in [("tree", "first"), ("picker", "tea"), ("model list", "model")] {
        match surface {
            "tree" => command(&mut app, "/tree"),
            "picker" => ctrl(&mut app, 's'),
            _ => {
                open_settings(&mut app, Category::Connection);
                select_row(&mut app, "Model", 0);
                press(&mut app, &[KeyCode::Enter]);
                settle(&mut app);
            }
        }
        type_text(&mut app, &format!("x{word}"));
        let nothing = unmarked(&mut app);
        press(&mut app, &[KeyCode::Home, KeyCode::Delete]);
        assert_eq!(search_row(&mut app, 120), format!("🔍 |{word}"), "{surface}: an edit at the start");
        let edited = unmarked(&mut app);
        assert_ne!(edited, nothing, "{surface}: an edit at the start narrows");
        press(&mut app, &[KeyCode::Esc]);
        type_text(&mut app, word);
        assert_eq!(unmarked(&mut app), edited, "{surface}: as typing it narrows");
        press(&mut app, &[KeyCode::Esc]);
        app.read_clipboard = Box::new(move || Ok(word.to_owned()));
        ctrl(&mut app, 'v');
        assert_eq!(unmarked(&mut app), edited, "{surface}: ctrl+v lands the tool's text and narrows as typing would");
        app.handle_input(Event::Paste("\n".to_owned()));
        assert_eq!(search_row(&mut app, 120), format!("🔍 {word} |"), "{surface}: a terminal paste, a newline a space");
        assert_eq!(unmarked(&mut app), edited, "{surface}: narrowed as typing it would");
        press(&mut app, &[KeyCode::Backspace]);
        press(&mut app, &[KeyCode::Up; 50]);
        press(&mut app, &[KeyCode::Left]);
        let held = format!("🔍 {}|{}", &word[..word.len() - 1], &word[word.len() - 1..]);
        assert_eq!((cursor(&mut app), search_row(&mut app, 120)), (0, held.clone()), "{surface}: up moves the rows");
        for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Up] {
            let before = place(&mut app);
            press(&mut app, &[code]);
            assert_eq!(search_row(&mut app, 120), held, "{surface}: {code:?} leaves the search");
            assert_ne!(place(&mut app), before, "{surface}: {code:?} moves the rows");
        }
        if surface == "tree" {
            for modifiers in [control, alt, shift] {
                chord(&mut app, KeyCode::End, modifiers);
                assert!(cursor(&mut app) > 40, "{modifiers:?} end: the last row");
                chord(&mut app, KeyCode::Home, modifiers);
                assert_eq!(cursor(&mut app), 0, "{modifiers:?} home: the first row");
                assert_eq!(search_row(&mut app, 120), held, "{modifiers:?} home and end leave the search");
            }
            press(&mut app, &[KeyCode::Esc]);
            type_text(&mut app, "one two three");
            for (code, modifiers, shown) in edits {
                chord(&mut app, code, modifiers);
                assert_eq!(search_row(&mut app, 120), shown, "{surface}: {modifiers:?} {code:?}");
            }
            press(&mut app, &[KeyCode::Esc]);
            let long = "one two three four five six seven eight nine ten ".repeat(4);
            type_text(&mut app, long.trim_end());
            let end = search_row(&mut app, 120);
            let tail = end.strip_prefix("🔍 …").and_then(|tail| tail.strip_suffix('|')).unwrap_or_default();
            assert!(!tail.is_empty() && long.trim_end().ends_with(tail), "{surface}: the end as before: {end}");
            press(&mut app, &[KeyCode::Home]);
            let start = search_row(&mut app, 120);
            assert!(
                start.starts_with("🔍 |one two") && start.ends_with('…'),
                "{surface}: scrolled to the start: {start}"
            );
            press(&mut app, &[KeyCode::End]);
            assert_eq!(search_row(&mut app, 120), end, "{surface}: and back");
            for _ in 0..3 {
                chord(&mut app, KeyCode::Left, control);
            }
            let back = search_row(&mut app, 120);
            assert_eq!(
                back.replace('|', ""),
                end.replace('|', ""),
                "{surface}: the window holds while the cursor is in it"
            );
            assert_ne!(back, end);
        }
        press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
        if surface == "model list" {
            press(&mut app, &[KeyCode::Esc]);
        }
        assert!(app.boxes.is_empty(), "{surface}: closed");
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
    let bottom = shown_transcript(&app).top;
    assert!(shown_transcript(&app).pinned && bottom > 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    assert_eq!((shown_transcript(&app).top, shown_transcript(&app).pinned), (bottom - 3, false));
    draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).top, bottom - 3, "the window holds its place");
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 23);
    assert_eq!(shown_transcript(&app).top, bottom, "the status row scrolls the transcript");
    for n in 0..9 {
        type_text(&mut app, &format!("line {n}"));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    let (top, bottom) = (app.layout.composer_top(), shown_transcript(&app).top);
    assert_eq!(app.composer_offset, 5);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 2);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (app.composer_offset, shown_transcript(&app).top),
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
    command(&mut app, "/chat");
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollDown, 0, 0);
    assert_eq!((picker(&mut app).offset, picker(&mut app).cursor), (3, 3), "a box scrolls wherever the pointer is");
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
    assert_eq!((app.focus, app.menu().is_some()), (Focus::Transcript, true), "tab opens the menu, taking no focus");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((app.focus, app.menu().is_some()), (Focus::Transcript, false), "ctrl+down never lands on it");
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
            "/disable",
            "/enable",
            "/goto",
            "/inspector",
            "/library",
            "/log",
            "/model",
            "/new",
            "/quit",
            "/rename",
            "/send",
            "/sendas",
            "/settings",
            "/sys",
            "/sysgen",
            "/tree"
        ]
    );
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(app.layout.dock, 10);
    assert_eq!(text_row(&buffer, top), "❯ chat       Open a chat, or start a temporary one");
    assert_eq!(text_row(&buffer, top + 6), "  inspector  Inspector: off");
    assert_eq!(
        (buffer[(0, top)].fg, buffer[(10, top)].bg, fg_at(&buffer, 13, top + 1)),
        (P.accent, P.selected_bg, P.muted),
        "the highlight's chevron and band, and a row's description muted"
    );
    assert_eq!(row(&buffer, app.layout.composer_top() + 1), "❯ /");
    press(&mut app, &[KeyCode::Down; 20]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 18, "the highlight stops at the end");
    type_text(&mut app, "set");
    assert_eq!(names(&app), ["/settings"], "typing narrows");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((composer(&app), names(&app)), ("/settings", vec!["/settings".to_owned()]), "tab completes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/settings", "esc closes and keeps the text");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(names(&app), ["/settings"], "an edit derives the dock again");
    replace(&mut app, "/t");
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))) && composer(&app).is_empty(), "enter runs the command");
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
    assert!(shown_chat(&app).temporary, "enter takes the value and sends");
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
    assert_eq!(argument_hint(COMMANDS, "/new "), None);
}

#[test]
fn a_message_number_list_is_the_union_of_its_numbers_and_ranges() {
    let numbers = |list: &str| message_numbers(list, 30).map(|numbers| numbers.into_iter().collect::<Vec<_>>());
    assert_eq!(numbers("7"), Ok(vec![7]));
    assert_eq!(numbers(" 5 - 3 ,9,3-4, 30"), Ok(vec![3, 4, 5, 9, 30]), "spaced, reversed and overlapping");
    for list in ["", "x", "3,", ",3", "3,,4", "1-2-3", "-3", "3-", "+3", "3 4", "1.5"] {
        assert_eq!(numbers(list), Err(Unnumbered::Malformed), "{list:?}");
    }
    let missing = |number: &str| Err(Unnumbered::Missing(number.to_owned()));
    assert_eq!(numbers("31"), missing("31"));
    assert_eq!(numbers("0-4"), missing("0"));
    assert_eq!(numbers("2,40-35,50"), missing("40"), "the first typed");
    assert_eq!(numbers("20-40"), missing("40"), "a range's end out of range");
    assert_eq!(numbers("99999999999999999999999"), missing("99999999999999999999999"));
    assert_eq!(numbers("40,x"), Err(Unnumbered::Malformed), "a malformed list before its numbers");
}

#[test]
fn ctrl_c_twice_quits_asks_while_streaming_or_editing_or_copies_text() {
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
    wait_until(&mut app, |app| app.quit);

    let (mut app, _events) = start("quit-edit");
    reply_chat(&mut app, "Answer.");
    mark(&mut app, 0);
    act(&mut app, "Edit");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    let question = |app: &mut App| row(&draw(app, 80, 24), app.layout.prompt_top() + 1);
    assert_eq!(question(&mut app), EDIT_QUIT_QUESTION, "an open message edit asks");
    set_live(&mut app, Generate::Send(String::new()));
    assert_eq!(question(&mut app), BOTH_QUIT_QUESTION);
    press(&mut app, &[KeyCode::Char('y')]);
    wait_until(&mut app, |app| app.quit);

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
fn a_termination_request_leaves_mid_stream_without_the_question() {
    let (mut app, _events) = start("terminate");
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    app.terminate();
    assert!(app.quit_prompt.is_none() && (app.quit || !app.saving.is_empty()), "straight to leaving, no question");
}

#[test]
fn esc_closes_one_thing_a_press_in_order() {
    let (mut app, _events) = start("esc");
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/tree");
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    assert!(app.dock.is_some() && app.composer.editor.selection().is_some());
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.composer.editor.selection().is_none() && app.dock.is_some(), "a selection first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/tree", "then the dock");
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
    let taken = [terminal::MOUSE_ON, "\x1b[?1049h", "\x1b[?2004h", "\x1b[?1004h"];
    assert!(taken.iter().all(|escape| entered.contains(escape)), "{entered:?}");
    let mut out = Vec::new();
    terminal::leave(&mut out, true).unwrap();
    let left = String::from_utf8(out).unwrap();
    let given = [terminal::MOUSE_OFF, "\x1b[?1049l", "\x1b[<1u", "\x1b[?1004l"];
    assert!(given.iter().all(|escape| left.contains(escape)), "{left:?}");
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
    wait_until(&mut app, |app| app.quit);
    drop(app);
    assert!(runtime.list_chats().iter().any(|entry| entry.meta.id == id));
    assert!(matches!(runtime.chat_view(&id), Err(Error::ChatNotLoaded)), "closed on the way out");
    let (mut app, _events) = start("shutdown-failure");
    let id = new_chat(&mut app);
    let chats = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/shutdown-failure/chats");
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with("Could not save User / Assistant: ") && app.chat().is_none(), "{message}");
    assert!(app.runtime.saving().contains(&id), "still unwritten");
    assert_eq!(app.shutdown(), Ok(()));
}

#[test]
fn the_exit_message_names_a_failed_close_before_the_failed_saves() {
    let closing = Error::ClosingWhileStreaming.to_string();
    let (mut app, _events) = start("exit-failures");
    let streaming = new_chat(&mut app);
    app.runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    new_chat(&mut app);
    app.leave();
    assert!(!app.quit, "the closed chat is saved first");
    app.handle_event(StreamEvent::Flushed { failures: vec!["Could not save Tea.".to_owned()] });
    assert_eq!(app.shutdown(), Err(format!("{closing}; Could not save Tea.")));
    let (mut app, _events) = start("exit-failures-unsaved");
    let streaming = new_chat(&mut app);
    app.runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    app.leave();
    assert!(app.quit, "no closed chat waits to be saved");
    app.runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    add_user_turn(&app, &streaming, "Hello.");
    let chats = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/exit-failures-unsaved/chats");
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with(&format!("{closing}; Could not save User / Assistant: ")), "{message}");
}

#[test]
fn a_quit_names_each_chat_until_it_is_saved() {
    let (mut app, _events) = start("quit-saving");
    let id = new_chat(&mut app);
    let empty = draw(&mut app, 80, 24);
    let y = row_of(&empty, "No messages yet.");
    let x = column_of(&row(&empty, y), "No messages yet.");
    command(&mut app, "/rename Tea");
    add_user_turn(&app, &id, "Hello.");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the write is waited on");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, y), format!("{}Saving Tea…", " ".repeat(x.into())));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&empty, x, y), "muted as the empty transcript is");
    wait_until(&mut app, |app| app.quit);
}

#[test]
fn quitting_while_a_send_gathers_its_metadata_exits_at_once() {
    let (mut app, _events) = start("quit-gathering");
    new_chat(&mut app);
    let (listener, _filling) = http::unanswering_listener();
    on_koboldcpp(&mut app, listener.local_addr().unwrap().port());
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
    for text in [
        "/rename",
        "/close",
        "/model",
        "/delete",
        "/disable",
        "/enable",
        "/goto",
        "/inspector",
        "/tree",
        "/send",
        "/sendas",
        "/sys",
        "/sysgen",
    ] {
        command(&mut app, text);
        assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty(), "{text}");
    }
    let first = new_chat(&mut app);
    assert!(app.boxes.is_empty() && shown_chat(&app).name.is_none(), "unnamed");
    for (text, usage) in [
        ("/new now", "usage: /new"),
        ("/close now", "usage: /close"),
        ("/chat nope", "usage: /chat [temp]"),
        ("/quit now", "usage: /quit"),
        ("/settings x", "usage: /settings"),
        ("/library x", "usage: /library"),
    ] {
        command(&mut app, text);
        assert_eq!(refused(&mut app).as_deref(), Some(usage));
    }
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(refused(&mut app), None);
    assert_eq!(shown_chat(&app).name.as_deref(), Some("Tea time"), "collapsed, and the transcript patched");
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Tea time");
    command(&mut app, "/rename    ");
    assert!(refused(&mut app).is_some(), "a name is required");
    let second = new_chat(&mut app);
    assert!(second != first && app.parked[0].chat.id == first, "the first left as it is");
    app.runtime.with_chat(&second, |chat| chat.streaming = true).unwrap();
    command(&mut app, "/close");
    assert!(refused(&mut app).is_some(), "streaming");
    assert_eq!(shown_chat(&app).id, second);
    app.runtime.with_chat(&second, |chat| chat.streaming = false).unwrap();
    command(&mut app, "/close");
    assert_eq!(shown_chat(&app).id, first, "the one shown before");

    command(&mut app, "/chat temp");
    assert!(shown_chat(&app).temporary);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    assert!(
        app.dock.as_ref().unwrap().rows.iter().all(|row| row.value != "/rename"),
        "the dock leaves /rename out on a temporary chat"
    );
    type_text(&mut app, "rename Tea");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /rename"), "typed anyway it is unknown");
    assert!(composer(&app).is_empty() && shown_chat(&app).name.is_none());
    command(&mut app, "/close");
    assert!(shown_chat(&app).id == first && app.parked.is_empty(), "closed, it is gone");
    command(&mut app, "/chat temp");
    let id = new_chat(&mut app);
    assert_eq!(app.parked.len(), 1, "switching away discards it");
    assert_eq!(app.parked[0].chat.id, first);

    let long = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    let offset = shown_transcript(&app).top;
    command(&mut app, "/inspector");
    set_live(&mut app, Generate::Send(String::new()));
    open_chat(&mut app, &id);
    assert!(app.live().is_none());
    draw(&mut app, 80, 24);
    assert_eq!(app.layout.activity, 0, "the activity row is the shown chat's");
    let reply = add_model_turn(&app, &long, "", "");
    app.handle_event(turn_event!(Start, &long, reply.clone()));
    app.handle_event(delta(&long, reply.id, "Once upon"));
    let parked = app.parked.iter().find(|session| session.chat.id == long).unwrap();
    assert_eq!(parked.chat.live.as_ref().unwrap().content, "Once upon", "it goes on");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit && app.quit_prompt.is_some(), "a generation in any chat asks");
    press(&mut app, &[KeyCode::Char('n')]);
    app.handle_event(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired });
    open_chat(&mut app, &long);
    let chat = shown_chat(&app);
    assert!(chat.id == long && chat.inspector, "its state kept");
    assert!(shown_transcript(&app).top == offset && !shown_transcript(&app).pinned, "its window kept");
    assert_shows(&mut app, "  Once upon");
    let parked = app.parked.iter().find(|session| session.chat.id == id).unwrap();
    assert_eq!(
        parked.chat.notes.last().map(|note| &note.report),
        Some(&Report::Failure("API key is required.".to_owned())),
        "a failure in a parked chat is its transcript's row"
    );
    let mut kept = reply;
    reword(&mut kept, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &long, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app).last().unwrap(), "Once upon a time.");
}

#[test]
fn each_chat_keeps_its_own_draft_handed_over_on_a_switch_a_pause_a_send_and_a_quit() {
    let (mut app, _events) = start("drafts");
    let draft = |app: &App, id: &str| app.runtime.with_chat(id, |chat| chat.draft.clone()).unwrap();
    let on_disk = app.runtime.create_chat(None);
    app.runtime.with_chat(&on_disk, |chat| chat.set_draft("Kept on disk.")).unwrap();
    app.runtime.close_chat(&on_disk).unwrap();
    app.runtime.flush();
    let first = app.runtime.create_chat(None);
    app.focus = Focus::Composer;
    type_text(&mut app, "Loose");
    open_chat(&mut app, &first);
    assert_eq!(composer(&app), "Loose", "an empty draft leaves the text typed with no chat shown");
    open_chat(&mut app, &on_disk);
    assert_eq!((composer(&app), draft(&app, &first).as_str()), ("Kept on disk.", "Loose"), "the chat left keeps it");
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "Kept on disk.", "nothing to undo across a switch");
    open_chat(&mut app, &first);
    type_text(&mut app, " end");
    app.tick();
    advance(999);
    app.tick();
    assert_eq!(draft(&app, &first), "Loose", "typing has not yet paused a second");
    advance(1);
    app.tick();
    assert_eq!(draft(&app, &first), "Loose end");
    connect(&mut app, &first);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(draft(&app, &first), "", "a send clears it");
    wait_until(&mut app, |app| app.live().is_none());
    type_text(&mut app, "Later.");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    wait_until(&mut app, |app| app.quit);
    let saved = Store::new(app.runtime.catalog_entry(&first).unwrap().path).open().unwrap();
    assert_eq!(saved.draft, "Later.", "a quit saves it");
}

#[test]
fn a_chat_that_cannot_be_created_leaves_the_shown_chat_and_nothing_behind() {
    let (mut app, _events) = start("create-failure");
    let shown = new_chat(&mut app);
    on_openrouter_defaults(&app);
    chmod_auth("create-failure", 0o644);
    for text in ["/new", "/chat temp"] {
        command(&mut app, text);
        assert_eq!(app.chat().map(|chat| &chat.id), Some(&shown), "{text} leaves the shown chat");
        let notice = app.notice.take();
        assert!(matches!(&notice, Some(Report::Failure(text)) if text.contains("permissions 0644")), "{notice:?}");
        assert!(shown_chat(&app).notes.is_empty() && app.parked.is_empty() && app.temporary.is_none());
    }
    assert!(matches!(app.runtime.discard_temporary_chat(""), Err(Error::ChatNotFound)), "no temporary chat is held");
    app.runtime.flush();
    command(&mut app, "/chat");
    assert_eq!(picker_rows(&mut app).len(), 1, "and no other chat is kept or saved");
}

#[test]
fn a_refusal_is_shown_unlogged_and_a_failure_logged_once() {
    let (mut app, _events) = start("failure-classification");
    errors_naming("");
    ctrl(&mut app, 'p');
    assert_eq!(failure(&mut app).as_deref(), Some(NO_CHAT));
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
    app.handle_event(StreamEvent::Refused { request, error: Error::Io { path: "inspection".into(), error: source } });
    failed(&mut app, "an inspection", "inspection: the disk is gone");
    command(&mut app, "/inspector");
    on_openrouter(&mut app, "test/model-1");
    app.list_models = loopback_models(serve(500, String::new()));
    command(&mut app, "/model");
    failed(&mut app, "/model", "Model listing failed.");
    assert!(app.dock.is_none());
}

#[test]
fn a_quit_waits_for_the_renames_queued_for_closed_chats() {
    let (mut app, _events) = start("quit-rewrites");
    saved_chat(&app, "Tea");
    app.runtime.rename_preset(Kind::Persona, "Ada", "Eve").unwrap();
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit, "the queued rename is written before the app quits");
    let saving: Vec<&str> = app.saving.iter().map(|(_, name)| name.as_str()).collect();
    assert_eq!(saving, ["Tea"]);
    wait_until(&mut app, |app| app.quit);
}
