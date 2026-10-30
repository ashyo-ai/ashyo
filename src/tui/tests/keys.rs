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
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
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
fn enter_with_alt_or_with_shift_and_another_modifier_breaks_no_line() {
    let (shift, control, alt) = (KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT);
    let mut editor = Editor::default();
    for modifiers in [alt, alt | shift, control | shift] {
        editor.handle_key(KeyEvent::new(KeyCode::Enter, modifiers));
        assert_eq!(editor.text(), "", "{modifiers:?}");
    }
}

#[test]
fn ctrl_j_with_another_modifier_held_breaks_no_line() {
    let mut editor = Editor::default();
    for held in [KeyModifiers::SHIFT, KeyModifiers::SUPER, KeyModifiers::META] {
        editor.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL | held));
        assert_eq!(editor.text(), "", "{held:?}");
    }
}

#[test]
fn a_letter_held_with_super_hyper_or_meta_types_nothing() {
    let mut editor = Editor::default();
    for held in [KeyModifiers::SUPER, KeyModifiers::HYPER, KeyModifiers::META] {
        assert_eq!((editor.handle_key(KeyEvent::new(KeyCode::Char('j'), held)), editor.text()), (None, ""), "{held:?}");
    }
}

#[test]
fn ctrl_h_deletes_only_as_the_backspace_of_a_terminal_without_the_enhanced_protocol() {
    let ctrl_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
    let mut editor = Editor::new("ab");
    assert_eq!((editor.handle_key(ctrl_h), editor.text()), (None, "ab"), "ctrl+h is no edit of its own");
    let read = |enhanced| terminal::received(Event::Key(ctrl_h), enhanced);
    assert_eq!(read(false), Event::Key(key(KeyCode::Backspace)), "a plain terminal sends backspace as ctrl+h");
    assert_eq!(read(true), Event::Key(ctrl_h), "an enhanced terminal tells them apart");
}

#[test]
fn alt_backspace_sent_as_ctrl_alt_h_reads_as_alt_backspace_without_the_enhanced_protocol() {
    let ctrl_alt_h = Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL | KeyModifiers::ALT));
    let alt_backspace = Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(terminal::received(ctrl_alt_h, false), alt_backspace, "a plain terminal's alt+backspace");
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
fn the_composer_undoes_every_step_back_to_its_first_without_splitting_a_character() {
    let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
    let redo = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
    let mut composer = Composer::default();
    for c in "a ".repeat(600).chars() {
        composer.handle_key(key(KeyCode::Char(c)));
    }
    composer.handle_key(key(KeyCode::Home));
    composer.step_key(&undo);
    assert_eq!(composer.editor.cursor(), 1198, "undo puts the cursor where the step began");
    for _ in 1..600 {
        composer.step_key(&undo);
    }
    assert_eq!(composer.text(), "", "six hundred steps undo back to the first");
    for _ in 0..600 {
        composer.step_key(&redo);
    }
    assert_eq!((composer.text().len(), composer.editor.cursor()), (1200, 1200), "redo to where the last step ended");
    for (typed, why) in [('è', "a first byte in common"), ('©', "a last byte in common")] {
        composer.replace("é".to_owned());
        composer.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        composer.handle_key(key(KeyCode::Char(typed)));
        composer.step_key(&undo);
        assert_eq!(composer.text(), "é", "{why}");
        composer.step_key(&redo);
        assert_eq!(composer.text(), typed.to_string(), "{why}");
    }
}

