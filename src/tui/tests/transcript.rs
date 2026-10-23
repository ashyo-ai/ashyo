use ashyo::config::ReasoningDisplay;

use super::*;

#[test]
fn the_row_budget_is_gos_at_every_size() {
    let (mut app, _events) = start();
    let buffer = draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!((layout.transcript, layout.body, layout.dock, layout.status_top()), (20, 1, 0, 23));
    assert_eq!(row(&buffer, 20), "─".repeat(80));
    assert_eq!(row(&buffer, 21), "❯");
    assert_eq!(row(&buffer, 22), "─".repeat(80));
    app.focus = Focus::Composer;
    for _ in 0..15 {
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    assert_eq!((app.layout.transcript, app.layout.body), (11, 10), "the composer grows to half the window");
    press(&mut app, &[KeyCode::Up; 12]);
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Down; 2]);
    ctrl(&mut app, 's');
    draw(&mut app, 80, 24);
    let (layout, border) = (app.layout, app.box_areas().0);
    assert_eq!((layout.transcript, layout.body, border.height), (11, 1, 18), "a box sees a one-row composer");
    press(&mut app, &[KeyCode::Esc]);
    draw(&mut app, 80, 24);
    assert_eq!((app.layout.body, app.composer_offset), (10, 3), "and the draft returns as it stood");
    let prompted = Layout::new(24, true, Some((2, 1)), false, 1, 0);
    assert_eq!(
        (prompted.transcript, prompted.activity, prompted.prompt, prompted.prompt_content, prompted.body),
        (15, 2, 3, 1, 1)
    );
    for (layout, prompt, prompt_content, dock, transcript) in [
        (Layout::new(20, false, Some((2, 30)), false, 1, 0), 8, 6, 0, 8),
        (Layout::new(12, true, Some((2, 30)), false, 30, 0), 2, 0, 0, 4),
        (Layout::new(13, true, None, false, 30, 0), 0, 0, 0, 5),
        (Layout::new(24, false, None, false, 1, 4), 0, 0, 4, 16),
        (Layout::new(12, false, None, false, 1, 10), 0, 0, 3, 5),
        (Layout::new(12, true, None, false, 1, 10), 0, 0, 1, 5),
    ] {
        assert_eq!(
            (layout.prompt, layout.prompt_content, layout.dock, layout.transcript),
            (prompt, prompt_content, dock, transcript)
        );
    }
}

#[test]
fn the_composer_edits_undoes_and_redoes_as_gos() {
    let (mut app, _events) = start();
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

    let (mut app, _events) = start();
    app.focus = Focus::Composer;
    type_text(&mut app, "hello world");
    let (control, shifted) = (KeyModifiers::CONTROL, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    for (c, modifiers, text, why) in [
        ('u', control, "hello world", "ctrl+u no longer undoes"),
        ('z', control, "hello ", "a word a step"),
        ('z', control, "", ""),
        ('z', control, "", "nothing left to undo"),
        ('z', shifted, "hello ", "ctrl+shift+z redoes"),
        ('Z', control, "hello world", "as does the shifted letter a terminal may report"),
        ('z', control, "hello ", ""),
        ('r', control, "hello world", "as does ctrl+r"),
        ('r', control, "hello world", "nothing left to redo"),
    ] {
        chord(&mut app, KeyCode::Char(c), modifiers);
        assert_eq!(composer(&app), text, "{why}");
    }
    ctrl(&mut app, 'z');
    type_text(&mut app, "there");
    chord(&mut app, KeyCode::Char('z'), shifted);
    assert_eq!(composer(&app), "hello there", "an edit after an undo drops the redo");
    replace(&mut app, "abc");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "abc", "a run of deletions is one step");
    app.handle_input(Event::Paste("def".to_owned()));
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "abc", "a paste is one step");
    press(&mut app, &[KeyCode::Left]);
    type_text(&mut app, "X");
    ctrl(&mut app, 'z');
    assert_eq!((composer(&app), app.composer.editor.cursor()), ("abc", 2), "the cursor goes back too");
    replace(&mut app, "xyz");
    draw(&mut app, 40, 20);
    let line = app.layout.composer_top() + 1;
    click(&mut app, 2, line);
    type_text(&mut app, "Y");
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "xyz", "a click ends the step as an arrow does");
    replace(&mut app, "/settings/sub/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), "/settings/", "a word delete stops at the slash");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(composer(&app), "/");
}

#[test]
fn a_drag_copies_unwrapped_on_its_release_and_a_click_copies_nothing() {
    let (mut app, _events) = start();
    let said = "The quick brown fox jumps over the lazy dog and keeps running far away";
    chat_of(&mut app, &[User(said)]);
    let buffer = draw(&mut app, 40, 20);
    let first = row_of(&buffer, "The quick");
    assert_eq!(row(&buffer, first), "     The quick brown fox jumps over");
    assert_eq!(row(&buffer, first + 2), "     far away");
    hold(&mut app, (9, first), (31, first + 2));
    let buffer = draw(&mut app, 40, 20);
    assert!(buffer[(9, first)].bg == P.selection && buffer[(8, first)].bg != P.selection, "band starts at the drag");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 31, first + 2);
    let copied = (app.output.pop(), app.notice.is_none());
    assert_eq!(copied, (Some(clipboard::copy(&said["The ".len()..])), true), "the release copies it unwrapped");
    let buffer = draw(&mut app, 40, 20);
    assert!(buffer[(9, first)].bg != P.selection && !shown_session(&app).selection.on, "and takes the band down");
    click(&mut app, 9, first);
    assert!(app.output.is_empty(), "a click copies nothing");
    assert_eq!(app.focus, Focus::Transcript);
    hold(&mut app, (9, first), (14, first));
    press(&mut app, &[KeyCode::Esc]);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 14, first);
    let dropped = (app.boxes.len(), app.output.len());
    assert_eq!(dropped, (0, 0), "esc only takes a held selection down, so its release copies nothing");
    hold(&mut app, (9, first), (14, first));
    press(&mut app, &[KeyCode::Tab]);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 14, first);
    let copied = (app.menu().is_some(), app.output.pop());
    assert_eq!(copied, (true, Some(clipboard::copy("quick "))), "a menu opened mid-drag still lets it copy");
    press(&mut app, &[KeyCode::Esc]);
    draw(&mut app, 40, 20);
    let y = app.layout.composer_top() + 1;
    click(&mut app, 3, y);
    type_text(&mut app, "cut this out");
    drag(&mut app, (5, y), (10, y));
    assert_eq!(app.composer.editor.selected_text(), Some(" this"));
    ctrl(&mut app, 'x');
    assert_eq!((composer(&app), app.output.last()), ("cut out", Some(&clipboard::copy(" this"))));
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "cut this out", "a cut is a step");
    press(&mut app, &[KeyCode::End]);
    chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.composer.editor.selected_text(), Some("out"));
    let copies = app.output.len();
    ctrl(&mut app, 's');
    ctrl(&mut app, 'c');
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && app.output.len() == copies, "the picker's ctrl+c copies nothing, esc closes it");
    assert_eq!(app.composer.editor.selected_text(), Some("out"), "the selection waits behind the box");
    ctrl(&mut app, 'c');
    assert_eq!(app.output.last(), Some(&clipboard::copy("out")));
}

#[test]
fn ctrl_c_copies_the_composers_selection_only_while_the_composer_has_focus() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("the message")]);
    app.focus = Focus::Composer;
    type_text(&mut app, "draft");
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    to_transcript(&mut app);
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy("the message")), "the marked message in the transcript");
    act(&mut app, "Edit");
    ctrl(&mut app, 'c');
    assert!(app.output.is_empty(), "nothing while a message is edited in place");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy("t")), "the composer's once it has focus again");
}

#[test]
fn a_drag_beside_a_cluster_lands_on_its_edges_and_copies_it_whole() {
    let (mut app, _events) = start();
    let heart = "\u{2665}\u{FE0F}";
    chat_of(&mut app, &[User(&format!("Say a{heart}b now"))]);
    let buffer = draw(&mut app, 40, 20);
    let y = row_of(&buffer, "Say a");
    let x = (0..buffer.area.width).find(|&x| buffer[(x, y)].symbol().starts_with('\u{2665}')).unwrap();
    assert_eq!(drag_copy(&mut app, (x - 1, y), (x + 2, y)), format!("a{heart}b"));
    assert_eq!(drag_copy(&mut app, (x + 1, y), (x + 2, y)), format!("{heart}b"), "from the heart's second cell");
    let y = app.layout.composer_top() + 1;
    click(&mut app, 3, y);
    type_text(&mut app, &format!("a{heart}b"));
    drag(&mut app, (2, y), (5, y));
    assert_eq!(app.composer.editor.selected_text(), Some(format!("a{heart}").as_str()));
}

#[test]
fn the_status_line_reads_the_chat_model_and_context() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 23), fg_at(&buffer, 0, 23)), (shown_chat(&app).name.clone(), P.accent));
    let connection = json!({"model": "z-ai/glm-4.6", "context_size": 8192}).as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Patch::Set(openrouter::KEY), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    shown_chat_mut(&mut app).name = "Picnic".to_owned();
    app.refresh();
    assert_eq!(shown_chat(&app).status.usage, Some(ContextUsage { used: None, size: Some(8192) }));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, 23), "Picnic · openrouter/z-ai/glm-4.6", "no gauge until both exist");
    assert_eq!(fg_at(&buffer, 9, 23), P.accent, "the model in the accent");
    command(&mut app, "/inspect");
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    assert_eq!(line, "Picnic · openrouter/z-ai/glm-4.6 · inspect");
    assert_eq!(fg_at(&buffer, column_of(&line, "inspect"), 23), P.warning);
    assert_eq!(row(&draw(&mut app, 30, 24), 23), "Picnic · inspect", "the model goes first");
    command(&mut app, "/inspect");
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
    assert_eq!(row(&draw(&mut app, 24, 24), 23), "Picnic", "gauge goes first, then the left's pieces from the right");
    shown_chat_mut(&mut app).status.usage = Some(ContextUsage { used: Some(7000), size: Some(8192) });
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, 23), "█"), 23), P.error, "the bar reddens near the limit");
    command(&mut app, "/chat temp");
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 23);
    assert_eq!(line, format!("{} (temp)", shown_chat(&app).name));
    let at = column_of(&line, "(temp)");
    assert_eq!((fg_at(&buffer, at - 2, 23), fg_at(&buffer, at + 1, 23)), (P.accent, P.text), "annotation in own style");
    command(&mut app, "/close");
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Picnic · openrouter/z-ai/glm-4.6", "the chat shown before");
}

#[test]
fn the_status_line_names_a_range_a_search_and_for_three_seconds_a_copy_or_deletion() {
    let (mut app, _events) = start();
    let status = |app: &mut App| row(&draw(app, 120, 24), 23);
    app.perform(Action::Copy("x".to_owned()));
    assert_eq!(status(&mut app), "copied", "alone with no chat shown");
    advance(3000);
    assert_eq!(status(&mut app), "", "for three seconds");
    chat_with_turns(&mut app, 5);
    let base = status(&mut app);
    to_transcript(&mut app);
    find(&mut app, "zebra");
    assert_eq!(status(&mut app), format!("{base} · no matches"));
    find(&mut app, "message");
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(status(&mut app), format!("{base} · 2/5"), "the current match of all");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(status(&mut app), format!("{base} · 1 selected · 2/5"), "a range of one");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    ctrl(&mut app, 'c');
    let buffer = draw(&mut app, 120, 24);
    let line = row(&buffer, 23);
    assert_eq!(line, format!("{base} · 2 selected · 2/5 · copied"));
    let colors = ["2 selected", "2/5", "copied"].map(|text| fg_at(&buffer, column_of(&line, text), 23));
    assert_eq!(colors, [P.text; 3]);
    find(&mut app, "");
    assert_eq!(status(&mut app), format!("{base} · 2 selected · copied"), "a blank search counts nothing");
    advance(2000);
    act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(status(&mut app), format!("{base} · deleted 2 messages"), "the newer replaces the older");
    advance(2999);
    assert_eq!(status(&mut app), format!("{base} · deleted 2 messages"));
    advance(1);
    assert_eq!(status(&mut app), base);
    let turn = shown_chat(&app).turns[0].id;
    app.perform(Action::DeleteTurns(vec![turn]));
    app.perform(Action::CreateChat);
    settle(&mut app);
    let parked = app.parked[0].chat.turns.len();
    assert_eq!((app.flashed(), parked), (None, 2), "nothing for a chat no longer shown");
}

#[test]
fn every_failure_shows_above_the_composer_and_none_in_the_transcript() {
    let (mut app, _events) = start();
    draw(&mut app, 80, 24);
    alt(&mut app, 'm');
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (row(&buffer, 19), fg_at(&buffer, 2, 19), row(&buffer, 23)),
        (format!("  {NO_CHAT}"), P.error, String::new()),
        "a refusal above the composer, and nothing on the status row"
    );
    new_chat(&mut app);
    type_text(&mut app, "Hello there");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let refusal = "Choose a connection provider first.";
    assert_eq!((row_of(&buffer, refusal), fg_at(&buffer, 2, 19)), (19, P.error), "a refused send too, only there");
    assert_eq!(composer(&app), "Hello there", "a refused send keeps its text");
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_row(&mut app, "Port");
    let refused = ashyo::transport::Error::EndpointRefused { message: None };
    app.handle_event(StreamEvent::Failed { chat_id: shown_chat(&app).id.clone(), error: Error::Transport(refused) });
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1", "a network failure is no refusal by the editor");
    let buffer = draw(&mut app, 80, 24);
    let text = "Connection refused.";
    assert_eq!((row(&buffer, 19), fg_at(&buffer, 2, 19)), (format!("  {text}"), P.error), "above the composer");
    assert!(!row(&buffer, 23).contains(text), "not on the status row");
    assert_eq!(failure(&mut app).as_deref(), Some(text), "with a box up too");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty() && !screen(&mut app).contains(text), "and never in the transcript");
}

#[test]
fn a_report_stays_until_esc_a_newer_report_a_submission_or_another_chat_is_shown() {
    let (mut app, _events) = start();
    let first = new_chat(&mut app);
    new_chat(&mut app);
    draw(&mut app, 80, 24);
    let failed = |text: &str| Some(Report::Failure(text.to_owned()));
    command(&mut app, "/nope");
    type_text(&mut app, "abc");
    app.handle_input(Event::Paste("def".to_owned()));
    clear(&mut app);
    click(&mut app, 5, 2);
    let kept = (app.notice.clone(), app.focus);
    assert_eq!(kept, (failed("unknown command /nope"), Focus::Transcript), "typing, pasting and clicking keep it");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.notice.is_none() && app.boxes.is_empty(), "Esc in the transcript dismisses it and does nothing else");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))), "the next Esc opens the tree");
    esc_closes(&mut app);
    command(&mut app, "/nope");
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    assert_eq!(app.notice, failed("Not now."), "a newer report replaces it");
    ctrl(&mut app, 's');
    assert_eq!(app.notice, failed("Not now."), "opening a box keeps it");
    esc_closes(&mut app);
    assert_eq!(app.notice, None, "Esc over a box closes the box and dismisses it");
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    command(&mut app, "/inspect");
    assert_eq!(app.notice, None, "a submission dismisses it");
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    draw(&mut app, 80, 24);
    open_chat(&mut app, &first);
    assert_eq!(app.notice, None, "and so does showing another chat");
}

