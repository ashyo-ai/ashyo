use super::*;

#[test]
fn shift_enter_breaks_a_line_in_the_editor_and_ctrl_u_is_left_to_its_caller() {
    let mut editor = Editor::new("hll");
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    editor.handle_key(key(KeyCode::Char('!')));
    let unhandled = editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!((unhandled, editor.text()), (None, "hll\n!"));
}

#[test]
fn home_and_up_reach_the_editors_start_and_a_take_empties_it() {
    let mut editor = Editor::new("hll\n!");
    editor.handle_key(key(KeyCode::Home));
    editor.handle_key(key(KeyCode::Up));
    assert_eq!(editor.cursor(), 0);
    assert_eq!((editor.take(), editor.text()), ("hll\n!".to_owned(), ""));
}

#[test]
fn a_masked_editor_shows_a_bullet_per_character() {
    let masked = Editor::new("key").masked();
    assert_eq!(masked.row(0..masked.text().len(), true).to_string(), "••• ");
}

#[test]
fn alt_enter_breaks_a_line_and_enter_with_two_modifiers_breaks_none() {
    let (shift, control, alt) = (KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT);
    let mut editor = Editor::default();
    for modifiers in [alt, alt | shift, control | shift] {
        editor.handle_key(KeyEvent::new(KeyCode::Enter, modifiers));
        assert_eq!(editor.text(), "\n", "{modifiers:?}");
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
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Delete] {
        editor.handle_key(key(code));
    }
    assert_eq!(editor.text(), "ab");
}

#[test]
fn a_key_that_edits_nothing_ends_the_undo_step_even_if_the_cursor_stays() {
    let mut composer = Composer::default();
    composer.handle_key(key(KeyCode::Char('a')));
    composer.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    composer.handle_key(key(KeyCode::Char('x')));
    composer.step_key(&KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(composer.text(), "a", "a select-all at the end");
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

fn unmarked(app: &mut App) -> Vec<String> {
    box_at(app, 120, 30).1.iter().map(|row| row.replace('❯', " ")).collect()
}

fn place(app: &mut App) -> (usize, usize) {
    match app.boxes.last_mut() {
        Some(Surface::Tree(tree)) => (tree.cursor, tree.offset),
        Some(Surface::Picker(picker)) => (picker.cursor, picker.offset),
        _ => (box_list(app).cursor, box_list(app).offset),
    }
}

fn narrowed(app: &mut App, word: &str) -> Vec<String> {
    type_text(app, word);
    let rows = unmarked(app);
    press(app, &[KeyCode::Esc]);
    rows
}

fn assert_an_edit_at_its_start_narrows(app: &mut App, word: &str) {
    type_text(app, &format!("x{word}"));
    let nothing = unmarked(app);
    press(app, &[KeyCode::Home, KeyCode::Delete]);
    assert_eq!(search_row(app, 120), format!("🔍 |{word}"));
    let edited = unmarked(app);
    press(app, &[KeyCode::Esc]);
    assert_eq!(narrowed(app, word), edited, "as typing it narrows");
    assert_ne!(edited, nothing);
}

fn assert_a_paste_narrows_as_typing(app: &mut App, word: &str) {
    let typed = narrowed(app, word);
    app.handle_input(Event::Paste(format!("{word}\n")));
    assert_eq!(search_row(app, 120), format!("🔍 {word} |"), "a newline a space");
    assert_eq!(unmarked(app), typed);
}

fn held_search(app: &mut App, word: &str) -> String {
    type_text(app, word);
    press(app, &[KeyCode::Up; 50]);
    press(app, &[KeyCode::Left]);
    format!("🔍 {}|{}", &word[..word.len() - 1], &word[word.len() - 1..])
}

fn assert_the_arrows_move_the_rows_and_leave_the_search(app: &mut App, word: &str) {
    let held = held_search(app, word);
    assert_eq!((place(app).0, search_row(app, 120)), (0, held.clone()), "up moves the rows");
    for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Up] {
        let before = place(app);
        press(app, &[code]);
        assert_eq!((search_row(app, 120), place(app) == before), (held.clone(), false), "{code:?}");
    }
}

fn searched_tree() -> App {
    let (mut app, _events) = start();
    let (id, _) = forked_chat(&mut app);
    for n in 0..40 {
        add_user_turn(&app, &id, &format!("first of many {n}"));
    }
    app.refresh();
    command(&mut app, "/tree");
    app
}

fn searched_picker() -> App {
    let (mut app, _events) = start();
    for n in 0..20 {
        saved_chat(&app, &format!("Tea {n}"));
    }
    ctrl(&mut app, 's');
    app
}

fn searched_model_list() -> App {
    let (mut app, _events) = start();
    let more = (0..40).map(|n| model(&format!("test/more-{n}"), &format!("Model More {n}"), None));
    app.list_models = listing(models().into_iter().chain(more).collect());
    forked_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Model");
    settle(&mut app);
    app
}

#[test]
fn an_edit_at_the_start_of_the_trees_search_narrows_its_rows() {
    assert_an_edit_at_its_start_narrows(&mut searched_tree(), "first");
}

#[test]
fn an_edit_at_the_start_of_the_pickers_search_narrows_its_rows() {
    assert_an_edit_at_its_start_narrows(&mut searched_picker(), "tea");
}

#[test]
fn an_edit_at_the_start_of_a_settings_lists_search_narrows_its_rows() {
    assert_an_edit_at_its_start_narrows(&mut searched_model_list(), "model");
}

#[test]
fn ctrl_v_reads_no_clipboard_into_a_search() {
    for mut app in [searched_tree(), searched_picker(), searched_model_list()] {
        let all = unmarked(&mut app);
        ctrl(&mut app, 'v');
        assert_eq!((unmarked(&mut app), app.capture.clone()), (all, None));
    }
}

#[test]
fn a_terminal_paste_narrows_the_trees_search_as_typing_it_would() {
    assert_a_paste_narrows_as_typing(&mut searched_tree(), "first");
}

#[test]
fn a_terminal_paste_narrows_a_settings_lists_search_as_typing_it_would() {
    assert_a_paste_narrows_as_typing(&mut searched_model_list(), "model");
}

#[test]
fn no_paste_reaches_the_pickers_search() {
    let mut app = searched_picker();
    let all = unmarked(&mut app);
    app.handle_input(Event::Paste("tea".to_owned()));
    assert_eq!(unmarked(&mut app), all);
}

#[test]
fn the_arrows_move_the_trees_rows_and_leave_its_search() {
    assert_the_arrows_move_the_rows_and_leave_the_search(&mut searched_tree(), "first");
}

#[test]
fn the_arrows_move_the_pickers_rows_and_leave_its_search() {
    assert_the_arrows_move_the_rows_and_leave_the_search(&mut searched_picker(), "tea");
}

#[test]
fn the_arrows_move_a_settings_lists_rows_and_leave_its_search() {
    assert_the_arrows_move_the_rows_and_leave_the_search(&mut searched_model_list(), "model");
}

#[test]
fn home_and_end_with_a_modifier_move_the_trees_rows_and_leave_its_search() {
    let mut app = searched_tree();
    let held = held_search(&mut app, "first");
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT] {
        chord(&mut app, KeyCode::End, modifiers);
        assert!(tree(&mut app).cursor > 40, "{modifiers:?} end: the last row");
        chord(&mut app, KeyCode::Home, modifiers);
        let first = (tree(&mut app).cursor, search_row(&mut app, 120));
        assert_eq!(first, (0, held.clone()), "{modifiers:?} home: the first row");
    }
}