fn assert_edits_its_search(app: &mut App, surface: &str, word: &'static str) -> String {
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
    let unmarked =
        |app: &mut App| -> Vec<String> { box_at(app, 120, 30).1.iter().map(|row| row.replace('❯', " ")).collect() };
    type_text(app, &format!("x{word}"));
    let nothing = unmarked(app);
    press(app, &[KeyCode::Home, KeyCode::Delete]);
    assert_eq!(search_row(app, 120), format!("🔍 |{word}"), "{surface}: an edit at the start");
    let edited = unmarked(app);
    assert_ne!(edited, nothing, "{surface}: an edit at the start narrows");
    press(app, &[KeyCode::Esc]);
    type_text(app, word);
    assert_eq!(unmarked(app), edited, "{surface}: as typing it narrows");
    press(app, &[KeyCode::Esc]);
    let all = unmarked(app);
    ctrl(app, 'v');
    assert_eq!((unmarked(app), app.capture.clone()), (all.clone(), None), "{surface}: ctrl+v reads no clipboard");
    if surface == "picker" {
        app.handle_input(Event::Paste(word.to_owned()));
        assert_eq!(unmarked(app), all, "picker: no paste reaches the filter");
        type_text(app, &format!("{word} "));
    } else {
        app.handle_input(Event::Paste(format!("{word}\n")));
        let shown = search_row(app, 120);
        assert_eq!(shown, format!("🔍 {word} |"), "{surface}: a terminal paste, a newline a space");
        assert_eq!(unmarked(app), edited, "{surface}: narrowed as typing it would");
    }
    press(app, &[KeyCode::Backspace]);
    press(app, &[KeyCode::Up; 50]);
    press(app, &[KeyCode::Left]);
    let held = format!("🔍 {}|{}", &word[..word.len() - 1], &word[word.len() - 1..]);
    assert_eq!((cursor(app), search_row(app, 120)), (0, held.clone()), "{surface}: up moves the rows");
    for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Up] {
        let before = place(app);
        press(app, &[code]);
        assert_eq!(search_row(app, 120), held, "{surface}: {code:?} leaves the search");
        assert_ne!(place(app), before, "{surface}: {code:?} moves the rows");
    }
    held
}

#[test]
fn a_search_is_edited_at_its_cursor_in_the_tree() {
    let (mut app, _events) = start();
    let (id, _) = forked_chat(&mut app);
    for n in 0..40 {
        add_user_turn(&app, &id, &format!("first of many {n}"));
    }
    app.refresh();
    command(&mut app, "/tree");
    let held = assert_edits_its_search(&mut app, "tree", "first");
    let (none, control, alt, shift) =
        (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT);
    for modifiers in [control, alt, shift] {
        chord(&mut app, KeyCode::End, modifiers);
        assert!(tree(&mut app).cursor > 40, "{modifiers:?} end: the last row");
        chord(&mut app, KeyCode::Home, modifiers);
        assert_eq!(tree(&mut app).cursor, 0, "{modifiers:?} home: the first row");
        assert_eq!(search_row(&mut app, 120), held, "{modifiers:?} home and end leave the search");
    }
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "one two three");
    let edits = [
        (KeyCode::Left, none, "🔍 one two thre|e"),
        (KeyCode::Left, alt, "🔍 one two |three"),
        (KeyCode::Home, none, "🔍 |one two three"),
        (KeyCode::Right, none, "🔍 o|ne two three"),
        (KeyCode::Right, control, "🔍 one| two three"),
        (KeyCode::Right, alt, "🔍 one two| three"),
        (KeyCode::Delete, none, "🔍 one two|three"),
        (KeyCode::Delete, alt, "🔍 one two|"),
        (KeyCode::Backspace, none, "🔍 one tw|"),
        (KeyCode::Backspace, alt, "🔍 one |"),
        (KeyCode::Char('a'), none, "🔍 one a|"),
        (KeyCode::End, none, "🔍 one a|"),
        (KeyCode::Left, shift, "🔍 one |a"),
        (KeyCode::Left, shift, "🔍 one| {a}"),
        (KeyCode::Right, shift, "🔍 one |a"),
        (KeyCode::Char('X'), shift, "🔍 one X|"),
        (KeyCode::Char('a'), control, "🔍 {one X}|"),
        (KeyCode::Char('b'), none, "🔍 b|"),
        (KeyCode::Char('j'), control, "🔍 b|"),
        (KeyCode::Char('c'), none, "🔍 bc|"),
    ];
    for (code, modifiers, shown) in edits {
        chord(&mut app, code, modifiers);
        assert_eq!(search_row(&mut app, 120), shown, "{modifiers:?} {code:?}");
    }
    press(&mut app, &[KeyCode::Esc]);
    let long = "one two three four five six seven eight nine ten ".repeat(4);
    type_text(&mut app, long.trim_end());
    let end = search_row(&mut app, 120);
    let tail = end.strip_prefix("🔍 …").and_then(|tail| tail.strip_suffix('|')).unwrap_or_default();
    assert!(!tail.is_empty() && long.trim_end().ends_with(tail), "the end as before: {end}");
    press(&mut app, &[KeyCode::Home]);
    let start = search_row(&mut app, 120);
    assert!(start.starts_with("🔍 |one two") && start.ends_with('…'), "scrolled to start: {start}");
    press(&mut app, &[KeyCode::End]);
    assert_eq!(search_row(&mut app, 120), end, "and back");
    for _ in 0..3 {
        chord(&mut app, KeyCode::Left, control);
    }
    let back = search_row(&mut app, 120);
    assert_eq!(back.replace('|', ""), end.replace('|', ""), "window holds while cursor is in it");
    assert_ne!(back, end);
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "closed");
}