#[test]
fn a_long_report_keeps_one_row_cut_with_an_ellipsis() {
    let (mut app, _events) = start();
    let text = format!("first line\n{}", "word ".repeat(40));
    app.report(Report::Failure(text.clone()));
    let buffer = draw(&mut app, 40, 24);
    let shown = format!("  {}…", &text.replace('\n', " ")[..35]);
    assert_eq!((row(&buffer, app.layout.refusal_top()), app.layout.refusal), (shown, 1), "its lines joined");
}

#[test]
fn the_clipboard_pastes_from_the_tool_or_the_terminal() {
    let (mut app, _events) = start();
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
    run_act(&mut app, "New");
    app.handle_input(Event::Paste("my\ncard".to_owned()));
    app.read_clipboard = Box::new(|| Ok(".png".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(field_text(&app).as_deref(), Some("my card.png"), "the name field takes the paste, a newline a space");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc, KeyCode::Esc]);
    app.boxes.push(itemized(synthetic_prompt(), false));
    app.handle_input(Event::Paste("lost".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && !composer(&app).contains("lost"), "a box that takes no text swallows the paste");
}

#[test]
fn a_generation_shows_its_activity_and_deltas_until_it_ends() {
    let (mut app, events) = start();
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
    ctrl(&mut app, 's');
    app.report(Report::Notice("Noted.".to_owned()));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, app.layout.prompt_top() - 1), "⠋ Generating… 0s", "a box ends above it over a notice");
    press(&mut app, &[KeyCode::Esc]);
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
        events.send(delta(&id, reply.id, content)).unwrap();
    }
    app.drain_events();
    assert_hides(&mut app, "Provider is taking");
    assert_shows(&mut app, "  Once upon a time");
    advance(35_000);
    let activity = row(&draw(&mut app, 80, 24), app.layout.transcript + 1);
    assert!(activity.ends_with(" Generating… 1m 05s"), "{activity}");
    press(&mut app, &[KeyCode::Esc]);
    assert_refused(&mut app, "esc asks the runtime to stop, which refuses since nothing streams there");
    app.report(Report::Failure("Busy.".to_owned()));
    events.send(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired }).unwrap();
    app.drain_events();
    assert!(app.live().is_none());
    assert_eq!(failure(&mut app).as_deref(), Some("API key is required."), "the failure replaces the older report");
    assert_hides(&mut app, "Once upon a time");
    assert_hides(&mut app, "Generating");
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Discarded, &id, None, stopped: false));
    assert!(app.live().is_none());
    assert_shows(&mut app, "No messages yet.");
}

#[test]
fn a_sent_reply_is_patched_in_from_its_events_alone() {
    let (mut app, events) = start();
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
        app.handle_event(delta(&id, reply.id, content));
    }
    assert_shows(&mut app, "#2 Assistant");
    assert_shows(&mut app, "  Once upon a time.");
    assert_eq!(transcript(&app), ["Hi."]);
    let under = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        row_of(&buffer, "  Hi.") < row_of(&buffer, "  Once upon a time.")
    };
    assert!(under(&mut app), "the streaming reply is drawn after the message");
    reword(&mut reply, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &id, reply.clone()));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Hi.", "Once upon a time."]);
    assert!(under(&mut app), "and stays after the reply kept");
    assert_eq!(shown_chat(&app).place(reply.id), Some(1));
    assert_hides(&mut app, "Unseen.");
}

#[test]
fn a_finished_reply_keeps_a_window_scrolled_into_its_card() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "Hi.")));
    let mut reply = add_model_turn(&app, &id, "", "");
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    let content = (1..=40).map(|n| format!("Line {n}.")).collect::<Vec<_>>().join("\n\n");
    app.handle_event(delta(&id, reply.id, &content));
    draw(&mut app, 80, 24);
    let (session, look, visible) = app.session().expect("a chat is shown");
    session.scroll(-10, &look, visible);
    let (top, row) = (shown_transcript(&app).top, shown_transcript(&app).anchor.as_ref().unwrap().1);
    assert_eq!(shown_transcript(&app).anchor.as_ref().unwrap().0, chat::Key::Live);
    reword(&mut reply, &content);
    app.handle_event(turn_event!(Finished, &id, reply.clone()));
    draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).anchor, Some((chat::Key::Turn(reply.id), row)));
    assert_eq!(shown_transcript(&app).top, top, "the window stays on the reply rather than going back to row 0");
}

#[test]
fn a_generation_s_end_notifies_the_desktop_by_the_setting_and_the_terminal_s_focus() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    app.perform(Action::RenameChat("Tea & <Cake>".to_owned()));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&sent);
    app.notify = Arc::new(move |body| {
        kept.lock().unwrap().push(body.to_owned());
        Ok(())
    });
    let reply = add_model_turn(&app, &id, "Hi.", "");
    let end = |app: &mut App, events: Vec<StreamEvent>| {
        set_live(app, Generate::Send(String::new()));
        for event in events {
            app.handle_event(event);
        }
        settle(app);
        std::mem::take(&mut *sent.lock().unwrap())
    };
    let finished = || vec![turn_event!(Finished, &id, reply.clone())];
    let none = Vec::<String>::new();
    let chat = "in Tea &amp; &lt;Cake&gt;";
    assert_eq!(end(&mut app, finished()), [format!("Assistant replied {chat}")], "unfocused until reported");
    let empty = vec![turn_event!(Start, &id, reply.clone()), turn_event!(Discarded, &id, None, stopped: false)];
    assert_eq!(end(&mut app, empty), [format!("Assistant sent an empty reply {chat}")]);
    let failed = || StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired };
    let failure = format!("Generation failed {chat}: API key is required.");
    assert_eq!(end(&mut app, vec![failed()]), std::slice::from_ref(&failure));
    for event in [turn_event!(Stopped, &id, reply.clone()), turn_event!(Discarded, &id, None, stopped: true)] {
        assert_eq!(end(&mut app, vec![event]), none, "a generation the user stopped raises none");
    }
    command(&mut app, "/chat temp");
    app.handle_event(failed());
    settle(&mut app);
    let alerted = std::mem::take(&mut *sent.lock().unwrap());
    assert_eq!((alerted, &app.notice), (vec![failure], &None), "a parked chat's failure alerts and is only logged");
    let temporary = shown_chat(&app).id.clone();
    let replied = turn_event!(Finished, &temporary, add_model_turn(&app, &temporary, "Hi.", ""));
    let named = format!("Assistant replied in {} (temp)", shown_chat(&app).name);
    assert_eq!(end(&mut app, vec![replied]), [named], "a temporary chat's default name marked");
    command(&mut app, "/close");
    app.handle_input(Event::FocusGained);
    assert_eq!(end(&mut app, finished()), none, "focused");
    app.ui.reply_alert = ashyo::config::ReplyAlert::Always;
    assert_eq!(end(&mut app, finished()).len(), 1, "always");
    app.handle_input(Event::FocusLost);
    app.ui.reply_alert = ashyo::config::ReplyAlert::Off;
    assert_eq!(end(&mut app, finished()), none, "off");
    app.ui.reply_alert = ashyo::config::ReplyAlert::WhenUnfocused;
    app.notify = Arc::new(|_| Err(std::io::Error::other("no daemon")));
    app.output.clear();
    end(&mut app, finished());
    assert_eq!(app.output, [crate::tui::alert::BELL], "a failed notification rings the bell instead");
}

#[test]
fn a_swipe_previews_until_its_outcome_turn_takes_its_place() {
    let (mut app, _events) = start();
    let id = chat_with_greetings(&mut app);
    let greetings = shown_chat(&app).turns[0].clone();
    let mut preview = greetings.clone();
    let swiped = said(&mut preview).clone();
    Arc::make_mut(&mut preview.turn).append_item(swiped, queued());
    reword(&mut preview, "");
    set_live(&mut app, Generate::Swipe(greetings.id));
    assert_shows(&mut app, "‹ 3/3 ›");
    app.handle_event(turn_event!(Start, &id, preview.clone()));
    app.handle_event(delta(&id, greetings.id, "Howdy."));
    assert_shows(&mut app, "  Howdy.");
    assert_shows(&mut app, "‹ 3/3 ›");
    assert_eq!(transcript(&app), ["Hi."]);
    app.handle_event(turn_event!(Discarded, &id, Some(greetings.clone()), stopped: false));
    assert!(app.live().is_none());
    assert_shows(&mut app, "‹ 1/2 ›");
    assert_hides(&mut app, "Howdy.");
    set_live(&mut app, Generate::Swipe(greetings.id));
    app.handle_event(turn_event!(Start, &id, preview.clone()));
    app.handle_event(delta(&id, greetings.id, "Howdy."));
    let mut kept = preview;
    reword(&mut kept, "Howdy.");
    app.handle_event(turn_event!(Stopped, &id, kept));
    assert!(app.live().is_none());
    assert_eq!(transcript(&app), ["Howdy."]);
    assert_shows(&mut app, "‹ 3/3 ›");
}

#[test]
fn a_continue_appends_its_deltas_to_the_shown_message() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "Go on.");
    let continued = add_model_turn(&app, &id, "  It was late.  ", "Hmm.");
    open_chat(&mut app, &id);
    set_live(&mut app, Generate::Continue(continued.id));
    let mut start = continued.clone();
    reword(&mut start, "It was late.");
    app.handle_event(turn_event!(Start, &id, start));
    for content in [" The dawn", " lingered."] {
        app.handle_event(delta(&id, continued.id, content));
    }
    assert_eq!(transcript(&app), ["Go on.", "It was late. The dawn lingered."]);
    let model = shown_chat(&app).turns[1].active().and_then(|message| message.reply.as_deref()).unwrap();
    assert_eq!(model.timing.content_duration, 0.5);
    assert_shows(&mut app, "  It was late. The dawn lingered.");
}

#[test]
fn the_mark_jumps_between_messages_and_the_window_follows() {
    let (mut app, _events) = start();
    let id = chat_with_turns(&mut app, 30);
    let buffer = draw(&mut app, 80, 24);
    assert!((0..app.layout.transcript).all(|y| buffer[(0, y)].symbol() != "┃"), "no mark without focus");
    to_transcript(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let newest = usize::from(row_of(&buffer, "message 29"));
    for y in [newest - 1, newest] {
        assert_eq!((buffer[(0, y as u16)].symbol(), fg_at(&buffer, 0, y as u16)), ("┃", P.accent), "mark on card rows");
    }
    assert_eq!(text_row(&buffer, newest as u16 - 2), "", "a blank between cards");
    assert_eq!(shown_chat(&app).marked(), Some(29));
    let blocks = &shown_transcript(&app).blocks;
    let starts: Vec<usize> = (0..blocks.len()).map(|at| blocks.start(at)).collect();
    let last = blocks.total() - usize::from(app.layout.transcript);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!((shown_chat(&app).marked(), shown_transcript(&app).top), (Some(28), starts[28].min(last)));
    press(&mut app, &[KeyCode::Down]);
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "message 30")));
    assert_eq!(shown_chat(&app).marked(), Some(29), "a mark on the last message stays put as one is appended");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(shown_chat(&app).marked(), None, "leaving the transcript clears the mark");
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!((app.focus, shown_transcript(&app).top), (Focus::Composer, 0), "from the composer, ctrl+home scrolls");
    to_transcript(&mut app);
    assert_eq!(shown_chat(&app).marked(), Some(30), "entering the transcript marks the last message");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(
        (shown_chat(&app).marked(), shown_transcript(&app).top),
        (Some(2), 0),
        "a message in the window leaves it still"
    );
    for code in [KeyCode::Char('g'), KeyCode::Char('G')] {
        press(&mut app, &[code]);
        let place = (shown_chat(&app).marked(), shown_transcript(&app).top, shown_transcript(&app).pinned);
        assert_eq!(place, (Some(2), 0, false), "{code:?} is unbound");
    }
    for (code, pinned) in [(KeyCode::End, true), (KeyCode::Home, false)] {
        press(&mut app, &[code]);
        draw(&mut app, 80, 24);
        assert_eq!(
            (shown_transcript(&app).pinned, shown_transcript(&app).top == 0, shown_chat(&app).marked()),
            (pinned, !pinned, Some(2)),
            "{code:?} scrolls only"
        );
    }
    let visible = usize::from(app.layout.transcript);
    press(&mut app, &[KeyCode::Down; 4]);
    assert_eq!((shown_chat(&app).marked(), shown_transcript(&app).top), (Some(6), 0), "still while each wholly in it");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(
        (shown_chat(&app).marked(), shown_transcript(&app).top),
        (Some(7), starts[7] - visible / 4),
        "one past the bottom lands a quarter down the window, the end of the one before above it"
    );
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!((shown_chat(&app).marked(), shown_transcript(&app).pinned), (Some(30), true));
}

#[test]
fn a_click_marks_its_message_and_ends_a_range() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    let at = |app: &mut App, text: &str| row_of(&draw(app, 80, 24), text);
    let y = at(&mut app, "message 27");
    click(&mut app, 6, y);
    let chat = shown_chat(&app);
    assert_eq!((app.focus, chat.anchor, chat.marked()), (Focus::Transcript, None, Some(27)), "click marks its message");
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    let y = at(&mut app, "message 29");
    click(&mut app, 6, y);
    let chat = shown_chat(&app);
    assert_eq!((chat.anchor, chat.marked()), (None, Some(29)), "a click ends a range on the one message");
}

#[test]
fn shift_selects_a_range_that_every_movement_key_extends() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    let place = |app: &App| (shown_chat(app).selection(), shown_transcript(app).top);
    let first_row = |app: &App, turn: usize| {
        shown_transcript(app).blocks.start(shown_chat(app).block_at(&shown_transcript(app).blocks, turn).unwrap())
    };
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    let buffer = draw(&mut app, 80, 24);
    let barred = |text: &str| buffer[(0, row_of(&buffer, text))].symbol() == "┃";
    assert_eq!(
        ["#28 User", "message 27", "#29 User", "message 28", "#30 User", "message 29"].map(barred),
        [false, false, true, true, true, true],
        "anchored at the mark, the mark one up, each message in the range drawn as the marked one"
    );
    let top = shown_transcript(&app).top;
    press(&mut app, &[KeyCode::Up; 3]);
    assert_eq!(place(&app), (Some((25, 29)), top), "plain up extends it, the window still while the mark is in it");
    press(&mut app, &[KeyCode::Up; 5]);
    assert_eq!(place(&app), (Some((20, 29)), first_row(&app, 20)), "and scrolled only as far as the mark's message");
    press(&mut app, &[KeyCode::PageUp]);
    assert_eq!(place(&app), (Some((13, 29)), first_row(&app, 13)), "to the message a window's height of rows above");
    press(&mut app, &[KeyCode::PageDown]);
    assert_eq!(place(&app), (Some((19, 29)), first_row(&app, 13)), "and below");
    press(&mut app, &[KeyCode::Down]);
    let bottom = first_row(&app, 20) + 2 - usize::from(app.layout.transcript);
    assert_eq!(place(&app), (Some((20, 29)), bottom), "down scrolls the mark's last row to the bottom");
    press(&mut app, &[KeyCode::Home]);
    assert_eq!(place(&app), (Some((0, 29)), 0), "home to the first message");
    for code in [KeyCode::Home, KeyCode::End, KeyCode::PageUp, KeyCode::PageDown] {
        chord(&mut app, code, KeyModifiers::SHIFT);
        assert_eq!(place(&app), (Some((0, 29)), 0), "shift+{code:?} is unbound");
    }
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    let bottom = first_row(&app, 29) + 2 - usize::from(app.layout.transcript);
    assert_eq!(place(&app), (Some((29, 29)), bottom), "ctrl+end to the last, back on the anchor a range of one");
    assert!(offered(&mut app).contains(&"Edit".to_owned()), "which acts as single selection");
    act(&mut app, "Edit");
    press(&mut app, &[KeyCode::PageUp]);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(shown_chat(&app).selection(), Some((29, 29)), "while editing, paging and ctrl+home only scroll");
    press(&mut app, &[KeyCode::Esc]);
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).anchor.is_none() && app.boxes.is_empty(), "esc ends the range and does nothing else");
    press(&mut app, &[KeyCode::Home]);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(place(&app), (Some((0, 1)), 0), "off screen, anchored where down starts");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    to_transcript(&mut app);
    let chat = shown_chat(&app);
    assert_eq!((chat.anchor, chat.marked()), (None, Some(29)), "leaving the transcript ends the range");
    let id = new_chat(&mut app);
    to_transcript(&mut app);
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "Hello.")));
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Tab, KeyCode::Delete]);
    assert!(app.menu().is_none() && shown_chat(&app).marked().is_none(), "empty on entry, no mark for tab or delete");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(shown_chat(&app).marked(), Some(0), "until down sets one");
}