#[test]
fn a_search_is_edited_at_its_cursor() {
    let mut app = searched_tree();
    let (none, control, alt, shift) =
        (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SHIFT);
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
}

fn long_search() -> (App, String, String) {
    let mut app = searched_tree();
    let long = "one two three four five six seven eight nine ten ".repeat(4);
    type_text(&mut app, long.trim_end());
    let end = search_row(&mut app, 120);
    (app, long, end)
}

#[test]
fn a_search_longer_than_its_row_shows_its_end_and_scrolls_to_its_start_and_back() {
    let (mut app, long, end) = long_search();
    let tail = end.strip_prefix("🔍 …").and_then(|tail| tail.strip_suffix('|')).unwrap_or_default();
    assert!(!tail.is_empty() && long.trim_end().ends_with(tail), "the end: {end}");
    press(&mut app, &[KeyCode::Home]);
    let start = search_row(&mut app, 120);
    assert!(start.starts_with("🔍 |one two") && start.ends_with('…'), "scrolled to start: {start}");
    press(&mut app, &[KeyCode::End]);
    assert_eq!(search_row(&mut app, 120), end, "and back");
}

#[test]
fn a_long_searchs_window_holds_while_its_cursor_is_in_it() {
    let (mut app, _, end) = long_search();
    for _ in 0..3 {
        chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    }
    let back = search_row(&mut app, 120);
    assert_eq!((back.replace('|', ""), back == end), (end.replace('|', ""), false));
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
fn the_wheel_scrolls_the_picker_bringing_its_highlight() {
    let mut app = searched_picker();
    draw(&mut app, 80, 24);
    let window = app.box_content().0;
    mouse(&mut app, MouseEventKind::ScrollDown, window.x, window.y);
    assert_eq!((picker(&mut app).offset, picker(&mut app).cursor), (3, 3));
}

fn scrolled_transcript() -> (App, usize) {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    let bottom = shown_transcript(&app).top;
    (app, bottom)
}

#[test]
fn the_wheel_scrolls_the_transcript_unpinning_it_and_the_window_holds() {
    let (mut app, bottom) = scrolled_transcript();
    assert!(shown_transcript(&app).pinned && bottom > 0);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    assert_eq!((shown_transcript(&app).top, shown_transcript(&app).pinned), (bottom - 3, false));
    draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).top, bottom - 3, "the window holds its place");
}

#[test]
fn the_wheel_does_nothing_over_the_search_line_the_activity_and_notice_lines_the_blank_rows_or_the_status_bar() {
    let (mut app, _) = scrolled_transcript();
    set_live(&mut app, Generate::Send(String::new()));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    app.set_notice(Some(Report::Notice("noted".to_owned())));
    draw(&mut app, 80, 24);
    let (layout, top) = (app.layout, shown_transcript(&app).top);
    for y in (layout.transcript..layout.text_top() - 1).chain([0, layout.status_top(), layout.status_top() + 1]) {
        mouse(&mut app, MouseEventKind::ScrollUp, 5, y);
    }
    assert_eq!((shown_transcript(&app).top, layout.activity, layout.refusal), (top, 2, 1));
}