#[test]
fn a_search_is_edited_at_its_cursor_in_the_picker() {
    let (mut app, _events) = start();
    for n in 0..20 {
        saved_chat(&app, &format!("Tea {n}"));
    }
    ctrl(&mut app, 's');
    assert_edits_its_search(&mut app, "picker", "tea");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "closed");
}

#[test]
fn a_search_is_edited_at_its_cursor_in_a_settings_list() {
    let (mut app, _events) = start();
    let more = (0..40).map(|n| model(&format!("test/more-{n}"), &format!("Model More {n}"), None));
    app.list_models = listing(models().into_iter().chain(more).collect());
    forked_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Model");
    settle(&mut app);
    assert_edits_its_search(&mut app, "model list", "model");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "closed");
}

#[test]
fn a_terminal_too_small_shows_the_notice_and_holds_keys() {
    let (mut app, _events) = start();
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
    let (mut app, _events) = start();
    for n in 0..15 {
        saved_chat(&app, &format!("Chat {n}"));
    }
    ctrl(&mut app, 's');
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 23);
    assert_eq!((picker(&mut app).offset, picker(&mut app).cursor), (3, 3), "picker scrolls, bringing its highlight");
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
    for n in 0..14 {
        type_text(&mut app, &format!("line {n}"));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    let (top, bottom) = (app.layout.composer_top(), shown_transcript(&app).top);
    assert_eq!(app.composer_offset, 5);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 2);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((app.composer_offset, shown_transcript(&app).top), (2, bottom), "composer scrolls, transcript stays");
    assert_eq!((buffer[(79, top + 1)].symbol(), buffer[(79, top + 3)].symbol()), ("│", "█"), "the composer's bar");
    ctrl(&mut app, 'a');
    type_text(&mut app, "/");
    draw(&mut app, 80, 12);
    assert_eq!(app.layout.dock, 3);
    let dock_top = app.layout.dock_top();
    mouse(&mut app, MouseEventKind::ScrollDown, 5, dock_top);
    let open = app.dock.as_ref().unwrap();
    assert_eq!((open.offset, open.cursor), (3, 3), "the dock scrolls, bringing the highlight");
}