#[test]
fn tab_and_delete_on_a_range_act_on_all_its_messages() {
    let (mut app, _events) = start();
    let id = chat_with_turns(&mut app, 5);
    draw(&mut app, 80, 24);
    mark(&mut app, 1);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move up", "Move down"]);
    let hidden = |app: &App| shown_chat(app).turns.iter().map(|turn| turn.hidden).collect::<Vec<_>>();
    act(&mut app, "Hide");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(hidden(&app), [false, true, true, false, false]);
    assert_eq!(offered(&mut app)[0], "Unhide", "while any is hidden");
    act(&mut app, "Unhide");
    assert_eq!(hidden(&app), [false; 5]);
    act(&mut app, "Move down");
    settle(&mut app);
    let moved = ["message 0", "message 4", "message 1", "message 2", "message 3"];
    assert_eq!((transcript(&app), shown_chat(&app).selection()), (moved.map(String::from).to_vec(), Some((2, 4))));
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move up"], "kept selected, at the last");
    press(&mut app, &[KeyCode::Home]);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move down"], "from the first");
    act(&mut app, "Delete");
    asks_delete(&mut app, "Delete 3 messages?", None);
    press(&mut app, &[KeyCode::Enter, KeyCode::Delete]);
    asks_delete(&mut app, "Delete 3 messages?", None);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    let chat = shown_chat(&app);
    assert_eq!(
        (transcript(&app), chat.anchor, chat.marked()),
        (vec!["message 2".to_owned(), "message 3".to_owned()], None, Some(0))
    );
    app.handle_event(turn_event!(Append, &id, add_model_turn(&app, &id, "Answer.", "")));
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    set_live(&mut app, Generate::Send(String::new()));
    assert!(offered(&mut app).is_empty(), "nothing while a reply generates, not even the reply's Itemization");
}

#[test]
fn off_screen_the_mark_jumps_from_the_turn_at_the_windows_top() {
    use super::chat::Key;
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    set_live(&mut app, Generate::Send(String::new()));
    if let Some(live) = &mut shown_chat_mut(&mut app).live {
        (live.content, live.received) = ("word ".repeat(400), true);
    }
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    let blocks = &shown_transcript(&app).blocks;
    let turn = |k| blocks.start(shown_chat(&app).block_at(blocks, k).unwrap());
    let live = blocks.start(blocks.position(&Key::Live).unwrap());
    let cases = [
        (0, turn(20) + 1, -1, 20),
        (0, turn(20) + 1, 1, 21),
        (0, turn(20), -1, 19),
        (0, turn(20), 1, 21),
        (5, turn(6) - 1, -1, 5),
        (29, turn(5) + 1, -1, 5),
        (29, turn(5), 1, 6),
        (0, live, -1, 29),
        (0, live + 1, 1, 29),
    ];
    for (marked, top, delta, next) in cases {
        mark(&mut app, marked);
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.place_window(top, &look, visible);
        press(&mut app, &[if delta < 0 { KeyCode::Up } else { KeyCode::Down }]);
        assert_eq!(shown_chat(&app).marked(), Some(next), "{marked} at {top}, {delta}");
    }
}

#[test]
fn slash_searches_the_transcript_and_n_steps_through_its_matches() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    let buffer = draw(&mut app, 80, 24);
    let (status, hidden) = (row(&buffer, 23), text_row(&buffer, 0));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    assert_eq!(text_row(&draw(&mut app, 80, 24), 0), "  🔍", "the line as soon as / opens the search");
    type_text(&mut app, "MESSAGE 1");
    let buffer = draw(&mut app, 80, 24);
    let shown = [text_row(&buffer, 0), buffer[(79, 0)].symbol().to_owned(), row(&buffer, 23)];
    let kept = ["  🔍 MESSAGE 1".to_owned(), "│".to_owned(), status];
    assert_eq!(shown, kept, "over the transcript's top row, its scrollbar and the status bar kept");
    let marked = shown_chat(&app).marked();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 10, 0);
    assert_eq!((shown_chat(&app).marked(), app.drag.is_none()), (marked, true), "a click on the line does nothing");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 10, 0);
    let copied = drag_copy(&mut app, (10, 3), (4, 0));
    assert!(!copied.contains(hidden.trim()), "a drag onto the line stops below it: {copied:?}, {hidden:?}");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.search.is_none());
    let (blocks, turns) = (&shown_transcript(&app).blocks, &shown_chat(&app).turns);
    let block = |message: &Uuid| {
        let turn = turns.iter().find(|turn| turn.active().unwrap().id == *message).unwrap();
        blocks.start(blocks.position(&super::chat::Key::Turn(turn.id)).unwrap())
    };
    let found: Vec<usize> =
        shown_transcript(&app).matches.iter().map(|(_, message, line)| block(message) + 1 + line).collect();
    assert_eq!(found.len(), 11, "message 1 and message 10 to 19, whatever the case");
    assert_eq!(shown_transcript(&app).top, found[0]);
    let buffer = draw(&mut app, 80, 24);
    let y = (found[0] - shown_transcript(&app).top) as u16;
    assert_eq!(text_row(&buffer, y), "      message 1", "at the card column of #30");
    assert_eq!((buffer[(6, y)].bg, buffer[(6, y)].fg), (P.accent, P.on_accent), "match the search is on, on-accent");
    assert!(buffer[(6, y)].modifier.contains(Modifier::BOLD));
    assert_eq!((buffer[(5, y)].bg, buffer[(15, y)].bg), (P.base, P.base), "only the run that matches");
    for (current, look) in [(1, (P.search, P.search_text)), (99, (P.accent, P.on_accent))] {
        app.transcript_mut().expect("a chat is shown").current = current;
        let buffer = draw(&mut app, 80, 24);
        assert_eq!((buffer[(6, y)].bg, buffer[(6, y)].fg), look, "the kept window follows match {current}, clamped");
    }
    if let Some(&next) = found.iter().find(|&&at| at > found[0] && at - shown_transcript(&app).top < 20) {
        let y = (next - shown_transcript(&app).top) as u16;
        let search = Color::Rgb(0x44, 0x7b, 0xa7);
        assert_eq!((buffer[(6, y)].bg, buffer[(6, y)].fg), (search, P.text), "other matches on accent 70% to black");
    }
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!((shown_transcript(&app).current, shown_transcript(&app).top), (1, found[1]));
    press(&mut app, &[KeyCode::Char('N'), KeyCode::Char('N')]);
    assert_eq!(shown_transcript(&app).current, 10, "wrapping");
    assert_eq!(shown_transcript(&app).top, found[10].min(shown_transcript(&app).blocks.total() - 20));
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "zebra");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.search.is_none() && shown_transcript(&app).query == "MESSAGE 1", "esc closes prompt, search stands");
    press(&mut app, &[KeyCode::Char('/'), KeyCode::Enter]);
    let buffer = draw(&mut app, 80, 24);
    assert!(shown_transcript(&app).matches.is_empty(), "a search for nothing");
    assert!((0..20).all(|y| (0..80).all(|x| ![P.accent, P.search].contains(&buffer[(x, y)].bg))), "clears highlights");
}

#[test]
fn the_marked_messages_actions_open_in_a_menu_and_run() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), User("second"), Model("Answer.", "Hmm.")]);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Tab]);
    let menu = popup(&app).expect("tab opens the menu");
    assert_eq!(
        (menu.title.as_deref(), menu.detail.as_deref(), highlighted(&app).as_deref()),
        (None, None, Some("Hide"))
    );
    for (keys, label, why) in [
        (&[KeyCode::Tab][..], "Delete", "tab moves the highlight"),
        (&[KeyCode::Down], "Move up", "down moves it too"),
        (&[KeyCode::Up, KeyCode::Up], "Hide", "and up"),
        (&[KeyCode::Up], "Itemization", "wrapping"),
        (&[KeyCode::Tab], "Hide", "both ways"),
        (&[KeyCode::Char('j'), KeyCode::Right, KeyCode::BackTab], "Hide", "every other key does nothing"),
    ] {
        press(&mut app, keys);
        assert_eq!(highlighted(&app).as_deref(), Some(label), "{why}");
    }
    draw(&mut app, 80, 30);
    let (top, composer_y) = (shown_transcript(&app).top, app.layout.composer_top() + 1);
    app.handle_input(Event::Paste("pasted".to_owned()));
    click(&mut app, 10, composer_y);
    assert_eq!(
        (composer(&app), shown_transcript(&app).top, app.focus),
        ("", top, Focus::Transcript),
        "paste and click do nothing"
    );
    assert_eq!((draw(&mut app, 80, 30), app.layout.prompt).1, 0, "nothing docks");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.menu().is_none() && app.focus == Focus::Transcript, "esc closes it");
    mark(&mut app, 0);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move down", "Edit"]);
    mark(&mut app, 1);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move up", "Move down", "Edit"]);
    connect(&mut app);
    mark(&mut app, 2);
    assert_eq!(offered(&mut app).last().map(String::as_str), Some("Continue"), "a connection that continues a message");
    mark(&mut app, 0);
    act(&mut app, "Hide");
    assert!(app.menu().is_none() && app.focus == Focus::Transcript, "enter runs it and closes the menu");
    let buffer = draw(&mut app, 80, 30);
    let y = row_of(&buffer, "· Hidden");
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), "Hidden"), y), P.warning, "the tag in the warning colour");
    assert!(shown_chat(&app).turns[0].hidden, "the transcript patched from the action's return");
    act(&mut app, "Unhide");
    assert_hides(&mut app, "· Hidden");
    let originals: Vec<Uuid> = shown_chat(&app).turns.iter().map(|turn| turn.id).collect();
    act(&mut app, "Move down");
    assert_eq!(
        (offered(&mut app), transcript(&app)[0].as_str()),
        (Vec::new(), "first"),
        "busy until the move's answer lands, nothing offered"
    );
    settle(&mut app);
    assert_eq!(
        (transcript(&app), shown_chat(&app).marked()),
        (vec!["second".to_owned(), "first".to_owned(), "Answer.".to_owned()], Some(1)),
        "the mark goes along"
    );
    let shown: Vec<bool> = shown_chat(&app).turns.iter().map(|turn| originals.contains(&turn.id)).collect();
    assert_eq!(shown, [false, false, true], "the moved pair copied, the rest shared");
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
    assert!(app.menu().is_none() && transcript(&app).len() == 3, "keep closes it");
    act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!((transcript(&app), app.focus), (vec!["first".to_owned(), "Answer.".to_owned()], Focus::Transcript));
    assert!(app.menu().is_none());
    mark(&mut app, 1);
    act(&mut app, "Itemization");
    assert!(matches!(app.boxes.last(), Some(Surface::Itemization(_))));
    press(&mut app, &[KeyCode::Esc]);
    press(&mut app, &[KeyCode::Tab]);
    set_live(&mut app, Generate::Send(String::new()));
    app.refresh();
    let items = popup(&app).map(|popup| popup.items.clone()).unwrap_or_default();
    let streaming = ["Copy reasoning", "Itemization"];
    assert_eq!(items, streaming, "while a reply streams, Copy reasoning and Itemization, never Remove reasoning");
    press(&mut app, &[KeyCode::Esc]);
    shown_chat_mut(&mut app).live = None;
    press(&mut app, &[KeyCode::Tab]);
    app.perform(Action::CreateChat);
    assert!(app.menu().is_none(), "another chat closes it");

    let (mut app, _events) = start();
    chat_with_greetings(&mut app);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Edit", "Itemization", "Delete swipe"]);
    assert_shows(&mut app, "‹ 1/2 ›");
    act(&mut app, "Delete swipe");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter, KeyCode::Tab]);
    assert_eq!(popup(&app).unwrap().items, ["Itemization"], "busy until the answer lands");
    settle(&mut app);
    assert_eq!(popup(&app).unwrap().items, ["Hide", "Delete", "Edit", "Itemization"], "relisted for copy");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((transcript(&app), app.flashed()), (vec!["Hello.".to_owned()], None), "a swipe is no message");
    assert_hides(&mut app, "‹ 1/2 ›");
    assert!(!offered(&mut app).contains(&"Delete swipe".to_owned()));
}

#[test]
fn ctrl_c_and_the_copy_actions_put_a_messages_stored_text_on_the_clipboard() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "Run:\r\n~~~sh\nls\n~~~");
    let said = "    indented\n\n```rust\nfn main() {\n}\n```\n\n- step\n\n  ```\n\n  echo hi\n  ```\n\n```\n```";
    let reply = add_model_turn(&app, &id, said, "Think.");
    open_chat(&mut app, &id);
    app.ui.render_markdown = false;
    draw(&mut app, 80, 40);
    mark(&mut app, 1);
    let offers = ["Hide", "Delete", "Move up", "Edit", "Edit reasoning", "Copy reasoning"];
    assert_eq!(offered(&mut app), [&offers[..], &["Remove reasoning", "Copy code", "Itemization"]].concat());
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy(said)));
    act(&mut app, "Copy reasoning");
    assert_eq!(app.output.pop(), Some(clipboard::copy("Think.")));
    act(&mut app, "Copy code");
    let rows = vec!["rust · fn main() {".to_owned(), "code · echo hi".to_owned(), "code · ".to_owned()];
    assert_eq!(asked(&app), (Some("Copy code".to_owned()), None, rows), "fenced blocks, though markdown is off");
    backs_to_menu(&mut app, "Copy code");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!((app.output.pop(), app.menu().is_none()), (Some(clipboard::copy("\necho hi\n")), true), "unfenced");
    mark(&mut app, 0);
    chord(&mut app, KeyCode::Char('C'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.output.pop(), Some(clipboard::copy("Run:\r\n~~~sh\nls\n~~~")), "as stored, line ends too");
    act(&mut app, "Copy code");
    assert_eq!(app.output.pop(), Some(clipboard::copy("ls\n")), "a single block at once");
    act(&mut app, "Hide");
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    ctrl(&mut app, 'c');
    let range = format!("User: Run:\n~~~sh\nls\n~~~\n\nAssistant: {said}");
    assert_eq!(app.output.pop(), Some(clipboard::copy(&range)), "a range as plain text, the hidden message too");
    set_live(&mut app, Generate::Swipe(reply.id));
    ctrl(&mut app, 'c');
    assert!(app.output.is_empty(), "no copy of a range holding the message being written");
    press(&mut app, &[KeyCode::Esc]);
    mark(&mut app, 1);
    assert_eq!(offered(&mut app), ["Itemization"], "no copies of the message being written");
    ctrl(&mut app, 'c');
    assert!(app.output.is_empty(), "nor ctrl+c");
    mark(&mut app, 0);
    assert_eq!(offered(&mut app), ["Copy code"], "every other message keeps them");
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy("Run:\r\n~~~sh\nls\n~~~")), "and ctrl+c");
}