#[test]
fn the_wheel_over_the_composers_band_scrolls_it_and_its_bar_and_not_the_transcript() {
    let (mut app, _) = scrolled_transcript();
    for n in 0..14 {
        type_text(&mut app, &format!("line {n}"));
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    let bar = |buffer: &Buffer, rows: &[u16]| rows.iter().map(|&y| buffer[(79, y)].symbol()).collect::<String>();
    let buffer = draw(&mut app, 80, 24);
    let (top, bottom) = (app.layout.text_top(), shown_transcript(&app).top);
    assert_eq!((app.composer_offset, bar(&buffer, &[top + 7, top + 8])), (7, "█ ".to_owned()), "a blank pad below");
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top - 2);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top - 1);
    let buffer = draw(&mut app, 80, 24);
    let shown = (app.composer_offset, shown_transcript(&app).top, bar(&buffer, &[top, top + 2]));
    assert_eq!(shown, (4, bottom, " █".to_owned()), "the blank row above does nothing, the thumb follows");
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 1);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, top + 8);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((app.composer_offset, bar(&buffer, &[top - 1, top])), (0, " █".to_owned()), "a blank pad above");
    assert_eq!(draw(&mut app, 160, 24)[(156, top + 2)].symbol(), "█", "in the space right of the page");
}

#[test]
fn a_side_panel_ignores_a_click_and_a_wheel_turn_and_a_click_in_the_composer_counts_from_the_page() {
    let (mut app, _) = scrolled_transcript();
    type_text(&mut app, "abc");
    draw(&mut app, 160, 24);
    let (bottom, composer_y) = (shown_transcript(&app).top, app.layout.text_top());
    for x in [0, 2, 157, 159] {
        mouse(&mut app, MouseEventKind::ScrollUp, x, 5);
        click(&mut app, x, 5);
    }
    assert_eq!((shown_transcript(&app).top, app.focus), (bottom, Focus::Composer), "panels, plain columns");
    mouse(&mut app, MouseEventKind::ScrollUp, 3, 5);
    click(&mut app, 156, 5);
    assert_eq!((shown_transcript(&app).top, app.focus), (bottom - 3, Focus::Transcript), "the spaces beside the page");
    click(&mut app, 6, composer_y);
    assert_eq!(app.composer.editor.cursor(), 1, "a click a column into the page");
}

#[test]
fn the_dock_rises_over_the_transcript_moving_none_of_its_text_and_the_rows_it_covers_take_no_drag_click_or_wheel() {
    let (mut app, _) = scrolled_transcript();
    set_live(&mut app, Generate::Send(String::new()));
    let text = |buffer: &Buffer| (0..6).map(|y| cells(buffer, y, 2, 78)).collect::<Vec<_>>();
    let shown = text(&draw(&mut app, 80, 24));
    draw(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 10, 1);
    app.handle_input(Event::Paste("/".to_owned()));
    draw(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 10, 10);
    let held = (shown_session(&app).selection.on, app.search_line().is_none());
    let (buffer, layout) = (draw(&mut app, 80, 24), app.layout);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 6);
    mouse(&mut app, MouseEventKind::ScrollDown, 5, layout.dock_top());
    let open = app.dock.as_ref().map(|open| (open.offset, open.cursor));
    let kept = (held, text(&buffer), shown_transcript(&app).pinned, open);
    assert_eq!(kept, ((false, true), shown.clone(), true, Some((3, 3))), "no drag, search line or wheel under it");
    assert_eq!([6, 7, 8].map(|y| row(&buffer, y)), ["", "⠋ Generating… 0s", ""], "drawn over the transcript");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 10, 7);
    let picked = shown_session(&app).selection.anchor.is_some();
    assert_eq!((app.focus, app.dock.is_some(), picked), (Focus::Transcript, false, false), "the list closes");
    assert_eq!(text(&draw(&mut app, 80, 24)), shown, "and the transcript stays put");
}

fn two_turns() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 2);
    app
}

#[test]
fn ctrl_up_and_down_move_the_focus_and_stop_at_the_ends() {
    let mut app = two_turns();
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Composer, "nothing past the bottom");
    to_transcript(&mut app);
    to_transcript(&mut app);
    assert_eq!(app.focus, Focus::Transcript, "nothing past the top");
}

#[test]
fn delete_asks_without_taking_the_focus_and_ctrl_down_never_lands_on_the_question() {
    let mut app = two_turns();
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Delete]);
    assert_eq!((app.focus, app.confirmation().is_some()), (Focus::Transcript, true));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((app.focus, app.confirmation().is_some()), (Focus::Transcript, false));
}

#[test]
fn a_click_focuses_the_composer_or_the_transcript_and_the_status_row_nothing() {
    let mut app = two_turns();
    draw(&mut app, 80, 24);
    let top = app.layout.composer_top();
    for (x, y, focus, why) in [
        (10, top + 1, Focus::Composer, "the composer"),
        (10, 2, Focus::Transcript, "the transcript"),
        (10, 22, Focus::Transcript, "the status row focuses nothing"),
        (10, 23, Focus::Transcript, "nor the blank row under it"),
    ] {
        click(&mut app, x, y);
        assert_eq!(app.focus, focus, "{why}");
    }
}