#[test]
fn focus_moves_by_chord_and_by_click() {
    let (mut app, _events) = start();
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
    press(&mut app, &[KeyCode::Delete]);
    assert_eq!((app.focus, app.confirmation().is_some()), (Focus::Transcript, true), "delete asks, taking no focus");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((app.focus, app.confirmation().is_some()), (Focus::Transcript, false), "ctrl+down never lands on it");
    for (x, y, focus, why) in [
        (10, top + 1, Focus::Composer, "the composer"),
        (10, 2, Focus::Transcript, "the transcript"),
        (10, 23, Focus::Transcript, "the status row focuses nothing"),
    ] {
        click(&mut app, x, y);
        assert_eq!(app.focus, focus, "{why}");
    }
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/quit");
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
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    let names = |app: &App| -> Vec<String> {
        let dock = app.dock.as_ref().unwrap();
        dock.rows.iter().map(|row| row.value.clone()).collect()
    };
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(app.layout.dock, 10);
    assert_eq!(text_row(&buffer, top), "❯ chat      Open the chat picker");
    assert_eq!(text_row(&buffer, top + 3), "  hide      Hide messages by number or range");
    assert_eq!(text_row(&buffer, top + 4), "  inspect   Inspector: off");
    assert_eq!(
        (buffer[(0, top)].fg, buffer[(10, top)].bg, fg_at(&buffer, 13, top + 1)),
        (P.accent, P.selected_bg, P.muted),
        "the highlight's chevron and band, and a row's description muted"
    );
    assert_eq!(row(&buffer, app.layout.composer_top() + 1), "❯ /");
    press(&mut app, &[KeyCode::Down; 20]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 15, "the highlight stops at the end");
    type_text(&mut app, "set");
    assert_eq!(names(&app), ["/settings"], "typing narrows");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((composer(&app), names(&app)), ("/settings", vec!["/settings".to_owned()]), "tab completes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/settings", "esc closes and keeps the text");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(names(&app), ["/settings"], "an edit derives the dock again");
    ctrl(&mut app, 's');
    assert!(app.dock.is_none(), "a box closes it");
    press(&mut app, &[KeyCode::Esc]);
    replace(&mut app, "/t");
    assert_eq!(names(&app), ["/temp", "/tree"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))) && composer(&app).is_empty(), "enter runs the command");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "/nope");
    assert!(app.dock.is_none());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /nope"));
    type_text(&mut app, "hello /k");
    assert!(app.dock.is_none(), "a command starts the message");
    replace(&mut app, "/rename ");
    assert!(app.dock.is_none(), "nothing is offered after the name");
}

#[test]
fn a_commands_argument_hint_follows_its_name() {
    let table = [SlashCommand {
        name: "/rename",
        argument: Some("[<title>]"),
        description: "Rename the chat",
        needs_chat: true,
        held: None,
    }];
    assert_eq!(argument_hint(&table, "/rename ").as_deref(), Some("<title>"));
    assert_eq!(argument_hint(&table, "  /rename ").as_deref(), Some("<title>"));
    assert_eq!(argument_hint(&table, "/rename"), None);
    assert_eq!(argument_hint(&table, "/rename x"), None);
    assert_eq!(argument_hint(COMMANDS, "/new "), None);
}

#[test]
fn a_send_takes_its_role_from_a_leading_from_word() {
    use ashyo::chat::Role::User;
    assert_eq!(sent_from("from=user Hello."), Some((User, "Hello.")));
    assert_eq!(sent_from("from=user from=x"), Some((User, "from=x")), "a literal from= sent as text");
    assert_eq!(sent_from("Hi from=model"), Some((User, "Hi from=model")), "only the first word counts");
    for argument in ["from=user", "from=user  ", "from= Hi.", "from=Model Hi.", "from=char Hi."] {
        assert_eq!(sent_from(argument), None, "{argument:?}");
    }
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
fn only_the_quit_command_quits_asking_first_while_streaming_or_editing() {
    let (mut app, _events) = start();
    command(&mut app, "/quit");
    assert!(app.quit, "with nothing running it leaves at once");

    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/quit");
    assert!(!app.quit && app.focus == Focus::Prompt);
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.prompt_top();
    assert_eq!(row(&buffer, top), "─".repeat(80));
    assert_eq!(row(&buffer, top + 1), QUIT_QUESTION);
    assert_eq!(row(&buffer, top + 2), "  y: quit   n / esc: keep working");
    press(&mut app, &[KeyCode::Enter, KeyCode::Char('Y'), KeyCode::Char('x')]);
    assert!(!app.quit && app.quit_prompt, "the prompt owns every key");
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(!app.quit_prompt && app.focus == Focus::Composer, "n keeps working, focus goes back");
    assert!(app.live().is_some(), "the generation keeps running");
    command(&mut app, "/quit");
    assert!(app.quit_prompt);
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.quit_prompt);

    let (mut app, _events) = start();
    reply_chat(&mut app, "Answer.");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    command(&mut app, "/quit");
    let question = |app: &mut App| row(&draw(app, 80, 24), app.layout.prompt_top() + 1);
    assert_eq!(question(&mut app), EDIT_QUIT_QUESTION, "an open message edit asks");
    set_live(&mut app, Generate::Send(String::new()));
    assert_eq!(question(&mut app), BOTH_QUIT_QUESTION);
    press(&mut app, &[KeyCode::Char('y')]);
    wait_until(&mut app, |app| app.quit);
}