#[test]
fn the_delete_key_asks_to_delete_the_marked_turn_whole() {
    let (mut app, _events) = start();
    chat_with_greetings(&mut app);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Delete]);
    asks_delete(&mut app, "Delete?", None);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.menu().is_none(), "esc closes it, with no menu to go back to");
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Delete]);
    assert!(app.menu().is_none(), "nothing while a reply generates");
    shown_chat_mut(&mut app).live = None;
    press(&mut app, &[KeyCode::Delete, KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    assert!(app.menu().is_none() && transcript(&app).is_empty(), "the turn goes with both its swipes");
}

#[test]
fn the_message_menu_opens_at_the_header_inside_the_transcript() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 2);
    to_transcript(&mut app);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    let header = row_of(&buffer, "#1 User");
    assert_eq!((fg_at(&buffer, 2, header + 1), buffer[(4, header + 2)].bg), (P.border_accent, P.selected_bg));
    let narrow = draw(&mut app, 24, 12);
    assert_eq!(cells(&narrow, header + 4, 2, 14), "│   Move … │", "capped at half the screen width, longer labels cut");

    let (mut app, _events) = start();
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
    press(&mut app, &[KeyCode::Down]);
    let (session, look, visible) = app.session().expect("a chat is shown");
    let blocks = &session.transcript.blocks;
    let start = blocks.start(session.chat.block_at(blocks, 1).unwrap());
    session.place_window(start + 1, &look, visible);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(
        (text_row(&buffer, 0), cells(&buffer, 1, 2, 3)),
        ("┃     message 1".to_owned(), "╭".to_owned()),
        "on the first visible row with the header scrolled off"
    );
    let top = shown_transcript(&app).top;
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    assert_eq!(shown_transcript(&app).top, top, "the wheel does nothing");
    press(&mut app, &[KeyCode::Esc]);
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 0).contains("#2 User") && cells(&buffer, 1, 2, 3) == "╭", "scrolled to the mark");
}

#[test]
fn a_message_and_its_reasoning_are_edited_in_the_card() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), Model("Answer.", "Hmm.")]);
    mark(&mut app, 0);
    act(&mut app, "Edit");
    assert!(app.focus == Focus::Transcript && app.menu().is_none());
    assert_shows(&mut app, "  editing (enter: save, esc: cancel)");
    type_text(&mut app, " edited");
    press(&mut app, &[KeyCode::Tab, KeyCode::Delete]);
    assert!(app.menu().is_none(), "tab and delete are swallowed");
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
    space(&mut app);
    assert_shows(&mut app, "    Thought it through.");
}

#[test]
fn the_arrows_swipe_the_tail_turn_with_no_text_typed() {
    let (mut app, _events) = start();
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
fn the_number_commands_delete_hide_and_unhide_messages_by_number() {
    let (mut app, _events) = start();
    command(&mut app, "hello");
    assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty());
    chat_with_turns(&mut app, 5);
    command(&mut app, "/delete");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /delete <n,n-m>"));
    let buffer = draw(&mut app, 80, 24);
    let above = app.layout.composer_top() - 1;
    assert_eq!((row(&buffer, above), fg_at(&buffer, 2, above)), ("  usage: /delete <n,n-m>".to_owned(), P.error));
    assert_eq!((row(&buffer, above + 1), app.layout.transcript), ("─".repeat(80), 19), "a row from the transcript");
    let hidden = |app: &App| shown_chat(app).turns.iter().map(|turn| turn.hidden).collect::<Vec<_>>();
    command(&mut app, "/hide 4, 2 - 3,3");
    assert_eq!(hidden(&app), [false, true, true, true, false]);
    command(&mut app, "/unhide 5-3");
    assert_eq!(hidden(&app), [false, true, false, false, false]);
    command(&mut app, "/hide x");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /hide <n,n-m>"));
    command(&mut app, "/delete 2,6-4");
    assert_eq!(refused(&mut app).as_deref(), Some("no message #6; the chat has 5 messages"));
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["/delete 1", "/hide 1", "/unhide 2"] {
        command(&mut app, text);
        assert_eq!(composer(&app), text, "{text}: nothing while a reply generates, the text kept");
        assert_eq!(refused(&mut app), None);
    }
    shown_chat_mut(&mut app).live = None;
    assert_eq!(hidden(&app), [false, true, false, false, false]);
    command(&mut app, "/delete 4-3,1");
    settle(&mut app);
    assert_eq!(transcript(&app), ["message 1", "message 4"]);
}

#[test]
fn goto_marks_a_message_by_number_and_brings_it_into_view() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    let place = |app: &App| (app.focus, shown_chat(app).marked(), shown_transcript(app).top);
    let unmoved = place(&app);
    let refusals = [("/goto 3-4", "usage: /goto <n>"), ("/goto 31", "no message #31; the chat has 30 messages")];
    for (text, refusal) in refusals {
        command(&mut app, text);
        assert_eq!((refused(&mut app).as_deref(), place(&app)), (Some(refusal), unmoved), "{text}: nothing moves");
    }
    let blocks = &shown_transcript(&app).blocks;
    let starts: Vec<usize> = (0..blocks.len()).map(|at| blocks.start(at)).collect();
    let visible = usize::from(app.layout.transcript);
    command(&mut app, "/goto 8");
    let jumped = (Focus::Transcript, Some(7), starts[7] - visible / 4);
    assert_eq!(place(&app), jumped, "marked and focused, a quarter down the window");
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/goto 10");
    assert_eq!(place(&app), (Focus::Transcript, Some(9), jumped.2), "in the window it stays still, mid-reply");
    command(&mut app, "/goto 31");
    let pinned = (app.focus, shown_chat(&app).marked(), shown_transcript(&app).pinned);
    assert_eq!(pinned, (Focus::Transcript, Some(29), true), "the reply's number scrolls to the end");
    assert!(rows(&draw(&mut app, 80, 24)).iter().any(|row| row.starts_with("  #31 ")), "the reply in view");
    command(&mut app, "/goto 32");
    assert_eq!(refused(&mut app).as_deref(), Some("no message #32; the chat has 31 messages"));
    shown_chat_mut(&mut app).live = None;
    mark(&mut app, 29);
    act(&mut app, "Edit");
    type_text(&mut app, " edited");
    command(&mut app, "/goto 1");
    let edited = shown_chat(&app).edit.as_ref().map(|edit| edit.editor.text().to_owned());
    assert_eq!((place(&app), edited.as_deref()), ((Focus::Transcript, Some(0), 0), Some("message 29 edited")));
    assert_eq!(text_row(&draw(&mut app, 80, 24), 1), "┃     message 0", "drawn marked at the top, the edit open");
    type_text(&mut app, "!");
    assert!(rows(&draw(&mut app, 80, 24)).iter().any(|row| row.contains("message 29 edited!")), "back to the edit");
}

#[test]
fn a_rule_marks_where_the_last_prompt_s_history_began_and_c_jumps_to_it() {
    let (mut app, _events) = start();
    app.ui.show_message_timestamps = false;
    let id = app.runtime.create_chat(false);
    for n in 0..30 {
        add_user_turn(&app, &id, &format!("message {n}"));
    }
    let named = app.runtime.with_chat(&id, |chat| chat.path()[3].id).unwrap();
    let reply = add_model_turn(&app, &id, "Reply.", "").active().unwrap().id;
    let message = Candidate::new(CandidateKind::ChatMessage, Role::User, String::new(), 0, Collector::Transcript);
    let kept = Candidate { parent_id: Some(named.to_string()), ..message };
    let plan = Plan { rejected: vec![EvictionRun::default()], ..Plan::new(vec![kept]) };
    let snapshot = Snapshot::from_plan(plan, synthetic_inputs(), None, RequestType::Completion, None);
    staging::populate(&app.runtime, &id, |chat| chat.keep_snapshot(reply, snapshot));
    assert!(app.runtime.flush().is_empty());
    app.runtime.close_chat(&id).unwrap();
    open_chat(&mut app, &id);
    wait_until(&mut app, |app| shown_chat(app).context_marker(&app.ui) == Some(3) && !shown_chat(app).loading());
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Char('c')]);
    assert_eq!(shown_chat(&app).marked(), Some(3), "c marks the message under the rule");
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "last prompt starts here");
    let rule = format!("  {} last prompt starts here {}", "─".repeat(25), "─".repeat(26));
    assert_eq!((y, text_row(&buffer, y), fg_at(&buffer, 2, y)), (5, rule, P.dim), "a quarter down the window");
    assert_eq!(text_row(&buffer, y + 2), "┃  #4 User", "the marked message under it");
    assert_eq!((buffer[(0, y)].symbol(), buffer[(0, y + 2)].symbol()), (" ", "┃"), "the rule never marked");
    assert_eq!(drag_copy(&mut app, (2, y), (20, y + 3)), "message 3", "nor copied");
    app.ui.show_context_marker = false;
    mark(&mut app, 10);
    press(&mut app, &[KeyCode::Char('c')]);
    assert_eq!(shown_chat(&app).marked(), Some(10), "off, c does nothing");
    assert_hides(&mut app, "last prompt starts here");
}

#[test]
fn stopping_a_generation_returns_before_the_backend_answers_its_abort() {
    let (mut app, _events) = start();
    let gate = Gate::default();
    let held = gate.clone();
    let requests = routes().route(KOBOLDCPP, move |path, body| match path {
        "/api/extra/abort" => http::Answer::Held(Vec::new(), held.clone()),
        _ => koboldcpp_backend(path, body).into(),
    });
    let id = new_chat(&mut app);
    connect(&mut app);
    let request =
        Request::new(&Backend::default(), "Stub", "http://127.0.0.1:1", Vec::new(), String::new(), |_| String::new());
    let request = Some(Arc::new(request));
    app.runtime.with_chat(&id, |chat| (chat.streaming, chat.active_request) = (true, request)).unwrap();
    set_live(&mut app, Generate::Send("Hi".to_owned()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    while requests.arrived().path != "/api/extra/abort" {}
    assert_eq!(take_report(&mut app), None, "the stop was taken");
    press(&mut app, &[KeyCode::Up]);
    draw(&mut app, 80, 24);
    gate.open();
}

#[test]
fn a_selection_leaves_with_its_chat_while_another_opens() {
    let (mut app, _events) = start();
    let other = saved_chat(&app, "Other");
    let left = new_chat(&mut app);
    command(&mut app, "/send The quick brown fox");
    let y = row_of(&draw(&mut app, 40, 20), "The quick");
    hold(&mut app, (9, y), (14, y));
    assert!(shown_session(&app).selection.on);
    app.perform(Action::OpenChat(other.clone()));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 14, y);
    assert!(app.chat().is_none() && app.output.is_empty(), "the release copies nothing while Other opens");
    app.handle_event(StreamEvent::OpenFailed { chat_id: other, error: Error::ChatNotLoaded });
    let selection = &shown_session(&app).selection;
    assert!(shown_chat(&app).id == left && selection.anchor.is_none(), "back without it as Other fails to open");
    assert_eq!(app.notice, Some(Report::Failure("Chat not loaded.".to_owned())), "the failure outlives the switch");
}

#[test]
fn a_drag_selects_nothing_once_its_start_is_gone() {
    let (mut app, _events) = start();
    let parked = chat_of(&mut app, &[User("Parked here")]);
    let id = chat_of(&mut app, &[User("The quick brown fox")]);
    let y = row_of(&draw(&mut app, 40, 20), "The quick");
    let copies = |app: &mut App| {
        mouse(app, MouseEventKind::Drag(MouseButton::Left), 14, y);
        mouse(app, MouseEventKind::Up(MouseButton::Left), 14, y);
        advance(1000);
        !app.output.is_empty()
    };
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 9, y);
    let error = Error::NotLoaded { chat: "Fox".to_owned(), source: Box::new(Error::ChatNotLoaded) };
    app.handle_event(StreamEvent::LoadFailed { chat_id: id, error });
    assert_eq!(shown_chat(&app).id, parked);
    assert!(!copies(&mut app), "its chat replaced mid-drag, the release copies nothing");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 9, y);
    draw(&mut app, 41, 20);
    assert!(!copies(&mut app), "nor after a resize mid-drag");
}

#[test]
fn the_activity_row_focuses_the_transcript_and_selects_nothing() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    set_live(&mut app, Generate::Send(String::new()));
    draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!(layout.activity, 2);
    for y in [layout.transcript, layout.transcript + 1] {
        app.focus = Focus::Composer;
        drag(&mut app, (10, y), (20, y));
        assert!(app.focus == Focus::Transcript && app.output.is_empty());
    }
    hold(&mut app, (4, 0), (10, layout.transcript + 1));
    let (_, head) = shown_session(&app).selection_bounds().unwrap();
    assert!(
        shown_transcript(&app).blocks.start(head.0) + head.1
            < shown_transcript(&app).top + usize::from(layout.transcript),
        "the drag stays on the transcript's drawn rows"
    );
}

#[test]
fn the_history_logs_a_sent_text_trimmed_and_reads_each_entry_s_age() {
    let (mut app, _events) = start();
    send_all(&mut app, &["  hello  "]);
    assert_eq!(app.history[0].text, "hello", "trimmed before it is logged");
    let age = |seconds: i64| super::completion::entry_age(ago(&app, seconds), app.wall_now());
    assert_eq!(
        [age(0), age(9), age(10), age(59), age(60), age(3599), age(3600), age(86_399), age(86_400), age(365 * 86_400)],
        ["now", "now", "10s", "59s", "1m", "59m", "1h", "23h", "1d", "1y"]
    );
}

#[test]
fn a_history_failure_is_reported_once_until_a_write_succeeds() {
    let (mut app, _events) = start();
    let mark = logfile::mark();
    new_chat(&mut app);
    let file = paths().chats_dir.with_file_name("history.jsonl");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    command(&mut app, "/inspect");
    let Some(Report::Failure(text)) = app.notice.clone() else { panic!("the failure is shown: {:?}", app.notice) };
    assert!(text.starts_with("input history: "), "{text}");
    assert_eq!(logfile::errors_since(mark, &text).len(), 1, "and logged");
    command(&mut app, "/inspect");
    assert_eq!((app.notice.is_some(), logfile::errors_since(mark, &text).len()), (false, 1), "a repeat is dropped");
    fs::remove_dir(&file).unwrap();
    command(&mut app, "/inspect");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    command(&mut app, "/inspect");
    let shown = (app.notice.is_some(), logfile::errors_since(mark, &text).len());
    assert_eq!(shown, (true, 2), "a successful write clears it");
}