#[test]
fn a_click_moves_the_focus_between_the_composer_and_the_quit_question() {
    let mut app = two_turns();
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/quit");
    assert_eq!(app.focus, Focus::Prompt);
    draw(&mut app, 80, 24);
    let (composer_y, prompt_y) = (app.layout.text_top(), app.layout.prompt_top() + 1);
    click(&mut app, 10, composer_y);
    assert_eq!(app.focus, Focus::Composer);
    click(&mut app, 10, prompt_y);
    assert_eq!(app.focus, Focus::Prompt);
}

fn docked() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    app
}

fn names(app: &App) -> Vec<String> {
    app.dock.as_ref().unwrap().rows.iter().map(|row| row.value.clone()).collect()
}

#[test]
fn the_dock_lists_the_commands_over_the_composer_the_highlight_banded() {
    let mut app = docked();
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(app.layout.dock, 10);
    let shown = [text_row(&buffer, top), text_row(&buffer, top + 3), text_row(&buffer, top + 4)];
    let listed = [
        "❯ chat      Open the chat picker",
        "  hide      Hide messages by number or range",
        "  inspect   Inspector: off",
    ];
    assert_eq!(shown, listed);
    assert_eq!(
        (buffer[(0, top)].fg, buffer[(10, top)].bg, fg_at(&buffer, 13, top + 1)),
        (P.accent, P.selected_bg, P.muted),
        "the highlight's chevron and band, and a row's description muted"
    );
    assert_eq!(cells(&draw(&mut app, 160, 24), top, 0, 9), "   ❯ chat", "the chevron in the space left of the page");
}

#[test]
fn the_docks_highlight_stops_at_its_end() {
    let mut app = docked();
    press(&mut app, &[KeyCode::Down; 20]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 15);
}

#[test]
fn typing_narrows_the_dock_and_tab_completes_its_command() {
    let mut app = docked();
    type_text(&mut app, "set");
    assert_eq!(names(&app), ["/settings"]);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((composer(&app), names(&app)), ("/settings", vec!["/settings".to_owned()]));
}

#[test]
fn esc_closes_the_dock_keeping_the_text_and_an_edit_derives_it_again() {
    let mut app = docked();
    type_text(&mut app, "settings");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "/settings");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(names(&app), ["/settings"]);
}

#[test]
fn a_box_closes_the_dock() {
    let mut app = docked();
    ctrl(&mut app, 's');
    assert!(app.dock.is_none());
}

#[test]
fn enter_runs_the_docks_highlighted_command() {
    let mut app = docked();
    type_text(&mut app, "t");
    assert_eq!(names(&app), ["/temp", "/tree"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))) && composer(&app).is_empty());
}

#[test]
fn an_unknown_command_has_no_dock_and_is_refused() {
    let mut app = docked();
    type_text(&mut app, "nope");
    assert!(app.dock.is_none());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /nope"));
}

#[test]
fn the_dock_offers_only_a_commands_name_at_the_messages_start() {
    let mut app = docked();
    replace(&mut app, "hello /k");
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

fn numbers(list: &str) -> Result<Vec<usize>, Unnumbered> {
    message_numbers(list, 30).map(|numbers| numbers.into_iter().collect())
}

#[test]
fn a_message_number_list_is_the_union_of_its_numbers_and_ranges() {
    assert_eq!(numbers("7"), Ok(vec![7]));
    assert_eq!(numbers(" 5 - 3 ,9,3-4, 30"), Ok(vec![3, 4, 5, 9, 30]), "spaced, reversed and overlapping");
}

#[test]
fn a_malformed_message_number_list_is_refused_before_its_numbers() {
    for list in ["", "x", "3,", ",3", "3,,4", "1-2-3", "-3", "3-", "+3", "3 4", "1.5", "40,x"] {
        assert_eq!(numbers(list), Err(Unnumbered::Malformed), "{list:?}");
    }
}

#[test]
fn a_message_number_list_names_the_first_number_typed_that_is_missing() {
    let big = "99999999999999999999999";
    for (list, missing) in [("31", "31"), ("0-4", "0"), ("2,40-35,50", "40"), ("20-40", "40"), (big, big)] {
        assert_eq!(numbers(list), Err(Unnumbered::Missing(missing.to_owned())), "{list:?}");
    }
}

#[test]
fn the_quit_command_leaves_at_once_with_nothing_running() {
    let (mut app, _events) = start();
    command(&mut app, "/quit");
    assert!(app.quit);
}

fn asked_to_quit() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/quit");
    app
}

#[test]
fn the_quit_command_asks_on_the_prompt_rows_while_streaming() {
    let mut app = asked_to_quit();
    assert!(!app.quit && app.focus == Focus::Prompt);
    for (width, left, columns) in [(80, 0, 80), (160, 5, 150)] {
        let buffer = draw(&mut app, width, 24);
        let asked = [0, 1, 2].map(|row_at| row(&buffer, app.layout.prompt_top() + row_at));
        let (pad, rule) = (" ".repeat(left), "─".repeat(columns));
        let keys = format!("{pad}  y: quit   n / esc: keep working");
        assert_eq!(asked, [format!("{pad}{rule}"), format!("{pad}{QUIT_QUESTION}"), keys], "{width} columns");
    }
}

#[test]
fn the_quit_question_owns_every_key() {
    let mut app = asked_to_quit();
    press(&mut app, &[KeyCode::Enter, KeyCode::Char('Y'), KeyCode::Char('x')]);
    assert!(!app.quit && app.quit_prompt);
}