#[test]
fn a_termination_request_leaves_mid_stream_without_the_question() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    app.terminate();
    assert!(!app.quit_prompt && (app.quit || !app.saving.is_empty()), "straight to leaving, no question");
}

#[test]
fn esc_twice_within_300_ms_keeps_the_composer_s_text_in_its_history_and_clears_it() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/t");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert_eq!((composer(&app), app.dock.is_none()), ("/t", true), "the esc that closes the dock is no first press");
    replace(&mut app, "draft");
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Esc]);
    advance(301);
    press(&mut app, &[KeyCode::Esc]);
    let kept = (composer(&app), app.composer.editor.selected_text());
    assert_eq!(kept, ("draft", Some("t")), "presses apart do nothing, the selection kept");
    press(&mut app, &[KeyCode::End, KeyCode::Esc, KeyCode::Right, KeyCode::Esc]);
    assert_eq!(composer(&app), "draft", "a key between them does nothing");
    app.handle_input(Event::Paste("!".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "draft!", "nor does a terminal paste");
    advance(300);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "", "within 300 ms the text goes");
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "draft!", "in one undo step");
    app.report(Report::Failure("Not now.".to_owned()));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert_eq!((composer(&app), &app.notice), ("", &None), "the esc that dismisses a notice is the first press");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "draft!", "up recalls the text from the history");
}

#[test]
fn ctrl_q_stops_the_shown_reply_from_the_search_but_not_under_a_box_or_the_quit_question() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 's');
    ctrl(&mut app, 'q');
    assert_eq!(take_report(&mut app), None, "a box keeps it");
    esc_closes(&mut app);
    command(&mut app, "/quit");
    ctrl(&mut app, 'q');
    assert_eq!(take_report(&mut app), None, "so does the quit question");
    press(&mut app, &[KeyCode::Esc]);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    ctrl(&mut app, 'q');
    assert_refused(&mut app, "the search lets it reach the runtime, which refuses since nothing streams there");
}

#[test]
fn the_mouse_is_taken_and_released_even_on_a_panic() {
    let mut out = Vec::new();
    terminal::enter(&mut out, true).unwrap();
    let entered = String::from_utf8(out).unwrap();
    let taken = [terminal::MOUSE_ON, "\x1b[?1049h", "\x1b[?2004h", "\x1b[?1004h", "\x1b[>5u"];
    assert!(taken.iter().all(|escape| entered.contains(escape)), "{entered:?}");
    let mut out = Vec::new();
    terminal::leave(&mut out, true).unwrap();
    let left = String::from_utf8(out).unwrap();
    let given = [terminal::MOUSE_OFF, "\x1b[?1049l", "\x1b[<1u", "\x1b[?1004l"];
    assert!(given.iter().all(|escape| left.contains(escape)), "{left:?}");
    let released = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::new(Mutex::new(false));
    let _hook = crate::PANIC_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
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
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let runtime = Arc::clone(&app.runtime);
    quit(&mut app);
    drop(app);
    assert!(runtime.list_chats().iter().any(|entry| entry.meta.id == id));
    assert!(matches!(runtime.chat_view(&id), Err(Error::ChatNotLoaded)), "closed on the way out");
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let named = format!("Could not save {}: ", shown_chat(&app).name);
    let chats = paths().chats_dir;
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with(&named) && app.chat().is_none(), "{message}");
    assert!(app.runtime.saving().contains(&id), "still unwritten");
    assert_eq!(app.shutdown(), Ok(()));
}