#[test]
fn a_settings_failure_in_a_parked_chat_is_only_logged_until_the_chat_is_shown() {
    let (mut app, _events) = start();
    let parked = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    let other = new_chat(&mut app);
    chmod_auth(0o644);
    let mark = logfile::mark();
    let refreshed = |app: &mut App| app.handle_event(StreamEvent::Refreshed { chat_id: parked.clone() });
    refreshed(&mut app);
    refreshed(&mut app);
    assert!(app.notice.is_none(), "not on the shown chat's notice row");
    assert_eq!(logfile::errors_since(mark, "permissions 0644").len(), 1, "but in the log, once until it changes");
    open_chat(&mut app, &parked);
    let shown = matches!(&app.notice, Some(Report::Failure(text)) if text.contains("permissions 0644"));
    assert!(shown, "reported once the chat is shown: {:?}", app.notice);
    assert_eq!(logfile::errors_since(mark, "permissions 0644").len(), 1, "without logging it again");
    open_chat(&mut app, &other);
    let mark = logfile::mark();
    refreshed(&mut app);
    assert_eq!(logfile::errors_since(mark, "permissions 0644").len(), 0, "nor again, parked once more, unchanged");
    chmod_auth(0o640);
    refreshed(&mut app);
    chmod_auth(0o644);
    refreshed(&mut app);
    app.set_notice(None);
    open_chat(&mut app, &parked);
    let again = matches!(&app.notice, Some(Report::Failure(text)) if text.contains("permissions 0644"));
    assert!(again, "but again once it changed and came back while parked: {:?}", app.notice);
    chmod_auth(0o600);
    app.refresh();
    open_chat(&mut app, &other);
    chmod_auth(0o644);
    let mark = logfile::mark();
    refreshed(&mut app);
    assert_eq!(logfile::errors_since(mark, "permissions 0644").len(), 1, "logged again after a read succeeded shown");
}

#[test]
fn a_refresh_failure_reported_again_after_an_undrawn_replacement_is_logged_once() {
    let (mut app, _events) = start();
    on_openrouter_defaults(&app);
    app.perform(Action::OpenSettings);
    chmod_auth(0o644);
    let mark = logfile::mark();
    app.refresh();
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    app.refresh();
    let shown = matches!(&app.notice, Some(Report::Failure(text)) if text.contains("permissions 0644"));
    assert!(shown, "reported again once replaced before a draw: {:?}", app.notice);
    assert_eq!(logfile::errors_since(mark, "permissions 0644").len(), 1, "but logged once");
}

#[test]
fn a_settings_failure_is_reported_once_in_each_chat_until_its_message_changes_or_a_read_succeeds() {
    let mode = |report: &Report| match report {
        Report::Failure(text) => text.split("permissions ").nth(1).map_or(text.clone(), |rest| rest[..4].to_owned()),
        Report::Notice(text) => panic!("a notice, {text:?}"),
    };
    let taken = |app: &mut App| app.notice.take().as_ref().map(mode);
    let rename = |app: &mut App| app.perform(Action::RenameChat("Renamed".to_owned()));
    let (mut app, _events) = start();
    let first = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    let second = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    chmod_auth(0o644);
    rename(&mut app);
    assert_eq!(taken(&mut app).as_deref(), Some("0644"));
    rename(&mut app);
    assert_eq!(taken(&mut app), None, "a repeat is dropped");
    open_chat(&mut app, &first);
    assert_eq!(taken(&mut app).as_deref(), Some("0644"), "each chat reports it once");
    open_chat(&mut app, &second);
    open_chat(&mut app, &first);
    assert_eq!(taken(&mut app), None, "however often it is shown");
    chmod_auth(0o640);
    rename(&mut app);
    assert_eq!(taken(&mut app).as_deref(), Some("0640"), "a new message");
    chmod_auth(0o600);
    rename(&mut app);
    chmod_auth(0o640);
    rename(&mut app);
    assert_eq!(taken(&mut app).as_deref(), Some("0640"), "or a read that succeeded between");
    let notice = |app: &App| app.notice.as_ref().map(mode);
    app.perform(Action::OpenLibrary);
    chmod_auth(0o604);
    rename(&mut app);
    assert_eq!(notice(&app).as_deref(), Some("0604"), "over a box too");
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && app.notice.is_none(), "once drawn, it is not reported again when the box closes");
    app.perform(Action::OpenLibrary);
    chmod_auth(0o606);
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    assert_eq!(notice(&app).as_deref(), Some("Not now."), "the action's own failure replaced it before a draw");
    draw(&mut app, 80, 24);
    app.refresh();
    assert_eq!(notice(&app).as_deref(), Some("0606"), "so the next refresh shows it");

    let (mut app, _events) = start();
    on_openrouter_defaults(&app);
    app.perform(Action::OpenSettings);
    chmod_auth(0o644);
    app.refresh();
    assert_eq!(app.notice.take().as_ref().map(mode).as_deref(), Some("0644"), "with no chat shown");
    app.refresh();
    assert_eq!(app.notice, None, "remembered by the app");
}

#[test]
fn up_and_down_walk_the_history_from_an_empty_composer() {
    let (mut app, _events) = start();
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
    ctrl(&mut app, 'z');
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
    let (mut app, _events) = start();
    alt(&mut app, 'h');
    assert!(app.dock.is_none(), "no entry, no dock");
    let history = app.runtime.history();
    for (text, seconds) in [("two\nlines", 3 * 86_400), ("minutes", 180), ("just now", 2)] {
        history.append(text, ago(&app, seconds), 1000).unwrap();
    }
    to_transcript(&mut app);
    alt(&mut app, 'h');
    assert!(app.dock.is_none(), "only with the composer focused");
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    alt(&mut app, 'h');
    assert_eq!(
        dock_rows(&mut app),
        [
            "❯ just now                                                                 now",
            "  minutes                                                                   3m",
            "  two lines                                                                 3d",
        ],
        "read again from the file, newest first, each on one line with its age"
    );
    type_text(&mut app, "ES");
    assert_eq!(dock_values(&mut app), ["minutes", "two\nlines"], "a substring, any case");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Down]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 1);
    press(&mut app, &[KeyCode::Enter]);
    assert!(composer(&app) == "two\nlines" && app.dock.is_none(), "enter puts the entry in the composer");
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "ES", "a step");
    alt(&mut app, 'h');
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "minutes", "tab takes the row and keeps the dock");
    assert_eq!(dock_values(&mut app), ["minutes"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "minutes");
    replace(&mut app, "zzz");
    alt(&mut app, 'h');
    assert!(app.dock.is_none(), "nothing holds the text");
}

#[test]
fn the_card_header_follows_its_switches_and_its_token_figures() {
    let (mut app, _events) = start();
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
    let Some(model) = &mut said(&mut shown_chat_mut(&mut app).turns[0]).reply else { unreachable!() };
    (model.timing.content_duration, model.timing.reasoning_duration) = (0.0, -1.0);
    assert_eq!(header(&app), format!("{name} · koboldcpp · m · 15t"), "no duration above zero, none shown");
    app.ui.show_message_duration = false;
    for (figures, count, why) in [
        (Figures { content_tokens: Some(0), ..figures }, " · 3t", "a content count of zero is a count"),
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
    let (mut app, _events) = start();
    let figures = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        content_duration: 1.5,
        reasoning_duration: 0.25,
        received: Some(0.75),
    };
    let id = figured_chat(&mut app, figures);
    let queued_at = super::format::timestamp(Some(queued()));
    assert_eq!(card_rows(&app)[1], "   Answer.", "hidden by default");
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    let model = shown_chat(&app).turns[0].active().and_then(|message| message.reply.as_deref()).unwrap();
    let received_at = super::format::timestamp(model.timing.reply_received_time);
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
    open_chat(&mut app, &id);
    let turn = shown_chat(&app).turns[0].id;
    let later = ashyo::chat::Timestamp::from_jiff(queued().jiff() + jiff::SignedDuration::from_secs(4)).unwrap();
    set_live(&mut app, Generate::Swipe(turn));
    app.handle_event(StreamEvent::Delta {
        chat_id: id,
        turn_id: turn,
        content: "Again.".to_owned(),
        reasoning: String::new(),
        timing: Timing { content_duration: 3.0, reasoning_duration: 0.5, reply_received_time: Some(later) },
    });
    app.ui.show_message_token_count = true;
    let rows = card_rows(&app);
    assert_eq!(rows[4..6], ["   Generation time: 3.00s", "   Thinking time: 0.50s"], "a swipe shows its live timing");
    let figured = rows.iter().filter(|row| row.contains("Token rate") || row.ends_with(" · 15t")).count();
    assert_eq!(figured, 0, "and no token figure of the alternate it replaces: {rows:#?}");
}

#[test]
fn a_continue_shows_the_reply_s_counts_from_before_it_until_it_finishes() {
    let (mut app, _events) = start();
    let figures = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        content_duration: 1.5,
        reasoning_duration: 0.25,
        received: None,
    };
    let id = figured_chat(&mut app, figures);
    let stamp = |chat: &mut ashyo::chat::Chat| {
        let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[0]);
        turn.alternates[0].content_hash = Some(ashyo::chat::hash("Answer."));
        turn.id
    };
    let started = app.runtime.turn_view(&id, app.runtime.with_chat(&id, stamp).unwrap()).unwrap();
    (app.ui.show_message_token_count, app.ui.show_message_indices, app.ui.show_message_timestamps) =
        (true, false, false);
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    set_live(&mut app, Generate::Continue(started.id));
    app.handle_event(turn_event!(Start, &id, started.clone()));
    app.handle_event(StreamEvent::Delta {
        chat_id: id.clone(),
        turn_id: started.id,
        content: " More.".to_owned(),
        reasoning: String::new(),
        timing: Timing { content_duration: 2.0, reasoning_duration: 0.25, reply_received_time: None },
    });
    let rows = card_rows(&app);
    assert_eq!(rows[0].strip_suffix(" · koboldcpp · m · 15t").map(|_| rows[6].as_str()), Some("Token rate: 10.2 t/s"));
    assert_eq!(rows[7], "Answer. More.", "the counts from before the continue, its time and text as it streams");
    let mut finished = started;
    reword(&mut finished, "Answer. More.");
    app.handle_event(turn_event!(Finished, &id, finished));
    let rows = card_rows(&app);
    assert!(rows[0].ends_with(" · koboldcpp · m"), "a stale count hides from the header once it ends");
    assert_eq!(rows[6..8], ["Token rate: 13.1 t/s", "Answer. More."], "the timing lines keep the generation's own");
}

#[test]
fn a_system_message_shows_its_name_and_tree_role_in_the_text_colour() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("Hello."), System("The storm passes.")]);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "#2 System");
    let x = column_of(&row(&buffer, y), "System");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].modifier.contains(Modifier::BOLD)), (P.text, true));
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1[2], "❯   system: The storm passes.");
    assert_eq!(tree_colors(&mut app)[2], (P.text, false));
}

#[test]
fn the_message_commands_add_a_message_under_their_role() {
    use ashyo::chat::Role;
    let (mut app, _events) = start();
    let id = chat_of(&mut app, &[]);
    let send = "usage: /send [from=user|model|system] <text>";
    for (text, usage) in [("/send", send), ("/sysgen   ", "usage: /sysgen <prompt>")] {
        command(&mut app, text);
        assert_eq!(refused(&mut app).as_deref(), Some(usage), "{text}");
    }
    command(&mut app, "/send   Hello.  ");
    command(&mut app, "/send from=model Hi.");
    app.focus = Focus::Composer;
    app.handle_input(Event::Paste("/send from=system\nNight\nfalls.".to_owned()));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app), None);
    let added: Vec<(Role, &str)> = (shown_chat(&app).turns.iter())
        .map(|turn| turn.active().unwrap())
        .map(|message| (message.role, message.content.as_str()))
        .collect();
    let expected = [(Role::User, "Hello."), (Role::Assistant, "Hi."), (Role::System, "Night\nfalls.")];
    assert_eq!(added, expected, "the argument spans lines");
    let reply = add_turn(&app, &id, |chat| {
        let mut message = Message::model_as(chat, &Config::default(), Role::System);
        message.content = Arc::new("The storm passes.".into());
        message
    });
    shown_chat_mut(&mut app).put(reply);
    mark(&mut app, 3);
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Move up", "Edit", "Edit reasoning", "Itemization"]);
    set_live(&mut app, Generate::Sysgen(String::new()));
    let buffer = draw(&mut app, 80, 30);
    let y = row_of(&buffer, "#5 System");
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), "System"), y), P.system, "the reply streams as the system");
    command(&mut app, "/send More.");
    assert_eq!(refused(&mut app), None);
    assert_eq!((composer(&app), shown_chat(&app).turns.len()), ("/send More.", 4), "nothing, the text kept");
}

#[test]
fn a_cards_text_starts_at_its_roles_column() {
    let (mut app, events) = start();
    app.ui.show_message_timestamps = false;
    app.ui.reasoning_display = ReasoningDisplay::AlwaysExpanded;
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    let id = app.runtime.create_chat(false);
    for n in 1..=8 {
        add_user_turn(&app, &id, &format!("message {n}"));
    }
    add_user_turn(&app, &id, "Tell me a story.");
    open_chat(&mut app, &id);
    to_transcript(&mut app);
    let card = |app: &mut App, said: &str| {
        let buffer = draw(app, 80, 40);
        let y = row_of(&buffer, said);
        (text_row(&buffer, y - 1), text_row(&buffer, y))
    };
    assert_eq!(card(&mut app, "Tell me"), ("┃ #9 User".to_owned(), "┃    Tell me a story.".to_owned()), "#9 highest");
    let reply = add_turn(&app, &id, |chat| {
        let mut message = Message::model(chat, &Config::default());
        message.content = Arc::new("Here's a story.".into());
        message.reply_mut().reasoning = Arc::new("Hmm.".into());
        message.reply_mut().timing.content_duration = 1.5;
        message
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
    let lines: Vec<(usize, String)> = (header + 1..buffer.area.height)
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
    app.ui.show_message_indices = false;
    assert_eq!(card(&mut app, "Tell me"), ("┃ User".to_owned(), "┃ Tell me a story.".to_owned()), "indices hidden");
}

fn thought_chat(app: &mut App, tail: Option<&str>) -> String {
    app.ui.reasoning_display = ReasoningDisplay::LastExpanded;
    let mut said =
        vec![Model("Answer 1.", "Thought 1."), Model("Answer 2.", "Thought 2."), Model("Answer 3.", "Thought 3.")];
    said.extend(tail.map(User));
    chat_of(app, &said)
}

fn thoughts_open(app: &App) -> Vec<usize> {
    let rows = card_rows(app);
    (1..=3).filter(|n| rows.contains(&format!("     Thought {n}."))).collect()
}

fn space(app: &mut App) {
    press(app, &[KeyCode::Char(' ')]);
}

#[test]
fn space_folds_or_unfolds_the_marked_messages_reasoning_alone() {
    let (mut app, _events) = start();
    thought_chat(&mut app, None);
    assert_eq!(thoughts_open(&app), [3], "the display opens the last block");
    mark(&mut app, 0);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [1, 3], "that block alone");
    space(&mut app);
    assert_eq!(thoughts_open(&app), [3], "and back");
    mark(&mut app, 2);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [0usize; 0], "the last block, open by the display");
}