#[test]
fn n_to_the_quit_question_keeps_the_generation_and_gives_the_focus_back() {
    let mut app = asked_to_quit();
    press(&mut app, &[KeyCode::Char('n')]);
    assert!(!app.quit_prompt && app.focus == Focus::Composer);
    assert!(app.live().is_some());
}

#[test]
fn esc_to_the_quit_question_keeps_working() {
    let mut app = asked_to_quit();
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.quit_prompt);
}

#[test]
fn an_open_message_edit_asks_before_a_quit_and_y_quits() {
    let (mut app, _events) = start();
    reply_chat(&mut app, "Answer.");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    command(&mut app, "/quit");
    let question = |app: &mut App| row(&draw(app, 80, 24), app.layout.prompt_top() + 1);
    assert_eq!(question(&mut app), EDIT_QUIT_QUESTION);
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

fn drafted() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    draw(&mut app, 80, 24);
    replace(&mut app, "draft");
    app
}

#[test]
fn the_esc_that_closes_the_dock_is_no_first_press() {
    let mut app = drafted();
    replace(&mut app, "/t");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert_eq!((composer(&app), app.dock.is_none()), ("/t", true));
}

#[test]
fn esc_presses_apart_or_with_a_key_or_a_paste_between_them_keep_the_composers_text() {
    let mut app = drafted();
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Esc]);
    advance(301);
    press(&mut app, &[KeyCode::Esc]);
    let kept = (composer(&app), app.composer.editor.selected_text());
    assert_eq!(kept, ("draft", Some("t")), "presses apart, the selection kept");
    press(&mut app, &[KeyCode::End, KeyCode::Esc, KeyCode::Right, KeyCode::Esc]);
    assert_eq!(composer(&app), "draft", "a key between them");
    app.handle_input(Event::Paste("!".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "draft!", "a terminal paste between them");
}

#[test]
fn esc_twice_within_300_ms_clears_the_composer_in_one_undo_step() {
    let mut app = drafted();
    press(&mut app, &[KeyCode::Esc]);
    advance(300);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(composer(&app), "");
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "draft");
}

#[test]
fn the_esc_that_dismisses_a_notice_is_a_first_press_and_up_recalls_the_cleared_text() {
    let mut app = drafted();
    app.report(Report::Failure("Not now.".to_owned()));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert_eq!((composer(&app), &app.notice), ("", &None));
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "draft", "kept in the history");
}

#[test]
fn ctrl_q_stops_the_shown_reply_from_the_search_but_not_under_a_box_or_the_quit_question() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 's');
    ctrl(&mut app, 'q');
    assert_eq!(take_report(&mut app), None, "a box keeps it");
    press(&mut app, &[KeyCode::Esc]);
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
fn ctrl_o_flips_verbose_mode_over_the_search_line_and_a_delete_question() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    ctrl(&mut app, 'o');
    assert!(app.ui.verbose && app.search.as_ref().is_some_and(|search| search.text().is_empty()), "the search line");
    press(&mut app, &[KeyCode::Esc, KeyCode::Delete]);
    ctrl(&mut app, 'o');
    assert!(!app.ui.verbose && app.confirmation().is_some(), "and the question stay open");
}

#[test]
fn ctrl_o_does_nothing_under_a_box_or_the_quit_question() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 1);
    set_live(&mut app, Generate::Send(String::new()));
    ctrl(&mut app, 's');
    ctrl(&mut app, 'o');
    assert!(!app.ui.verbose, "a box keeps it");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/quit");
    ctrl(&mut app, 'o');
    assert!(!app.ui.verbose && app.quit_prompt, "so does the quit question");
}

#[test]
fn entering_the_terminal_takes_the_mouse_the_screen_the_pastes_the_focus_and_the_keys() {
    let mut out = Vec::new();
    terminal::enter(&mut out, true).unwrap();
    let entered = String::from_utf8(out).unwrap();
    let taken = [terminal::MOUSE_ON, "\x1b[?1049h", "\x1b[?2004h", "\x1b[?1004h", "\x1b[>5u"];
    assert!(taken.iter().all(|escape| entered.contains(escape)), "{entered:?}");
}

#[test]
fn leaving_the_terminal_gives_them_back() {
    let mut out = Vec::new();
    terminal::leave(&mut out, true).unwrap();
    let left = String::from_utf8(out).unwrap();
    let given = [terminal::MOUSE_OFF, "\x1b[?1049l", "\x1b[<1u", "\x1b[?1004l"];
    assert!(given.iter().all(|escape| left.contains(escape)), "{left:?}");
}

#[test]
fn the_mouse_is_released_even_on_a_panic_before_the_report() {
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
                let before = String::from_utf8(released.lock().unwrap().clone()).unwrap();
                *reported.lock().unwrap() = before.contains(terminal::MOUSE_OFF);
            })
        },
    ));
    let panicked = panic::catch_unwind(|| panic!("the interface panicked on purpose"));
    panic::set_hook(original);
    assert_eq!((panicked.is_err(), *reported.lock().unwrap()), (true, true), "released before the report");
}

#[test]
fn shutdown_closes_every_chat_the_app_holds() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    new_chat(&mut app);
    quit(&mut app);
    assert_eq!((app.shutdown(), app.open_chats().count()), (Ok(()), 0));
}