#[test]
fn the_exit_message_names_a_failed_close_before_the_failed_saves() {
    let closing = Error::ClosingWhileStreaming.to_string();
    let (mut app, _events) = start();
    let streaming = new_chat(&mut app);
    app.runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    new_chat(&mut app);
    app.leave();
    assert!(!app.quit, "the closed chat is saved first");
    app.handle_event(StreamEvent::Flushed { failures: vec!["Could not save Tea.".to_owned()] });
    assert_eq!(app.shutdown(), Err(format!("{closing}; Could not save Tea.")));
    let (mut app, _events) = start();
    let streaming = new_chat(&mut app);
    let named = format!("{closing}; Could not save {}: ", shown_chat(&app).name);
    app.runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    app.leave();
    assert!(app.quit, "no closed chat waits to be saved");
    app.runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    add_user_turn(&app, &streaming, "Hello.");
    let chats = paths().chats_dir;
    fs::remove_dir_all(&chats).unwrap();
    fs::write(&chats, "").unwrap();
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with(&named), "{message}");
}

#[test]
fn a_quit_names_each_chat_until_it_is_saved() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let empty = draw(&mut app, 80, 24);
    let (x, y) = reach(&empty, "No messages yet.", false);
    command(&mut app, "/rename Tea");
    add_user_turn(&app, &id, "Hello.");
    command(&mut app, "/quit");
    assert!(!app.quit, "the write is waited on");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, y), format!("{}Saving Tea…", " ".repeat(x.into())));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&empty, x, y), "muted as the empty transcript is");
    wait_until(&mut app, |app| app.quit);
}

#[test]
fn the_chat_commands_manage_the_open_and_temporary_chats() {
    let (mut app, _events) = start();
    for text in "/rename /close /model /delete /hide /unhide /inspect /tree /send".split(' ') {
        command(&mut app, text);
        assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty(), "{text}");
    }
    let first = new_chat(&mut app);
    assert!(app.boxes.is_empty());
    command(&mut app, "/new now");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /new"));
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(refused(&mut app), None);
    assert_eq!(shown_chat(&app).name, "Tea time", "collapsed, and the transcript patched");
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

    command(&mut app, "/temp");
    assert!(shown_chat(&app).temporary);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    assert!(app.dock.as_ref().unwrap().rows.iter().all(|row| row.value != "/rename"), "no /rename on a temporary chat");
    submit(&mut app, "rename Tea");
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /rename"), "typed anyway it is unknown");
    assert!(composer(&app).is_empty() && shown_chat(&app).name != "Tea");
    command(&mut app, "/close");
    assert!(shown_chat(&app).id == first && app.parked.is_empty(), "closed, it is gone");
    let leave_temporary = |app: &mut App, to: &str, away: &dyn Fn(&mut App)| {
        command(app, "/temp");
        let temporary = shown_chat(app).id.clone();
        away(app);
        let gone = matches!(app.runtime.chat_view(&temporary), Err(Error::ChatNotLoaded));
        assert!(gone && open_chats_named(app, &temporary) == 0, "moving to {to} discards it");
    };
    leave_temporary(&mut app, "a new chat", &|app| command(app, "/new"));
    let saved = saved_chat(&app, "Saved");
    leave_temporary(&mut app, "a saved chat as its open starts", &|app| app.perform(Action::OpenChat(saved.clone())));
    opened(&mut app);
    let id = new_chat(&mut app);

    let long = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    let offset = shown_transcript(&app).top;
    command(&mut app, "/inspect");
    set_live(&mut app, Generate::Send(String::new()));
    open_chat(&mut app, &id);
    assert!(app.live().is_none());
    draw(&mut app, 80, 24);
    assert_eq!(app.layout.activity, 0, "the activity row is the shown chat's");
    let reply = add_model_turn(&app, &long, "", "");
    app.handle_event(turn_event!(Start, &long, reply.clone()));
    app.handle_event(delta(&long, "Once upon"));
    let parked = app.parked.iter().find(|session| session.chat.id == long).unwrap();
    assert_eq!(parked.chat.live.as_ref().unwrap().content, "Once upon", "it goes on");
    command(&mut app, "/quit");
    assert!(!app.quit && app.quit_prompt, "a generation in any chat asks");
    press(&mut app, &[KeyCode::Char('n')]);
    open_chat(&mut app, &long);
    let chat = shown_chat(&app);
    assert!(chat.id == long && chat.inspector, "its state kept");
    assert!(shown_transcript(&app).top == offset && !shown_transcript(&app).pinned, "its window kept");
    assert_shows(&mut app, "  Once upon");
    let mut kept = reply;
    reword(&mut kept, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &long, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app).last().unwrap(), "Once upon a time.");
}