#[test]
fn space_does_nothing_on_a_message_without_reasoning() {
    let (mut app, _events) = start();
    thought_chat(&mut app, Some("No reasoning here."));
    mark(&mut app, 3);
    let revised = shown_chat(&app).revised();
    space(&mut app);
    assert_eq!((shown_chat(&app).revised(), thoughts_open(&app)), (revised, vec![3]), "nothing changes");
    assert_eq!(failure(&mut app), None, "and nothing is said");
}

#[test]
fn space_does_nothing_on_a_range_and_acts_once_it_narrows_to_one_message() {
    let (mut app, _events) = start();
    thought_chat(&mut app, None);
    draw(&mut app, 80, 24);
    mark(&mut app, 1);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    space(&mut app);
    assert_eq!((thoughts_open(&app), failure(&mut app)), (vec![3], None), "a range of two, silently");
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [2, 3], "a range back on one message is that message, as in the menu");
}

#[test]
fn ctrl_o_no_longer_folds_reasoning() {
    let (mut app, _events) = start();
    thought_chat(&mut app, None);
    ctrl(&mut app, 'o');
    to_transcript(&mut app);
    ctrl(&mut app, 'o');
    assert_eq!(thoughts_open(&app), [3], "from either pane");
}

#[test]
fn space_skips_the_swipe_being_generated_and_reaches_it_once_finished() {
    let (mut app, events) = start();
    let id = thought_chat(&mut app, None);
    let swiped = shown_chat(&app).turns[2].id;
    set_live(&mut app, Generate::Swipe(swiped));
    mark(&mut app, 1);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [0usize; 0], "the last block while the swipe has no reasoning folds");
    let mut thought = delta(&id, swiped, "");
    if let StreamEvent::Delta { reasoning, .. } = &mut thought {
        *reasoning = "Live thought.".to_owned();
    }
    events.send(thought).unwrap();
    app.drain_events();
    mark(&mut app, 2);
    let revised = shown_chat(&app).revised();
    space(&mut app);
    assert_eq!(shown_chat(&app).revised(), revised, "Space skips the swipe");
    assert!(card_rows(&app).contains(&"     Live thought.".to_owned()), "which follows the display");
    mark(&mut app, 0);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [1], "the other messages answer while it streams");
    shown_chat_mut(&mut app).live = None;
    mark(&mut app, 2);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [1], "finished, Space reaches it");
}

#[test]
fn a_fold_holds_through_a_continue_that_space_skips() {
    let (mut app, _events) = start();
    let id = thought_chat(&mut app, None);
    mark(&mut app, 2);
    space(&mut app);
    let continued = shown_chat(&app).turns[2].clone();
    set_live(&mut app, Generate::Continue(continued.id));
    app.handle_event(turn_event!(Start, &id, continued.clone()));
    app.handle_event(delta(&id, continued.id, " More."));
    space(&mut app);
    assert_eq!(thoughts_open(&app), [0usize; 0], "folded while the continuation streams, Space skipping it");
    let mut finished = continued;
    reword(&mut finished, "Answer 3. More.");
    app.handle_event(turn_event!(Finished, &id, finished));
    assert_eq!(thoughts_open(&app), [0usize; 0], "and after it finishes");
    space(&mut app);
    assert_eq!(thoughts_open(&app), [3], "where Space reaches it");
}

#[test]
fn a_display_change_drops_every_reasoning_choice() {
    let (mut app, _events) = start();
    thought_chat(&mut app, None);
    mark(&mut app, 0);
    space(&mut app);
    open_settings(&mut app, Category::Appearance);
    pick(&mut app, "Reasoning display", 0, "Always expanded");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(thoughts_open(&app), [1, 2, 3], "the display opens every block, the choice dropped");
    mark(&mut app, 0);
    space(&mut app);
    assert_eq!(thoughts_open(&app), [2, 3], "a new choice over the display");
}

#[test]
fn a_reasoning_choice_follows_the_copy_a_move_or_a_change_makes() {
    let (mut app, _events) = start();
    thought_chat(&mut app, None);
    mark(&mut app, 1);
    space(&mut app);
    let moved = shown_chat(&app).turns[1].id;
    app.perform(Action::MoveTurns(vec![moved], 0));
    settle(&mut app);
    assert_eq!((thoughts_open(&app), shown_chat(&app).place(moved)), (vec![2, 3], None), "kept on a move's copy");
    let shared = shown_chat(&app).turns[2].id;
    mark(&mut app, 2);
    space(&mut app);
    act(&mut app, "Hide");
    assert_eq!((thoughts_open(&app), shown_chat(&app).place(shared)), (vec![2], None), "and on a change's copy");
}

#[test]
fn remove_reasoning_asks_then_empties_it_keeping_the_thinking_time() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_turn(&app, &id, |chat| {
        let mut message = model_message(chat, "Answer.");
        message.reply_mut().reasoning = Arc::new("Pondering.".into());
        message.reply_mut().timing.reasoning_duration = 3.0;
        message
    });
    open_chat(&mut app, &id);
    mark(&mut app, 0);
    act(&mut app, "Remove reasoning");
    let question = (Some("Remove reasoning?".to_owned()), None, vec!["Keep".to_owned(), "Remove".to_owned()]);
    assert_eq!((asked(&app), highlighted(&app).as_deref()), (question, Some("Keep")));
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let model = shown_chat(&app).turns[0].active().and_then(|message| message.reply.as_deref()).cloned().unwrap();
    assert_eq!((model.reasoning.as_str(), model.timing.reasoning_duration), ("", 3.0));
    assert_hides(&mut app, "Thought for");
    assert_eq!(offered(&mut app), ["Hide", "Delete", "Edit", "Edit reasoning", "Itemization"]);
}

#[test]
fn a_selection_holds_its_text_as_heights_above_settle() {
    let (mut app, _events) = start();
    fenced_chat(&mut app, 100);
    let buffer = draw(&mut app, 80, 24);
    let mut y = row_of(&buffer, "Turn 99 opens");
    hold(&mut app, (7, y), (19, y));
    for _ in 0..3 {
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.scroll(-1, &look, visible);
        let buffer = draw(&mut app, 80, 24);
        y = row_of(&buffer, "Turn 99 opens");
        assert!(buffer[(7, y)].bg == P.selection && buffer[(20, y)].bg != P.selection, "the band on its text");
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 19, y);
    assert_eq!(app.output.pop(), Some(clipboard::copy("Turn 99 opens")), "the release copies its text");
    hold(&mut app, (7, y), (19, y));
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 99 ")]));
    settle(&mut app);
    draw(&mut app, 80, 24);
    assert!(!shown_session(&app).selection.on, "its card deleted, the selection goes");
}

#[test]
fn a_search_matches_message_content_never_its_card_or_reasoning() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_long_turns(&app, &id, 0..198);
    let figured = add_turn(&app, &id, |chat| {
        let mut message = Message::model(chat, &Config::default());
        message.content = Arc::new("Answer.".into());
        message.time_created = queued();
        let model = message.reply_mut();
        model.reasoning = Arc::new("Pondering deeply.".into());
        model.provider = Some("koboldcpp".into());
        model.model = Some("modelname".into());
        model.completion_tokens = 20;
        model.timing.content_duration = 2.0;
        model.timing.reasoning_duration = 3.0;
        message
    });
    add_user_turn(&app, &id, "The last word.");
    open_chat(&mut app, &id);
    app.perform(Action::SetTurnsHidden(vec![figured.id], true));
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    let time = super::format::time(queued());
    let card = ["Assistant", &time, "koboldcpp", "modelname", "Hidden", "#12 ", "Generation queued", "Thought for"];
    let drawn = |app: &App| {
        let rows = all_rows(app);
        rows.iter().map(|row| super::format::spans_text(&row.line.spans)).collect::<Vec<_>>().join("\n")
    };
    let found = |app: &mut App, query: &str| {
        find(app, query);
        shown_transcript(app).matches.len()
    };
    for query in card.into_iter().chain(["Thinking"]) {
        assert!(drawn(&app).contains(query) && found(&mut app, query) == 0, "{query:?} is drawn, not content");
    }
    for open in [true, false] {
        app.ui.reasoning_display =
            if open { ReasoningDisplay::AlwaysExpanded } else { ReasoningDisplay::AlwaysCollapsed };
        for query in ["Pondering", "Thinks 5"] {
            assert!(drawn(&app).contains(query) == open && found(&mut app, query) == 0, "{query:?} is reasoning");
        }
    }
    for (query, count) in [("Turn 5 opens", 1), ("Answer", 1), ("goes on", 198)] {
        assert_eq!(found(&mut app, query), count, "{query:?}");
    }
}

#[test]
fn a_search_finds_the_lines_a_full_rendering_holds_under_each_setting() {
    use super::super::transcript::matches;
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    let texts = [
        "- first item\n-  second  item\n\n1. one\n2) two\n\n2024. was a year",
        "ΟΔΟΣ and İstanbul",
        "*smiles* and *waves*",
        "an _under_ line",
        "some `code` here",
        "a [link](https://x.y) here",
        "a <https://x.y> here",
        "fish &amp; chips",
        "an \\. escape",
        "a ~~gone~~ word",
        "| a | b |\n|---|---|\n| c | d |",
    ];
    for text in texts {
        add_user_turn(&app, &id, text);
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    let lines = |app: &App| {
        let flags = Flags::new(&app.ui);
        let turns = shown_chat(app).turns.iter();
        let lines = turns.map(|turn| {
            let message = turn.active().unwrap();
            let mut rendering = Rendering::new(flags, Style::new());
            rendering.update(message.content.as_str(), Style::new(), flags, false);
            let lines = rendering.lines().iter().map(|line| line.text()).collect::<Vec<_>>();
            (turn.id, message.id, lines)
        });
        lines.collect::<Vec<_>>()
    };
    let settings = [(true, true), (false, false), (true, false), (false, true)];
    let mut needles: Vec<String> = ["οδοσ", "\n", " "].map(String::from).into();
    for (markdown, dialogue) in settings {
        (app.ui.render_markdown, app.ui.highlight_dialogue) = (markdown, dialogue);
        needles.extend(lines(&app).into_iter().flat_map(|(.., lines)| lines));
    }
    needles.sort();
    needles.dedup();
    for (markdown, dialogue) in settings {
        (app.ui.render_markdown, app.ui.highlight_dialogue) = (markdown, dialogue);
        let lines = lines(&app);
        for needle in &needles {
            let full: Vec<_> = (lines.iter())
                .flat_map(|(turn, message, lines)| {
                    (lines.iter().enumerate())
                        .filter(|(_, line)| !matches(line, needle).is_empty())
                        .map(|(at, _)| (*turn, *message, at))
                })
                .collect();
            let first = chat::Chat::open(&app.runtime, id.clone()).unwrap().found(needle, &app.ui);
            let again = shown_chat(&app).found(needle, &app.ui);
            assert_eq!((&first, &again), (&full, &full), "{needle:?}, markdown {markdown}, dialogue {dialogue}");
        }
    }
}

#[test]
fn a_continued_message_is_searched_as_it_streams_and_as_it_ends() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "first");
    let reply = add_model_turn(&app, &id, "The tail", "");
    open_chat(&mut app, &id);
    let found = |app: &App, query: &str| shown_chat(app).found(query, &app.ui).len();
    assert_eq!(found(&app, "tail"), 1);
    set_live(&mut app, Generate::Continue(reply.id));
    let timing = Timing { content_duration: 1.0, ..Timing::default() };
    shown_chat_mut(&mut app).append_delta(reply.id, (" holds a needle", ""), timing);
    assert_eq!(found(&app, "needle"), 1, "as it streams");
    shown_chat_mut(&mut app).live = None;
    assert_eq!(found(&app, "needle"), 1, "once it ends with no change to its turn");
}

#[test]
fn a_match_or_mark_over_an_estimated_tail_stays_in_the_window() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..8 {
        add_user_turn(&app, &id, &format!("message {n}"));
    }
    add_user_turn(&app, &id, &"吾輩は猫である。名前はまだ無い。".repeat(9));
    add_user_turn(&app, &id, &"祇園精舎の鐘の声、諸行無常の響きあり。".repeat(45));
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home]);
    draw(&mut app, 100, 24);
    find(&mut app, "名前");
    let buffer = draw(&mut app, 100, 24);
    assert!(text_row(&buffer, 0).contains("名前"), "the match's row at the top:\n{}", rows(&buffer).join("\n"));
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    app.ui.render_markdown = !app.ui.render_markdown;
    draw(&mut app, 100, 24);
    press(&mut app, &[KeyCode::Down; 8]);
    let buffer = draw(&mut app, 100, 24);
    let shown = (0..app.layout.transcript).any(|y| text_row(&buffer, y).contains("#9 User"));
    assert!(shown, "the mark's header in the window:\n{}", rows(&buffer).join("\n"));
}

#[test]
fn n_steps_through_current_matches_after_an_edit_or_delete() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..5 {
        add_user_turn(&app, &id, &format!("needle {n}"));
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let message = |app: &App, said: &str| {
        let turn = shown_chat(app).turns.iter().find(|turn| turn.id == turn_id(app, said)).cloned();
        turn.unwrap().active().unwrap().id
    };
    let deleted = message(&app, "needle 2");
    app.transcript_mut().expect("a chat is shown").current = 4;
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "needle 2")]));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let (x, y) = reach(&buffer, "needle 4", false);
    assert_eq!(buffer[(x, y)].bg, P.accent, "the current match stays current on its copy");
    let (edited_turn, edited) = (turn_id(&app, "needle 3"), message(&app, "needle 3"));
    press(&mut app, &[KeyCode::Char('n')]);
    let found =
        |app: &App, id: Uuid| shown_transcript(app).matches.iter().filter(|(_, message, _)| *message == id).count();
    assert_eq!((shown_transcript(&app).matches.len(), found(&app, deleted)), (4, 0), "the deleted message's are gone");
    app.perform(Action::EditMessage(edited_turn, edited, "One needle.\n\nNo match.\n\nTwo needles.".to_owned()));
    let copy = shown_chat(&app).turns[2].active().unwrap().id;
    assert_ne!(copy, edited, "the shared message edited on a copy of its own");
    press(&mut app, &[KeyCode::Char('N')]);
    assert_eq!(shown_transcript(&app).matches.len(), 5);
    assert_eq!(shown_transcript(&app).matches.iter().filter(|(_, message, _)| *message == copy).count(), 2, "re-found");
    for _ in 0..5 {
        press(&mut app, &[KeyCode::Char('n')]);
        let (_, message, line) = shown_transcript(&app).matches[shown_transcript(&app).current];
        let buffer = draw(&mut app, 80, 24);
        let said = shown_chat(&app).turns.iter().find_map(|turn| turn.active().filter(|m| m.id == message));
        let first = said.unwrap().content.split("\n\n").nth(line / 2).unwrap().to_owned();
        assert!(rows(&buffer).iter().any(|row| row.ends_with(&first)), "{first:?} shown");
    }
}