#[test]
fn shutdown_reports_a_failed_save_once_naming_the_chat() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    let named = format!("Could not save {}: ", shown_chat(&app).name);
    memory().fail(Name::Chats, Some("the chats folder is gone"));
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with(&named), "{message}");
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
    memory().fail(Name::Chats, Some("the chats folder is gone"));
    let message = app.shutdown().unwrap_err();
    assert!(message.starts_with(&named), "{message}");
}

#[test]
fn a_quit_names_each_chat_until_it_is_saved_on_a_line_cut_at_the_pages_edge() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let empty = draw(&mut app, 80, 24);
    let (x, y) = reach(&empty, "No messages yet.", false);
    let saving = format!("Saving {}", "Tea".repeat(60));
    command(&mut app, &format!("/rename {}", &saving["Saving ".len()..]));
    add_user_turn(&app, &id, "Hello.");
    command(&mut app, "/quit");
    assert!(!app.quit, "the write is waited on");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, y), format!("{}{}", " ".repeat(x.into()), &saving[..usize::from(78 - x)]));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&empty, x, y), "muted as the empty transcript is");
    assert_eq!(cells(&draw(&mut app, 160, 24), y, 154, 158), "e   ", "the centered page's edge");
    wait_until(&mut app, |app| app.quit);
}

#[test]
fn each_chat_command_is_refused_without_a_chat() {
    let (mut app, _events) = start();
    for text in "/rename /close /model /delete /hide /unhide /inspect /tree /send".split(' ') {
        command(&mut app, text);
        assert!(refused(&mut app).as_deref() == Some(NO_CHAT) && composer(&app).is_empty(), "{text}");
    }
}

#[test]
fn the_new_command_takes_no_argument() {
    let (mut app, _events) = start();
    command(&mut app, "/new now");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /new"));
}

#[test]
fn a_rename_collapses_its_spaces_and_shows_on_the_status_row() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    command(&mut app, "/rename   Tea   time ");
    assert_eq!(refused(&mut app), None);
    assert_eq!(shown_chat(&app).name, "Tea time");
    assert_eq!(row(&draw(&mut app, 80, 24), 22), "Tea time");
}

#[test]
fn a_rename_requires_a_name() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    command(&mut app, "/rename    ");
    assert!(refused(&mut app).is_some());
}

fn two_chats() -> (App, String, String) {
    let (mut app, _events) = start();
    let first = new_chat(&mut app);
    let second = new_chat(&mut app);
    (app, first, second)
}

#[test]
fn a_new_chat_parks_the_one_shown() {
    let (app, first, second) = two_chats();
    assert!(second != first && app.parked[0].chat.id == first);
}

#[test]
fn a_close_is_refused_while_the_chat_streams() {
    let (mut app, _, second) = two_chats();
    app.runtime.with_chat(&second, |chat| chat.streaming = true).unwrap();
    command(&mut app, "/close");
    assert!(refused(&mut app).is_some());
    assert_eq!(shown_chat(&app).id, second);
}

#[test]
fn a_close_shows_the_chat_shown_before() {
    let (mut app, first, _) = two_chats();
    command(&mut app, "/close");
    assert_eq!(shown_chat(&app).id, first);
}

#[test]
fn a_temporary_chat_offers_no_rename_and_one_typed_is_unknown() {
    let (mut app, _events) = start();
    command(&mut app, "/temp");
    assert!(shown_chat(&app).temporary);
    draw(&mut app, 80, 24);
    type_text(&mut app, "/");
    assert!(app.dock.as_ref().unwrap().rows.iter().all(|row| row.value != "/rename"));
    submit(&mut app, "rename Tea");
    assert_eq!(refused(&mut app).as_deref(), Some("unknown command /rename"));
    assert!(composer(&app).is_empty() && shown_chat(&app).name != "Tea");
}

fn left_temporary(away: impl FnOnce(&mut App)) -> usize {
    let (mut app, _events) = start();
    new_chat(&mut app);
    command(&mut app, "/temp");
    let temporary = shown_chat(&app).id.clone();
    away(&mut app);
    opened(&mut app);
    open_chats_named(&app, &temporary)
}

#[test]
fn closing_a_temporary_chat_discards_it() {
    assert_eq!(left_temporary(|app| command(app, "/close")), 0);
}

#[test]
fn moving_from_a_temporary_chat_to_a_new_one_discards_it() {
    assert_eq!(left_temporary(|app| command(app, "/new")), 0);
}

#[test]
fn moving_from_a_temporary_chat_to_a_saved_one_discards_it_as_its_open_starts() {
    let opening = |app: &mut App| {
        let saved = saved_chat(app, "Saved");
        app.perform(Action::OpenChat(saved));
    };
    assert_eq!(left_temporary(opening), 0);
}

struct Parked {
    app: App,
    long: String,
    offset: usize,
    reply: TurnView,
}

fn parked_mid_reply() -> Parked {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let long = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    let offset = shown_transcript(&app).top;
    command(&mut app, "/inspect");
    set_live(&mut app, Generate::Send(String::new()));
    open_chat(&mut app, &id);
    let reply = add_model_turn(&app, &long, "", "");
    app.handle_event(turn_event!(Start, &long, reply.clone()));
    app.handle_event(delta(&long, "Once upon"));
    Parked { app, long, offset, reply }
}