#[test]
fn each_chat_keeps_its_own_draft_handed_over_on_a_switch_a_pause_a_send_and_a_quit() {
    let (mut app, _events) = start();
    let draft = |app: &App, id: &str| app.runtime.with_chat(id, |chat| chat.draft.clone()).unwrap();
    let on_disk = app.runtime.create_chat(false);
    app.runtime.with_chat(&on_disk, |chat| chat.set_draft("Kept on disk.")).unwrap();
    app.runtime.close_chat(&on_disk).unwrap();
    app.runtime.flush();
    let first = app.runtime.create_chat(false);
    app.focus = Focus::Composer;
    type_text(&mut app, "Loose");
    open_chat(&mut app, &first);
    assert_eq!(composer(&app), "Loose", "an empty draft leaves the text typed with no chat shown");
    open_chat(&mut app, &on_disk);
    assert_eq!((composer(&app), draft(&app, &first).as_str()), ("Kept on disk.", "Loose"), "the chat left keeps it");
    ctrl(&mut app, 'z');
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
    connect(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(draft(&app, &first), "", "a send clears it");
    wait_until(&mut app, |app| app.live().is_none());
    type_text(&mut app, "Later.");
    app.terminate();
    wait_until(&mut app, |app| app.quit);
    let saved = Store::new(app.runtime.catalog_entry(&first).unwrap().path).open().unwrap();
    assert_eq!(saved.draft, "Later.", "a quit saves it");
}

#[test]
fn a_parked_chat_closes_silently_once_idle_for_the_set_hours_unless_busy_or_editing() {
    let (mut app, _events) = start();
    let hour = 3_600_000;
    let editing = reply_chat(&mut app, "Answer.");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    let replying = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let idle = new_chat(&mut app);
    let shown = new_chat(&mut app);
    let open = |app: &App| app.open_chats().map(|chat| chat.id.clone()).collect::<Vec<_>>();
    advance(4 * hour - 1);
    app.tick();
    assert_eq!(open(&app), [shown.as_str(), &idle, &replying, &editing], "not yet four hours");
    advance(1);
    app.tick();
    assert_eq!(open(&app), [shown.as_str(), &replying, &editing], "a reply or an edit holds a chat open");
    assert!(app.runtime.with_chat(&idle, |_| ()).is_err(), "closed in the runtime too");
    assert!(app.notice.is_none(), "silently");
    app.handle_event(StreamEvent::Discarded { chat_id: replying.clone(), turn: None, stopped: true });
    advance(4 * hour - 1);
    app.tick();
    assert_eq!(open(&app).len(), 3, "the reply's end restarted its clock");
    app.handle_event(StreamEvent::WriteFailed { chat_id: replying.clone(), error: Error::ChatSaving });
    advance(4 * hour - 1);
    app.tick();
    assert_eq!(open(&app).len(), 3, "so did a failure arriving in it");
    app.perform(Action::Set(Target::Ui("close_idle_chats_after"), json!(0)));
    advance(1);
    app.tick();
    assert_eq!(open(&app).len(), 3, "0 keeps every chat open");
    app.perform(Action::Set(Target::Ui("close_idle_chats_after"), json!(1)));
    app.tick();
    assert_eq!(open(&app), [shown.as_str(), &editing], "the setting is read on each tick");
}

#[test]
fn a_chat_that_cannot_be_created_leaves_the_shown_chat_and_nothing_behind() {
    let (mut app, _events) = start();
    let shown = new_chat(&mut app);
    on_openrouter_defaults(&app);
    chmod_auth(0o644);
    for text in ["/new", "/temp"] {
        command(&mut app, text);
        assert_eq!(app.chat().map(|chat| &chat.id), Some(&shown), "{text} leaves the shown chat");
        let notice = app.notice.take();
        assert!(matches!(&notice, Some(Report::Failure(text)) if text.contains("permissions 0644")), "{notice:?}");
        assert!(app.parked.is_empty());
    }
    app.runtime.wait_idle();
    app.runtime.flush();
    command(&mut app, "/chat");
    assert_eq!(picker_rows(&mut app).len(), 1, "and no other chat is kept or saved");
}

#[test]
fn a_refusal_is_logged_as_info_and_a_failure_as_one_error() {
    let (mut app, _events) = start();
    let mark = logfile::mark();
    alt(&mut app, 'm');
    assert_eq!(failure(&mut app).as_deref(), Some(NO_CHAT));
    let id = new_chat(&mut app);
    let send = |app: &mut App| {
        command(app, "Hi");
        wait_until(app, |app| app.live().is_none());
    };
    let inspect = |app: &mut App| {
        command(app, "/inspect");
        command(app, "Hi");
        settle(app);
    };
    let refused = |app: &mut App, path: &str, refusal: &str| {
        assert_eq!(failure(app).as_deref(), Some(refusal), "{path}");
        let (infos, errors) = (logfile::infos_since(mark, refusal), logfile::errors_since(mark, refusal));
        assert!(!infos.is_empty() && errors.is_empty(), "{path}: logged at info, never as an error");
    };
    let no_provider = "Choose a connection provider first.";
    send(&mut app);
    refused(&mut app, "a send", no_provider);
    inspect(&mut app);
    refused(&mut app, "an inspection", no_provider);
    command(&mut app, "/inspect");
    command(&mut app, "/model");
    refused(&mut app, "/model", no_provider);
    let local = settings_patch!(connection_preset: Patch::Set("Local".to_owned()));
    app.runtime.update_chat_settings(&id, &local).unwrap();
    command(&mut app, "/model");
    refused(&mut app, "/model", "Model picker is not available for provider \"KoboldCPP\".");

    let failed = |app: &mut App, path: &str, failure_text: &str| {
        assert_eq!(failure(app).as_deref(), Some(failure_text), "{path}");
        assert_eq!(logfile::errors_since(mark, failure_text).len(), 1, "{path}: a failure is logged once");
    };
    let failing = |_: &str, _: &str| (500, String::new());
    routes().route(KOBOLDCPP, failing);
    routes().route("openrouter.ai", failing);
    connect(&mut app);
    let size = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(4096))]));
    app.runtime.update_chat_settings(&id, &size).unwrap();
    send(&mut app);
    failed(&mut app, "a send", "Model detection failed.");
    command(&mut app, "/inspect");
    command(&mut app, "Hi");
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens") };
    let request = inspector.loading.unwrap();
    let source = std::io::Error::other("the disk is gone");
    app.handle_event(StreamEvent::Refused { request, error: Error::Io { path: "inspection".into(), error: source } });
    failed(&mut app, "an inspection", "inspection: the disk is gone");
    command(&mut app, "/inspect");
    on_openrouter(&mut app, "test/model-1");
    command(&mut app, "/model");
    failed(&mut app, "/model", "Model listing failed.");
    assert!(app.dock.is_none());
}