#[test]
fn a_swipe_on_a_turn_read_through_a_link_leaves_its_matches_on_the_alternate_it_hid() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    let first = add_user_turn(&app, &id, "first").id;
    let reply = add_model_turn(&app, &id, "other words", "").id;
    let swiped = app.runtime.with_chat(&id, |chat| {
        let mut message = Message::model(chat, &Config::default());
        message.content = Arc::new("needle here".into());
        chat.append_message(reply, message).unwrap();
        chat.delete_turns(&[first]).unwrap();
    });
    swiped.unwrap();
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    assert_eq!(shown_transcript(&app).matches.len(), 1);
    app.perform(Action::CycleTurn(reply, ashyo::runtime::Direction::Left));
    settle(&mut app);
    let shown = shown_chat(&app).turns[0].active().unwrap();
    assert_eq!(shown.content.as_str(), "other words");
    assert!(
        shown_transcript(&app).matches.iter().all(|(_, message, _)| *message != shown.id),
        "no match on the shown alternate"
    );
}

#[test]
fn a_copy_that_lands_while_its_chat_is_parked_renames_the_parked_transcript() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    let first = add_user_turn(&app, &id, "first").id;
    let said = add_model_turn(&app, &id, "needle here", "");
    let (said_turn, said) = (said.id, said.active().unwrap().id);
    app.runtime.with_chat(&id, |chat| chat.delete_turns(&[first]).map(drop)).unwrap().unwrap();
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let other = app.runtime.create_chat(false);
    open_chat(&mut app, &other);
    let copy = app.runtime.edit_message(&id, said_turn, said, false, "needle there").unwrap();
    assert!(copy.was.is_some());
    app.handle_event(StreamEvent::Finished { chat_id: id.clone(), turn: copy.clone() });
    let Session { transcript, .. } = app.parked.iter().find(|session| session.chat.id == id).unwrap();
    assert!(!transcript.matches.is_empty() && transcript.matches.iter().all(|(turn, _, _)| *turn == copy.id));
}

#[test]
fn a_continue_that_fails_shows_its_message_as_the_chat_keeps_it() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "first");
    let reply = add_model_turn(&app, &id, "It was late.  \n", "");
    open_chat(&mut app, &id);
    set_live(&mut app, Generate::Continue(reply.id));
    let mut trimmed = reply.clone();
    reword(&mut trimmed, "It was late.");
    app.handle_event(turn_event!(Start, &id, trimmed));
    app.handle_event(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired });
    let shown = shown_chat(&app).turns.iter().find(|turn| turn.id == reply.id).cloned();
    assert_eq!(shown.unwrap().active().unwrap().content.as_str(), "It was late.  \n");
}

#[test]
fn n_finds_matches_an_edit_added_after_an_empty_search() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    assert!(shown_transcript(&app).matches.is_empty());
    let turn = shown_chat(&app).turns[3].clone();
    let message = turn.active().unwrap().id;
    app.perform(Action::EditMessage(turn.id, message, "A needle.".to_owned()));
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(shown_transcript(&app).matches, [(turn.id, message, 0)], "the edit's match is found");
    assert_eq!(text_row(&draw(&mut app, 80, 24), 0), "      A needle.", "and stepped to");
}

#[test]
fn a_match_straddling_a_wrap_is_highlighted_on_both_rows() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..2 {
        add_user_turn(&app, &id, &format!("Turn {n} goes, {}hides a needle.", "word ".repeat(11)));
    }
    add_user_turn(&app, &id, "```rust\nlet code = \"hides a needle\";\n```");
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "hides a needle");
    let buffer = draw(&mut app, 80, 24);
    for (n, look) in [(0, (P.accent, P.on_accent)), (1, (P.search, P.search_text))] {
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
    let y = row_of(&buffer, "let code");
    let hides = column_of(&row(&buffer, y), "hides");
    assert_eq!((buffer[(hides, y)].bg, buffer[(hides, y)].fg), (P.search, P.search_text), "a match in code");
}

#[test]
fn a_match_in_a_cut_line_highlights_its_ellipsis() {
    let (mut app, _events) = start();
    reply_chat(&mut app, "```\nlet said = \"a code line far too wide, its needle cut needle\";\n```");
    draw(&mut app, 40, 30);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let buffer = draw(&mut app, 40, 30);
    let y = row_of(&buffer, "let said");
    assert!(!row(&buffer, y).contains("needle") && buffer[(37, y)].symbol() == "…", "{:?}", row(&buffer, y));
    assert_eq!((buffer[(37, y)].bg, buffer[(36, y)].bg == P.accent), (P.accent, false), "the … stands for the match");
}

#[test]
fn a_click_reads_the_kept_window_as_a_built_one() {
    let (mut app, _events) = start();
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    let mut cases = vec![(new_chat(&mut app), "No messages yet.")];
    let wide = format!("```\nlet wide = \"{}\";\n```", "w".repeat(110));
    cases.extend([
        (reply_chat(&mut app, &format!("Some prose.\n\n{wide}")), "Some prose."),
        (String::new(), "let wide"),
    ]);
    draw(&mut app, 100, 40);
    to_transcript(&mut app);
    let mut placed = Vec::new();
    for (chat, text) in cases {
        if !chat.is_empty() {
            app.perform(Action::OpenChat(chat));
        }
        let y = row_of(&draw(&mut app, 100, 40), text);
        placed.push(shown_session(&app).kept.as_ref().unwrap().1[usize::from(y)].1.x.is_some());
        let mut cells = Vec::new();
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Drag(MouseButton::Left)] {
            draw(&mut app, 100, 40);
            for _ in 0..2 {
                mouse(&mut app, kind, 30, y);
                cells.push(shown_session(&app).selection.head.clone().unwrap());
            }
        }
        assert!(cells.iter().all(|cell| *cell == cells[0]), "{text}: kept and built agree");
    }
    assert_eq!(placed, [true, false, true], "a figure's rows carry an x as the empty block's do");
    set_live(&mut app, Generate::Send(String::new()));
    advance(12_000);
    let y = row_of(&draw(&mut app, 100, 40), "Still waiting");
    let cell = |app: &mut App| {
        mouse(app, MouseEventKind::Down(MouseButton::Left), 30, y);
        shown_session(app).selection.head.clone().unwrap()
    };
    let live = cell(&mut app);
    assert_eq!((live.key, cell(&mut app)), (super::chat::Key::Live, live), "the live block's row");
}

#[test]
fn turns_arriving_above_keep_the_view_and_number_from_the_stored_count() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 1..=12 {
        let said = format!("message {n}{}", "\nline".repeat(8));
        if n == 5 {
            add_model_turn(&app, &id, &said, "Pondering.\nStill pondering.");
        } else {
            add_user_turn(&app, &id, &said);
        }
    }
    app.ui.reasoning_display = ReasoningDisplay::LastExpanded;
    open_chat(&mut app, &id);
    let partial = |app: &mut App, above: usize| {
        let mut view = app.runtime.chat_view(&id).unwrap();
        view.turns.drain(..view.turns.len() - 3);
        (view.above, view.loading) = (above, Some(Loading::Path(3, 12)));
        let chat = chat::Chat::viewed(&app.runtime, id.clone(), view).unwrap();
        app.shown = Some(Session { transcript: Transcript::default(), ..Session::new(chat, chat::Blocks::default()) });
    };
    let top = |app: &mut App| row(&draw(app, 80, 24), 0).trim_start().to_owned();
    partial(&mut app, 9);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert!(top(&mut app).starts_with("#10 "), "the topmost loaded message, numbered from the stored count");
    command(&mut app, "/new");
    app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
    let parked = |app: &App| {
        let Session { chat, transcript, .. } = app.parked.iter().find(|session| session.chat.id == id)?;
        Some((chat.turns.len(), transcript.blocks.len()))
    };
    wait_until(&mut app, |app| parked(app) == Some((12, 12)));
    app.perform(Action::OpenChat(id.clone()));
    assert!(top(&mut app).starts_with("#10 "), "the view where it was");
    let look = app.look();
    let fresh = chat::Chat::open(&app.runtime, id.clone()).unwrap().blocks(&look);
    let heights = |blocks: &chat::Blocks| (0..9).map(|at| blocks.height(at)).collect::<Vec<_>>();
    assert_eq!(heights(&shown_transcript(&app).blocks), heights(&fresh), "the heights a layout from scratch gives");
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home]);
    assert!(top(&mut app).starts_with("#1 "), "the first message above it");
    for (above, last) in [(15, "#18 "), (7, "#10 ")] {
        partial(&mut app, above);
        mark(&mut app, 0);
        assert!(screen(&mut app).contains(last), "a stale count shifts the numbers");
        app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
        wait_until(&mut app, |app| shown_chat(app).turns.len() == 12);
        let shown = screen(&mut app);
        assert!(shown.contains("#12 ") && !shown.contains("#13 "), "until the whole path is in, from {above}");
        assert_eq!(shown_chat(&app).marked(), Some(9), "the mark on its message");
    }
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "message 2\n")]));
    settle(&mut app);
    press(&mut app, &[KeyCode::Home]);
    let shown = screen(&mut app);
    assert!(shown.contains("message 3") && !shown.contains("message 2 "), "a delete among the arrived turns");
    assert_eq!(shown_chat(&app).marked(), Some(8), "the mark still on its message");
}

#[test]
fn a_loading_chat_shows_its_progress_and_takes_no_change() {
    let (mut app, _events) = start();
    let id = chat_of(&mut app, &[User("Hello there."), Model("Reply.", "")]);
    shown_chat_mut(&mut app).loading = Some(Loading::Path(3, 12_345));
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 19), fg_at(&buffer, 2, 19)), ("  loading 3/12.3k messages".to_owned(), P.muted));
    for text in ["Hello", "/tree", "/goto 1"] {
        command(&mut app, text);
        assert_eq!(composer(&app), text, "{text}: nothing, the text kept");
        assert!(app.boxes.is_empty() && refused(&mut app).is_none());
    }
    clear(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    assert!(app.boxes.is_empty() && app.search.is_none(), "no tree and no search");
    assert!(offered(&mut app).is_empty(), "nothing, not even Itemization");
    ctrl(&mut app, 's');
    assert_eq!(picker(&mut app).chosen().map(|entry| entry.id.clone()), Some(id.clone()));
    app.perform(Action::StartExport);
    assert!(matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "no export");
    let loading = shown_chat_mut(&mut app).loading.take();
    app.opening.push((id.clone(), String::new()));
    app.perform(Action::StartExport);
    assert!(matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "nor while it opens");
    (app.opening, shown_chat_mut(&mut app).loading) = (Vec::new(), loading);
    press(&mut app, &[KeyCode::Esc]);
    shown_chat_mut(&mut app).loading = Some(Loading::Branches);
    assert_eq!(row(&draw(&mut app, 80, 24), 19), "  loading other branches", "the path in");
    command(&mut app, "/tree");
    assert_eq!((composer(&app), app.boxes.is_empty()), ("/tree", true), "no tree until the branches are in");
    clear(&mut app);
    let offers = offered(&mut app);
    assert!(offers.contains(&"Edit".to_owned()) && !offers.contains(&"Itemization".to_owned()), "{offers:?}");
    press(&mut app, &[KeyCode::Char('/')]);
    assert!(app.search.take().is_some(), "a search");
    ctrl(&mut app, 's');
    app.perform(Action::StartExport);
    assert!(!matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "an export");
    app.boxes.clear();
    command(&mut app, "/goto 1");
    assert_eq!(shown_chat(&app).marked(), Some(0), "a jump to a message");
    command(&mut app, "/send Hello");
    assert_eq!(shown_chat(&app).turns.len(), 3, "and a change goes through");
    app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
    assert!(!screen(&mut app).contains("loading"), "the progress gone once the load is in");
    command(&mut app, "/new");
    app.runtime.close_chat(&id).unwrap();
    app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
    assert_eq!(failure(&mut app), None, "a load event the closed chat left queued shows nothing");
    let error = Error::NotLoaded { chat: "Hello".to_owned(), source: Box::new(Error::ChatNotLoaded) };
    let mark = logfile::mark();
    app.handle_event(StreamEvent::LoadFailed { chat_id: id.clone(), error });
    assert_eq!(open_chats_named(&app, &id), 0, "a failed load closes the chat");
    let logged = logfile::errors_since(mark, "Could not load Hello: Chat not loaded.").len();
    assert_eq!((failure(&mut app), logged), (None, 0), "parked, it is left to the runtime's log line alone");
}

#[test]
fn a_chat_whose_other_branches_fail_closes_once_its_reply_and_edit_end() {
    let (mut app, _events) = start();
    let open = |app: &mut App, text: &str| {
        let id = app.runtime.create_chat(false);
        add_model_turn(app, &id, text, "");
        open_chat(app, &id);
        id
    };
    let failed = |app: &mut App, id: &str| {
        let error = Error::BranchesNotLoaded { chat: id.to_owned(), reason: "Chat not loaded.".to_owned() };
        app.handle_event(StreamEvent::BranchesFailed { chat_id: id.to_owned(), error });
    };
    let notice = |app: &mut App| {
        let buffer = draw(app, 160, 24);
        let y = (0..24).find(|&y| row(&buffer, y).contains("Could not")).expect("the failure shows");
        (row(&buffer, y).trim().to_owned(), fg_at(&buffer, 2, y))
    };
    let closes = "Could not load the other branches: Chat not loaded. The chat will close when";
    let id = open(&mut app, "Tea");
    mark(&mut app, 0);
    act(&mut app, "Edit");
    set_live(&mut app, Generate::Send(String::new()));
    failed(&mut app, &id);
    let both = format!("{closes} the reply finishes and you save or cancel the edit.");
    assert_eq!(notice(&mut app), (both, P.error), "the failure at once, the chat open");
    app.handle_event(turn_event!(Discarded, &id, None, stopped: false));
    assert_eq!(notice(&mut app).0, format!("{closes} you save or cancel the edit."), "the reply done");
    command(&mut app, "/send Hi");
    assert_eq!(composer(&app), "/send Hi", "no change once it failed");
    clear(&mut app);
    to_transcript(&mut app);
    let mark = logfile::mark();
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(open_chats_named(&app, &id), 0, "closed once the edit ends");
    let named = format!("Could not load the other branches of {id}: Chat not loaded.");
    assert_eq!(failure(&mut app).as_deref(), Some(named.as_str()));
    assert_eq!(logfile::errors_since(mark, &named).len(), 0, "the runtime's log line is the only one");
    let parked = open(&mut app, "Coffee");
    set_live(&mut app, Generate::Send(String::new()));
    let shown = open(&mut app, "Milk");
    failed(&mut app, &parked);
    assert!(open_chats_named(&app, &parked) == 1 && !screen(&mut app).contains("Could not"), "parked, it waits unseen");
    app.handle_event(turn_event!(Discarded, &parked, None, stopped: false));
    assert_eq!(open_chats_named(&app, &parked), 0, "closed once its reply ends");
    assert_eq!((shown_chat(&app).id.clone(), failure(&mut app)), (shown.clone(), None), "and only logged");
    let failed_reply = |app: &mut App, id: &str| {
        app.handle_event(StreamEvent::Failed { chat_id: id.to_owned(), error: Error::ApiKeyRequired });
    };
    let parked = open(&mut app, "Juice");
    set_live(&mut app, Generate::Send(String::new()));
    open(&mut app, "Water");
    failed(&mut app, &parked);
    failed_reply(&mut app, &parked);
    assert_eq!((open_chats_named(&app, &parked), failure(&mut app)), (0, None), "a failed reply closes it too, unseen");
    let doomed = open(&mut app, "Soda");
    set_live(&mut app, Generate::Send(String::new()));
    failed(&mut app, &doomed);
    failed_reply(&mut app, &doomed);
    let closed = format!("Could not load the other branches of {doomed}: Chat not loaded.");
    assert_eq!(failure(&mut app), Some(closed), "shown, the row says why it closed after its reply failed");
    failed(&mut app, &shown);
    assert_eq!(open_chats_named(&app, &shown), 0, "nothing in progress, closed straight away");
}