#[test]
fn a_parked_chats_reply_goes_on_off_screen() {
    let Parked { mut app, long, .. } = parked_mid_reply();
    draw(&mut app, 80, 24);
    assert_eq!((app.live().is_none(), app.layout.activity), (true, 0), "the activity row is the shown chat's");
    let parked = app.parked.iter().find(|session| session.chat.id == long).unwrap();
    assert_eq!(parked.chat.live.as_ref().unwrap().content, "Once upon");
}

#[test]
fn a_generation_in_a_parked_chat_asks_before_a_quit() {
    let Parked { mut app, .. } = parked_mid_reply();
    command(&mut app, "/quit");
    assert!(!app.quit && app.quit_prompt);
}

#[test]
fn a_reopened_chat_keeps_its_inspector_its_window_and_its_reply_so_far() {
    let Parked { mut app, long, offset, .. } = parked_mid_reply();
    open_chat(&mut app, &long);
    assert!(shown_chat(&app).inspector);
    assert!(shown_transcript(&app).top == offset && !shown_transcript(&app).pinned, "its window kept");
    assert_shows(&mut app, "  Once upon");
}

#[test]
fn a_parked_chats_finished_reply_shows_once_reopened() {
    let Parked { mut app, long, mut reply, .. } = parked_mid_reply();
    open_chat(&mut app, &long);
    reword(&mut reply, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &long, reply));
    assert_eq!((app.live().is_none(), transcript(&app).last().unwrap().as_str()), (true, "Once upon a time."));
}

struct Drafts {
    app: App,
    on_disk: String,
    first: String,
}

fn drafts() -> Drafts {
    let (mut app, _events) = start();
    let on_disk = app.runtime.create_chat(false);
    app.runtime.with_chat(&on_disk, |chat| chat.set_draft("Kept on disk.")).unwrap();
    app.runtime.close_chat(&on_disk).unwrap();
    app.runtime.wait_idle();
    app.runtime.flush();
    let first = app.runtime.create_chat(false);
    app.focus = Focus::Composer;
    type_text(&mut app, "Loose");
    open_chat(&mut app, &first);
    Drafts { app, on_disk, first }
}

fn next_starts_draft(app: &App, id: &str) -> String {
    app.runtime.wait_idle();
    app.runtime.flush();
    let (mut next, _events) = launch_on(Arc::new(scratch::prepare_on(&memory(), &routes())));
    open_chat(&mut next, id);
    composer(&next).to_owned()
}

#[test]
fn each_chat_shows_its_own_draft_and_an_empty_one_leaves_the_text_typed_with_no_chat() {
    let Drafts { mut app, on_disk, first } = drafts();
    assert_eq!(composer(&app), "Loose");
    open_chat(&mut app, &on_disk);
    assert_eq!(composer(&app), "Kept on disk.");
    open_chat(&mut app, &first);
    assert_eq!(composer(&app), "Loose", "the chat left keeps it");
}

#[test]
fn nothing_is_undone_across_a_chat_switch() {
    let Drafts { mut app, on_disk, .. } = drafts();
    open_chat(&mut app, &on_disk);
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "Kept on disk.");
}

fn paused(millis: u64) -> (Option<Duration>, String) {
    let Drafts { mut app, first, .. } = drafts();
    type_text(&mut app, " end");
    let woken = app.tick().map(|due| due.duration_since(app.now()));
    advance(millis);
    app.tick();
    (woken, next_starts_draft(&app, &first))
}

#[test]
fn typing_wakes_the_loop_to_hand_the_draft_over_once_it_pauses_a_second() {
    assert_eq!(paused(1000), (Some(Duration::from_secs(1)), "Loose end".to_owned()));
}

#[test]
fn typing_paused_short_of_a_second_hands_nothing_over() {
    assert_eq!(paused(999).1, "");
}

#[test]
fn a_send_clears_the_draft_it_hands_over() {
    let Drafts { mut app, first, .. } = drafts();
    connect(&mut app);
    type_text(&mut app, " end");
    app.tick();
    advance(1000);
    app.tick();
    press(&mut app, &[KeyCode::Enter]);
    wait_until(&mut app, |app| app.live().is_none());
    assert_eq!(next_starts_draft(&app, &first), "");
}

#[test]
fn a_quit_hands_the_draft_over() {
    let Drafts { mut app, first, .. } = drafts();
    type_text(&mut app, " end");
    app.terminate();
    wait_until(&mut app, |app| app.quit);
    drop(app);
    let (mut next, _events) = launch_on(Arc::new(scratch::prepare_on(&memory(), &routes())));
    open_chat(&mut next, &first);
    assert_eq!(composer(&next), "Loose end");
}

const HOUR: u64 = 3_600_000;

struct Hours {
    app: App,
    editing: String,
    replying: String,
    idle: String,
    shown: String,
}

fn idle_chats() -> Hours {
    let (mut app, _events) = start();
    let editing = reply_chat(&mut app, "Answer.");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    let replying = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let idle = new_chat(&mut app);
    let shown = new_chat(&mut app);
    advance(4 * HOUR - 1);
    app.tick();
    Hours { app, editing, replying, idle, shown }
}

fn open(app: &App) -> Vec<String> {
    app.open_chats().map(|chat| chat.id.clone()).collect()
}

#[test]
fn a_parked_chat_stays_open_short_of_the_set_hours_and_the_loop_wakes_when_they_are_up() {
    let Hours { mut app, editing, replying, idle, shown } = idle_chats();
    let due = Some(app.now() + Duration::from_millis(1));
    assert_eq!((open(&app), app.tick()), (vec![shown, idle, replying, editing], due));
}