#[test]
fn display_rules_change_what_the_transcript_shows_and_finds_within_their_depths_as_new_messages_arrive() {
    let (mut app, _events) = start();
    let rule = json!({"global": true, "pattern": "/HP \\d+/g", "replacement": "HP ?", "mode": "display_only",
                      "min_depth": 1, "applies_to": ["your_messages", "replies", "reasoning"]});
    app.runtime.save_library_object(Kind::RegexScript, None, "Status", rule.as_object().unwrap()).unwrap();
    app.ui.reasoning_display = ReasoningDisplay::AlwaysExpanded;
    chat_of(&mut app, &[User("Ready, HP 10."), Model("Hit, HP 7.", "Aim, HP 7.")]);
    assert_shows(&mut app, "Ready, HP ?.");
    assert_shows(&mut app, "Hit, HP 7.");
    assert_shows(&mut app, "Aim, HP 7.");
    to_transcript(&mut app);
    let found = |app: &mut App, query: &str| {
        find(app, query);
        shown_transcript(app).matches.len()
    };
    assert_eq!((found(&mut app, "HP 10"), found(&mut app, "HP ?")), (0, 1), "a search matches what is shown");
    command(&mut app, "/send Run, HP 10.");
    assert_shows(&mut app, "Hit, HP ?.");
    assert_shows(&mut app, "Aim, HP ?.");
    assert_shows(&mut app, "Run, HP 10.");
}

#[test]
fn a_display_rule_sizes_cards_loaded_in_batches_by_the_text_they_show() {
    let (mut app, _events) = start();
    let rule = json!({"global": true, "pattern": "/ \\[status\\][\\s\\S]*\\[\\/status\\]/", "mode": "display_only",
                      "applies_to": ["your_messages"]});
    app.runtime.save_library_object(Kind::RegexScript, None, "Status", rule.as_object().unwrap()).unwrap();
    let id = app.runtime.create_chat(false);
    for n in 0..100 {
        add_user_turn(&app, &id, &format!("Turn {n}. [status]\nOne.\n\nTwo.\n\nThree.\n[/status]"));
    }
    app.runtime.close_chat(&id).unwrap();
    app.runtime.flush();
    open_chat(&mut app, &id);
    wait_until(&mut app, |app| shown_chat(app).turns.len() == 100 && !shown_chat(app).loading());
    let total = |app: &mut App| {
        draw(app, 80, 24);
        shown_transcript(app).blocks.total()
    };
    let opened = total(&mut app);
    app.ui.highlight_dialogue = !app.ui.highlight_dialogue;
    assert_eq!(total(&mut app), opened, "each card is as tall as its shown text, loaded in a batch or not");
    assert_shows(&mut app, "Turn 99.");
    assert_hides(&mut app, "Three.");
}

#[test]
fn a_delete_move_or_insert_renumbers_the_window_and_keeps_the_mark() {
    let (mut app, events) = start();
    let id = long_chat(&mut app, 200);
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 0 ")]));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Turn 199 opens");
    assert!(row(&buffer, y - 2).contains("#199 Assistant"), "renumbered: {}", row(&buffer, y - 2));
    assert_eq!(buffer[(0, y)].symbol(), "┃", "the mark on the newest");
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 199 ")], 197));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let (moved, passed) = (row_of(&buffer, "Turn 199 opens"), row_of(&buffer, "Turn 198 opens"));
    assert!(moved < passed && row(&buffer, moved - 2).contains("#198 ") && row(&buffer, passed - 2).contains("#199 "));
    assert!(buffer[(0, moved)].symbol() == "┃" && buffer[(0, passed)].symbol() != "┃", "the mark goes with it");
    let added = add_model_turn(&app, &id, "Turn 200 opens.\n\nIt goes on.\n\nIt closes.", "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    assert_shows(&mut app, "#200 Assistant");
}

#[test]
fn every_change_leaves_the_layout_a_whole_layout_would() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..40 {
        match n % 3 {
            0 => drop(add_user_turn(&app, &id, &format!("Turn {n} asks.\n\nAt length."))),
            1 => drop(add_model_turn(&app, &id, &format!("Turn {n} answers."), "")),
            _ => drop(add_model_turn(&app, &id, &format!("Turn {n} thinks it over."), &format!("Turn {n} reasons."))),
        }
    }
    open_chat(&mut app, &id);
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    let spot = |app: &App, said: &str| {
        let turn = turn_id(app, said);
        app.runtime.with_chat(&id, |chat| chat.spot(turn).unwrap()).unwrap()
    };
    let leaf = Some(spot(&app, "Turn 39 "));
    let step = |app: &mut App, why: &str, change: &dyn Fn(&mut App)| {
        change(app);
        settle(app);
        draw(app, 80, 24);
        let shown = |blocks: &chat::Blocks| -> Vec<_> {
            (0..blocks.len()).map(|at| (blocks.list()[at].clone(), blocks.height(at))).collect()
        };
        let whole = shown_chat(app).blocks(&app.look());
        assert_eq!(shown(&shown_transcript(app).blocks), shown(&whole), "{why}: as a whole layout leaves it");
    };
    let third = turn_id(&app, "Turn 3 ");
    step(&mut app, "a delete near the top", &|app| app.perform(Action::DeleteTurns(vec![third])));
    let moved = turn_id(&app, "Turn 10 ");
    step(&mut app, "a move down by one", &|app| app.perform(Action::MoveTurns(vec![moved], 10)));
    let failure = Report::Failure("It failed.".to_owned());
    step(&mut app, "a failure note", &|app| app.report(failure.clone()));
    step(&mut app, "a switch back to the first branch", &|app| app.perform(Action::SwitchLeaf(leaf)));
    let middle = spot(&app, "Turn 20 ");
    step(&mut app, "a switch into the middle", &|app| app.perform(Action::SwitchLeaf(Some(middle))));
    let unfold = |app: &mut App| {
        mark(app, shown_chat(app).place(turn_id(app, "Turn 17 ")).unwrap());
        space(app);
    };
    step(&mut app, "one block's unfold", &unfold);
    step(&mut app, "a switch back to the leaf", &|app| app.perform(Action::SwitchLeaf(leaf)));
    let newest = shown_chat(&app).turns.back().unwrap().id;
    step(&mut app, "deleting the newest", &|app| app.perform(Action::DeleteTurns(vec![newest])));
    let (top, low) = (turn_id(&app, "Turn 1 "), turn_id(&app, "Turn 30 "));
    step(&mut app, "a delete and a move with no frame between", &|app| {
        app.perform(Action::DeleteTurns(vec![top]));
        settle(app);
        app.perform(Action::MoveTurns(vec![low], 25));
    });
}

#[test]
fn a_scheme_change_keeps_every_height() {
    let (mut app, _events) = start();
    long_chat(&mut app, 200);
    draw(&mut app, 80, 24);
    let shown = |app: &mut App| (rows(&draw(app, 80, 24)), shown_transcript(app).blocks.total());
    let before = shown(&mut app);
    app.ui.color_scheme = ColorScheme::RoseGraphite;
    assert_eq!(shown(&mut app), before, "no height moves");
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Theme colors", 0);
    press(&mut app, &[KeyCode::Enter, KeyCode::Down]);
    assert!(board(&mut app).previewed_scheme().is_some_and(|scheme| scheme != ColorScheme::RoseGraphite));
    draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).blocks.total(), before.1, "nor under the preview");
}

fn assert_each_delta_wraps_as_a_full_wrap(markdown: bool) {
    let (mut app, _events) = start();
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    app.ui.render_markdown = markdown;
    let measure = usize::from(app.ui.reading_format.measure().unwrap());
    let mut pieces = Vec::new();
    for length in [measure - 2, measure + 1] {
        pieces.extend([format!("\n\n{}", "x".repeat(length)), " &amp".to_owned(), ";".to_owned()]);
    }
    pieces.extend(["\n\n```".to_owned(), "\nshort".to_owned(), format!("\n{}", "c".repeat(measure + 1))]);
    let id = app.runtime.create_chat(false);
    let turn = add_model_turn(&app, &id, "It began.", "");
    open_chat(&mut app, &id);
    set_live(&mut app, Generate::Continue(turn.id));
    app.handle_event(turn_event!(Start, &id, turn.clone()));
    for piece in &pieces {
        app.handle_event(delta(&id, turn.id, piece));
        draw(&mut app, 60, 30);
        let streamed = all_rows(&app);
        draw(&mut app, 61, 30);
        draw(&mut app, 60, 30);
        assert_eq!(all_rows(&app), streamed, "a full wrap after {piece:?}");
    }
}

#[test]
fn a_delta_wraps_into_the_rows_a_full_wrap_gives_with_markdown() {
    assert_each_delta_wraps_as_a_full_wrap(true);
}

#[test]
fn a_delta_wraps_into_the_rows_a_full_wrap_gives_without_markdown() {
    assert_each_delta_wraps_as_a_full_wrap(false);
}

#[test]
fn a_send_that_streamed_reasoning_and_then_failed_expands_the_last_reasoning_kept() {
    let (mut app, _events) = start();
    app.ui.reasoning_display = ReasoningDisplay::LastExpanded;
    let id = chat_of(&mut app, &[User("First."), Model("Answered.", "Kept thought."), User("Second.")]);
    let elsewhere = app.runtime.create_chat(false);
    let reply = add_model_turn(&app, &elsewhere, "", "");
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    let mut thought = delta(&id, reply.id, "");
    if let StreamEvent::Delta { reasoning, .. } = &mut thought {
        *reasoning = "Live thought.".to_owned();
    }
    app.handle_event(thought);
    assert_shows(&mut app, "Live thought.");
    assert_hides(&mut app, "Kept thought.");
    app.handle_event(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired });
    assert_shows(&mut app, "Kept thought.");
}

#[test]
fn the_window_holds_its_rows_through_height_changes_above_it() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, content_duration: 2.0, ..Figures::default() });
    add_long_turns(&app, &id, 0..200);
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 101);
    let top = |app: &mut App, width: u16| {
        let buffer = draw(app, width, 24);
        (row_of(&buffer, "Assistant"), row(&buffer, row_of(&buffer, "opens")).contains("Turn 100 opens"))
    };
    assert_eq!(top(&mut app, 80), (0, true), "the card's first row at the top");
    app.ui.render_markdown = false;
    assert_eq!(top(&mut app, 80), (0, true), "a flag changed");
    app.ui.render_markdown = true;
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    assert_eq!(top(&mut app, 80), (0, true), "the timing lines under the first header");
    let first = shown_chat(&app).turns[1].clone();
    app.perform(Action::EditMessage(
        first.id,
        first.active().unwrap().id,
        "One.\n\nTwo.\n\nThree.\n\nFour.\n\nFive.".to_owned(),
    ));
    assert_eq!(top(&mut app, 80), (0, true), "an edit above");
    assert_eq!(top(&mut app, 100), (0, true), "a resize");
    assert_eq!(top(&mut app, 80), (0, true));
}

#[test]
fn the_anchor_rides_moves_and_deletes_and_the_pin_holds() {
    let (mut app, events) = start();
    let id = app.runtime.create_chat(false);
    add_long_turns(&app, &id, 0..60);
    let tall = |name: &str| (0..15).map(|n| format!("{name} {n}.")).collect::<Vec<_>>().join("\n\n");
    for name in ["Tall", "Taller"] {
        add_model_turn(&app, &id, &tall(name), "");
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 30);
    let top = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        assert_eq!(row_of(&buffer, "Assistant"), 0, "a card's first row at the top");
        text_row(&buffer, row_of(&buffer, "opens")).trim_start_matches(['┃', ' ']).to_owned()
    };
    assert_eq!(top(&mut app), "Turn 30 opens.");
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 30 ")], 31));
    settle(&mut app);
    assert_eq!(top(&mut app), "Turn 30 opens.", "the moved turn carries the window");
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 30 ")]));
    settle(&mut app);
    assert_eq!(top(&mut app), "Turn 32 opens.", "deleted, the next surviving card's first row");
    let last = shown_chat(&app).turns.len() - 1;
    mark_at_top(&mut app, last);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Taller 0.")), (0, 1), "the last card on top");
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Taller 0.")]));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Tall 0.")), (0, 1), "the last deleted, the previous");
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    draw(&mut app, 80, 24);
    let added = add_model_turn(&app, &id, &tall("Newest"), "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    let buffer = draw(&mut app, 80, 24);
    assert!(shown_transcript(&app).pinned && row(&buffer, 17).contains("Newest 14."), "pinned as the tail grows");
}

#[test]
fn the_scrollbar_settles_as_estimates_become_rows_shown() {
    let (mut app, _events) = start();
    fenced_chat(&mut app, 100);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home]);
    let mut buffer = draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).blocks.total(), 3 * 7 + 97 * 9, "three cards drawn, the rest estimated");
    for _ in 0..20 {
        let total = shown_transcript(&app).blocks.total();
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.scroll(5, &look, visible);
        let next = draw(&mut app, 80, 24);
        assert_eq!(
            (0..15).map(|y| text_row(&next, y)).collect::<Vec<_>>(),
            (5..20).map(|y| text_row(&buffer, y)).collect::<Vec<_>>()
        );
        assert!(shown_transcript(&app).blocks.total() <= total);
        buffer = next;
    }
    assert_eq!(shown_transcript(&app).blocks.total(), 18 * 7 + 82 * 9, "settled where the window went");
}

#[test]
fn a_narrower_window_grows_every_estimate_as_its_lines_wrap() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..100 {
        add_user_turn(
            &app,
            &id,
            &format!("Turn {n} opens on a line that a narrow terminal has to wrap.\n\nIt closes."),
        );
    }
    open_chat(&mut app, &id);
    let total = |app: &mut App, width: u16| {
        draw(app, width, 24);
        shown_transcript(app).blocks.total()
    };
    let wide = total(&mut app, 80);
    let narrow = total(&mut app, 40);
    assert!(narrow >= wide + 100, "every estimate grows a row as the line wraps: {wide} then {narrow}");
    app.ui.highlight_dialogue = !app.ui.highlight_dialogue;
    assert_eq!(total(&mut app, 40), narrow, "the estimates a resize gives are those every text read again gives");
}

#[test]
fn scrolling_up_steps_the_real_rows_of_estimated_cards() {
    let (mut app, _events) = start();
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