#[test]
fn a_parked_chat_closes_silently_once_idle_for_the_set_hours_unless_replying_or_editing() {
    let Hours { mut app, editing, replying, shown, .. } = idle_chats();
    advance(1);
    app.tick();
    assert_eq!((open(&app), &app.notice), (vec![shown, replying, editing], &None), "silently");
}

#[test]
fn a_replys_end_or_a_failure_in_it_restarts_its_chats_idle_clock() {
    let Hours { mut app, replying, .. } = idle_chats();
    advance(1000);
    app.tick();
    app.handle_event(StreamEvent::Discarded { chat_id: replying.clone(), turn: None, stopped: true });
    assert_eq!(app.tick(), Some(app.now() + Duration::from_millis(4 * HOUR)), "the reply's end");
    advance(1);
    app.handle_event(StreamEvent::WriteFailed { chat_id: replying, error: Error::ChatSaving });
    assert_eq!(app.tick(), Some(app.now() + Duration::from_millis(4 * HOUR)), "a failure arriving in it");
}

#[test]
fn the_idle_hours_are_read_on_each_tick_and_0_keeps_every_chat_open() {
    let Hours { mut app, editing, replying, shown, .. } = idle_chats();
    app.perform(Action::Set(Target::Ui("close_idle_chats_after"), json!(0)));
    advance(1);
    app.tick();
    assert_eq!(open(&app).len(), 4, "0 keeps every chat open");
    app.perform(Action::Set(Target::Ui("close_idle_chats_after"), json!(1)));
    app.tick();
    assert_eq!(open(&app), [shown, replying, editing]);
}

#[test]
fn a_chat_that_cannot_be_created_leaves_the_shown_chat_and_nothing_behind() {
    let (mut app, _events) = start();
    let shown = new_chat(&mut app);
    on_openrouter_defaults(&app);
    auth_at_mode(0o644);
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
fn a_model_pick_without_a_chat_is_refused() {
    let (mut app, _events) = start();
    alt(&mut app, 'm');
    assert_eq!(failure(&mut app).as_deref(), Some(NO_CHAT));
}

fn send(app: &mut App) {
    command(app, "Hi");
    wait_until(app, |app| app.live().is_none());
}

fn logged(app: &mut App, mark: usize, text: &str) -> (Option<String>, usize, usize) {
    (failure(app), logfile::infos_since(mark, text).len(), logfile::errors_since(mark, text).len())
}

type Refusal<'a> = (&'a str, &'a dyn Fn(&mut App), &'a str);

#[test]
fn a_refusal_is_logged_as_info_never_as_an_error() {
    let (mut app, _events) = start();
    let mark = logfile::mark();
    let id = new_chat(&mut app);
    let no_provider = "Choose a connection provider first.";
    let no_picker = "Model picker is not available for provider \"KoboldCPP\".";
    let inspect = |app: &mut App| {
        command(app, "/inspect");
        command(app, "Hi");
        settle(app);
    };
    let model = |app: &mut App| {
        command(app, "/inspect");
        command(app, "/model");
    };
    let local = |app: &mut App| {
        let local = settings_patch!(connection_preset: Patch::Set("Local".to_owned()));
        app.runtime.update_chat_settings(&id, &local).unwrap();
        command(app, "/model");
    };
    let paths: [Refusal; 4] = [
        ("a send", &send, no_provider),
        ("an inspection", &inspect, no_provider),
        ("/model", &model, no_provider),
        ("/model", &local, no_picker),
    ];
    for (path, refuse, refusal) in paths {
        refuse(&mut app);
        let (shown, infos, errors) = logged(&mut app, mark, refusal);
        assert_eq!((shown.as_deref(), infos > 0, errors), (Some(refusal), true, 0), "{path}");
    }
}

fn failing() -> (App, String) {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let failing = |_: &str, _: &str| (500, String::new());
    routes().route(KOBOLDCPP, failing);
    routes().route("openrouter.ai", failing);
    connect(&mut app);
    (app, id)
}

#[test]
fn a_failed_send_is_logged_once_as_an_error() {
    let (mut app, id) = failing();
    let mark = logfile::mark();
    let size = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(4096))]));
    app.runtime.update_chat_settings(&id, &size).unwrap();
    send(&mut app);
    let failed = "Model detection failed.";
    assert_eq!(logged(&mut app, mark, failed), (Some(failed.to_owned()), 0, 1));
}

#[test]
fn a_failed_inspection_is_logged_once_as_an_error() {
    let (mut app, _) = failing();
    let mark = logfile::mark();
    command(&mut app, "/inspect");
    command(&mut app, "Hi");
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens") };
    let request = inspector.loading.unwrap();
    let source = std::io::Error::other("the disk is gone");
    app.handle_event(StreamEvent::Refused { request, error: Error::Io { path: "inspection".into(), error: source } });
    let failed = "inspection: the disk is gone";
    assert_eq!(logged(&mut app, mark, failed), (Some(failed.to_owned()), 0, 1));
}

#[test]
fn a_failed_model_listing_is_logged_once_as_an_error() {
    let (mut app, _) = failing();
    let mark = logfile::mark();
    on_openrouter(&mut app, "test/model-1");
    command(&mut app, "/model");
    let failed = "Model listing failed.";
    assert_eq!(logged(&mut app, mark, failed), (Some(failed.to_owned()), 0, 1));
}
