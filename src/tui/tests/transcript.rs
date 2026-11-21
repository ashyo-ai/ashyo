use ashyo::chat::{Input, Timestamp};

use super::*;
use crate::tui::status::scanner;
use crate::tui::theme;

#[test]
fn an_empty_screen_is_the_transcript_over_a_blank_row_a_one_row_composer_band_and_the_status_row_over_a_blank_row() {
    let (mut app, _events) = start();
    let buffer = draw(&mut app, 80, 24);
    let layout = app.layout;
    assert_eq!((layout.transcript, layout.body, layout.dock, layout.status_top()), (18, 1, 0, 22));
    assert_eq!([18, 19, 20, 23].map(|y| row(&buffer, y)), [""; 4]);
    let shade = [18, 19, 20, 21].map(|y| [1, 2, 77, 78].map(|x| (buffer[(x, y)].bg, buffer[(x, y)].symbol() == "▀")));
    let band = [(P.base, false), (P.shadow, false), (P.shadow, false), (P.base, false)];
    let half = [(P.base, false), (P.base, true), (P.base, true), (P.base, false)];
    assert_eq!(shade, [[(P.base, false); 4], band, band, half], "a shadow row, the text and a half row under it");
    assert_eq!(fg_at(&buffer, 2, 21), P.shadow);
}

#[test]
fn side_panels_on_the_shadow_run_the_windows_height_beside_the_page_and_the_rows_below_it_narrow_to_it() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    command(&mut app, "/nope");
    let buffer = draw(&mut app, 160, 24);
    let shade = |y: u16| [0, 1, 3, 4, 155, 156, 158, 159].map(|x| u8::from(buffer[(x, y)].bg == P.shadow));
    let (plain, composer) = ([1, 1, 0, 0, 0, 0, 1, 1], [1, 1, 0, 1, 1, 0, 1, 1]);
    assert_eq!([0, app.layout.refusal_top(), 20, 22, 23].map(shade), [plain, plain, composer, plain, plain]);
    let indent = |y: u16| row(&buffer, y).len() - row(&buffer, y).trim_start().len();
    assert_eq!([indent(app.layout.refusal_top()), indent(22)], [5, 5], "the notice and the status at the page's edge");
    let edges = [(157, 0), (157, 156), (156, 155)].map(|(width, x)| draw(&mut app, width, 24)[(x, 0)].bg == P.shadow);
    assert_eq!(edges, [false, true, false], "no room for the left panel, then one column for the right one");
}

fn tall_composer() -> App {
    let (mut app, _events) = start();
    app.focus = Focus::Composer;
    for _ in 0..15 {
        chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    }
    draw(&mut app, 80, 24);
    app
}

#[test]
fn the_composer_grows_to_12_rows_or_a_quarter_of_the_window_whichever_is_fewer() {
    let app = tall_composer();
    assert_eq!((app.layout.transcript, app.layout.body), (13, 6));
    let tall = Layout::new(80, None, false, 30, 0);
    assert_eq!((tall.transcript, tall.body), (63, 12));
}

#[test]
fn a_box_sees_a_one_row_composer_and_the_draft_returns_as_it_stood() {
    let mut app = tall_composer();
    press(&mut app, &[KeyCode::Up; 12]);
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Down; 2]);
    ctrl(&mut app, 's');
    draw(&mut app, 80, 24);
    let (layout, area) = (app.layout, app.box_areas().0);
    assert_eq!((layout.transcript, layout.body, area.height), (13, 1, 16));
    press(&mut app, &[KeyCode::Esc]);
    draw(&mut app, 80, 24);
    assert_eq!((app.layout.body, app.composer_offset), (6, 3));
}

#[test]
fn the_layout_shares_its_rows_between_the_prompt_the_dock_and_the_transcript() {
    for (layout, prompt, prompt_content, dock, transcript) in [
        (Layout::new(24, Some((2, 1)), false, 1, 0), 3, 1, 0, 15),
        (Layout::new(20, Some((2, 30)), false, 1, 0), 8, 6, 0, 6),
        (Layout::new(12, Some((2, 30)), false, 30, 0), 2, 0, 0, 4),
        (Layout::new(14, None, false, 30, 0), 0, 0, 0, 6),
        (Layout::new(24, None, false, 1, 4), 0, 0, 4, 18),
        (Layout::new(12, None, false, 1, 10), 0, 0, 7, 6),
    ] {
        let shared = (layout.prompt, layout.prompt_content, layout.dock, layout.transcript);
        assert_eq!(shared, (prompt, prompt_content, dock, transcript));
    }
}

fn composing(text: &str) -> App {
    let (mut app, _events) = start();
    app.focus = Focus::Composer;
    type_text(&mut app, text);
    app
}

#[test]
fn the_composer_draws_the_spaces_a_line_begins_with() {
    let mut app = composing("  hi");
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(row(&buffer, app.layout.text_top()), "     hi");
}

#[test]
fn an_argument_hint_and_the_cursor_after_a_full_row_stay_on_the_composers_shadow() {
    let mut app = composing("/send ");
    assert_eq!(row(&draw(&mut app, 30, 20), app.layout.text_top()), "   /send  from=user|model|sy");
    for (letters, x, y) in [(24, 27, 0), (25, 4, 1)] {
        replace(&mut app, &"a".repeat(letters));
        let buffer = draw(&mut app, 30, 20);
        let cell = &buffer[(x, app.layout.text_top() + y)];
        assert_eq!((cell.modifier, cell.bg), (Modifier::REVERSED, P.shadow), "{letters} letters");
    }
}

#[test]
fn the_composer_edits_by_word() {
    let mut app = composing("hello there world");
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
}

#[test]
fn the_composer_selects_all_or_by_word_and_breaks_a_line_two_ways() {
    let mut app = composing(" world");
    ctrl(&mut app, 'a');
    assert_eq!(app.composer.editor.selected_text(), Some(" world"));
    press(&mut app, &[KeyCode::End]);
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.composer.editor.selected_text(), Some("world"));
    for (code, modifiers) in [(KeyCode::Enter, KeyModifiers::SHIFT), (KeyCode::Char('j'), KeyModifiers::CONTROL)] {
        press(&mut app, &[KeyCode::End]);
        chord(&mut app, code, modifiers);
    }
    assert_eq!(composer(&app), " world\n\n");
}

#[test]
fn ctrl_z_undoes_a_word_a_step_and_ctrl_r_redoes() {
    let mut app = composing("hello world");
    let (control, shifted) = (KeyModifiers::CONTROL, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    for (c, modifiers, text, why) in [
        ('u', control, "hello world", "ctrl+u no longer undoes"),
        ('z', control, "hello ", "a word a step"),
        ('z', control, "", ""),
        ('z', control, "", "nothing left to undo"),
        ('z', shifted, "", "ctrl+shift+z no longer redoes"),
        ('Z', control, "", "nor does the shifted letter a terminal may report"),
        ('r', control, "hello ", "ctrl+r redoes"),
        ('r', control, "hello world", ""),
        ('r', control, "hello world", "nothing left to redo"),
    ] {
        chord(&mut app, KeyCode::Char(c), modifiers);
        assert_eq!(composer(&app), text, "{why}");
    }
}

#[test]
fn an_edit_after_an_undo_drops_the_redo() {
    let mut app = composing("hello world");
    ctrl(&mut app, 'z');
    type_text(&mut app, "there");
    ctrl(&mut app, 'r');
    assert_eq!(composer(&app), "hello there");
}

#[test]
fn a_run_of_deletions_and_a_paste_are_one_step_each() {
    let mut app = composing("abc");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "abc", "a run of deletions");
    app.handle_input(Event::Paste("def".to_owned()));
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "abc", "a paste");
}

#[test]
fn a_click_in_the_composer_ends_the_undo_step() {
    let mut app = composing("abc");
    draw(&mut app, 40, 20);
    let line = app.layout.text_top();
    click(&mut app, 2, line);
    type_text(&mut app, "X");
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "abc");
}

#[test]
fn a_word_delete_stops_at_a_slash() {
    let mut app = composing("/settings/sub/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(composer(&app), "/settings/");
    chord(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(composer(&app), "/");
}

const FOX: &str = "The quick brown fox jumps over the lazy dog and keeps running far away";

fn fox() -> (App, u16) {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User(FOX)]);
    let buffer = draw(&mut app, 40, 20);
    let first = row_of(&buffer, "The quick");
    (app, first)
}

#[test]
fn a_held_drag_bands_from_where_it_starts() {
    let (mut app, first) = fox();
    let buffer = draw(&mut app, 40, 20);
    assert_eq!(
        [row(&buffer, first), row(&buffer, first + 1)],
        ["   The quick brown fox jumps over the", "   lazy dog and keeps running far"]
    );
    hold(&mut app, (7, first), (36, first + 1));
    let buffer = draw(&mut app, 40, 20);
    assert!(buffer[(7, first)].bg == P.selection && buffer[(6, first)].bg != P.selection);
}

#[test]
fn a_drags_release_copies_it_unwrapped_and_takes_the_band_down() {
    let (mut app, first) = fox();
    hold(&mut app, (7, first), (36, first + 2));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 36, first + 2);
    assert_eq!((app.output.pop(), app.notice.is_none()), (Some(clipboard::copy(&FOX["The ".len()..])), true));
    let buffer = draw(&mut app, 40, 20);
    assert!(buffer[(7, first)].bg != P.selection && !shown_session(&app).selection.on);
}

#[test]
fn a_click_on_the_transcript_copies_nothing_and_focuses_it() {
    let (mut app, first) = fox();
    click(&mut app, 9, first);
    assert_eq!((app.output.is_empty(), app.focus), (true, Focus::Transcript));
}

#[test]
fn a_question_opened_mid_drag_still_lets_it_copy() {
    let (mut app, first) = fox();
    hold(&mut app, (7, first), (12, first));
    press(&mut app, &[KeyCode::Delete]);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 12, first);
    assert_eq!((app.confirmation().is_some(), app.output.pop()), (true, Some(clipboard::copy("quick "))));
}

fn cut_this_out() -> App {
    let (mut app, _events) = start();
    draw(&mut app, 40, 20);
    let y = app.layout.text_top();
    click(&mut app, 3, y);
    type_text(&mut app, "cut this out");
    drag(&mut app, (6, y), (11, y));
    app
}

#[test]
fn a_drag_in_the_composer_selects_and_ctrl_x_cuts_it_in_one_step() {
    let mut app = cut_this_out();
    assert_eq!(app.composer.editor.selected_text(), Some(" this"));
    ctrl(&mut app, 'x');
    assert_eq!((composer(&app), app.output.last()), ("cut out", Some(&clipboard::copy(" this"))));
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "cut this out");
}

#[test]
fn the_composers_selection_waits_behind_a_box_whose_ctrl_c_copies_nothing() {
    let mut app = cut_this_out();
    press(&mut app, &[KeyCode::End]);
    chord(&mut app, KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'c');
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && app.output.is_empty());
    assert_eq!(app.composer.editor.selected_text(), Some("out"));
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
    press(&mut app, &[KeyCode::Char('e')]);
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
    let y = app.layout.text_top();
    click(&mut app, 3, y);
    type_text(&mut app, &format!("a{heart}b"));
    drag(&mut app, (3, y), (6, y));
    assert_eq!(app.composer.editor.selected_text(), Some(format!("a{heart}").as_str()));
}

fn picnic() -> App {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let listed = json!({"data": [{"id": "z-ai/glm-4.6", "name": "Z.ai: GLM 4.6"}]});
    routes().route("openrouter.ai", move |_, _| (200, listed.to_string()));
    stage_stub_account(&app.runtime);
    let connection = json!({"model": "z-ai/glm-4.6", "context_size": 8192, "account": STUB_ACCOUNT});
    let connection = connection.as_object().unwrap().clone();
    let patch = settings_patch!(connection_provider: Patch::Set(openrouter::KEY), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.runtime.rename_chat(&id, "Picnic").unwrap();
    shown_chat_mut(&mut app).name = "Picnic".to_owned();
    app.refresh();
    quiet(&mut app);
    app
}

fn edged(left: &str, right: &str) -> String {
    format!("{left:<0$}{right}", 80 - right.chars().count())
}

#[test]
fn the_status_line_reads_the_model_alone_at_its_right_edge_until_both_counts_exist() {
    let mut app = picnic();
    assert_eq!(shown_chat(&app).status.usage, Some(ContextUsage { used: None, size: Some(8192) }));
    assert_eq!(row(&draw(&mut app, 80, 24), 22), edged("Picnic", "Z.ai: GLM 4.6"));
}

#[test]
fn the_status_line_notes_the_inspector_in_the_warning_role() {
    let mut app = picnic();
    command(&mut app, "/inspect");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, 22), "inspect"), 22), P.warning);
}

fn gauged(app: &mut App) {
    shown_chat_mut(app).status.usage = Some(ContextUsage { used: Some(3100), size: Some(8192) });
}

#[test]
fn the_status_lines_right_reads_the_model_then_the_context_measure_in_the_dim_gray() {
    let mut app = picnic();
    gauged(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 22);
    assert_eq!(line, edged("Picnic", "Z.ai: GLM 4.6 · 3.1k / 8.2k (37%)"));
    assert_eq!(["Z.ai", "·", "3.1k"].map(|text| fg_at(&buffer, column_of(&line, text), 22)), [P.dim; 3]);
    shown_chat_mut(&mut app).status.name = None;
    assert_eq!(row(&draw(&mut app, 80, 24), 22), edged("Picnic", "3.1k / 8.2k (37%)"), "a chat with no model");
}

#[test]
fn a_narrow_status_line_drops_the_right_whole_then_the_lefts_pieces_after_the_title_or_the_working_indicator() {
    let mut app = picnic();
    command(&mut app, "/inspect");
    app.copy_out("x");
    gauged(&mut app);
    assert_eq!(row(&draw(&mut app, 58, 24), 22), "Picnic · inspect · copied");
    assert_eq!(row(&draw(&mut app, 24, 24), 22), "Picnic · copied");
    set_live(&mut app, Generate::Send(String::new()));
    assert_eq!(row(&draw(&mut app, 39, 24), 22), "■⬝⬝⬝⬝⬝⬝⬝ interrupt ctrl+q · 0s · copied");
}

#[test]
fn a_temporary_chats_status_line_names_it_and_its_mark_in_the_dim_gray() {
    let mut app = picnic();
    command(&mut app, "/temp");
    let buffer = draw(&mut app, 80, 24);
    let line = row(&buffer, 22);
    assert_eq!(line, format!("{} (temp)", shown_chat(&app).name));
    let at = column_of(&line, "(temp)");
    assert_eq!((fg_at(&buffer, at - 2, 22), fg_at(&buffer, at + 1, 22)), (P.dim, P.dim));
    command(&mut app, "/close");
    assert_eq!(cells(&draw(&mut app, 80, 24), 22, 0, 8), "Picnic  ", "the chat shown before");
}

fn status(app: &mut App) -> String {
    row(&draw(app, 120, 24), 22)
}

#[test]
fn a_copy_shows_on_the_status_line_alone_with_no_chat_until_the_loop_wakes_three_seconds_on() {
    let (mut app, _events) = start();
    app.copy_out("x");
    assert_eq!((status(&mut app), app.tick()), ("copied".to_owned(), Some(app.now() + Duration::from_secs(3))));
    advance(3000);
    assert_eq!(app.tick(), None, "then waits for events alone");
}

fn five_turns() -> (App, String) {
    let mut app = five();
    let base = status(&mut app);
    to_transcript(&mut app);
    (app, base)
}

#[test]
fn the_status_line_counts_a_searchs_matches_and_the_current_one() {
    let (mut app, base) = five_turns();
    find(&mut app, "zebra");
    assert_eq!(status(&mut app), format!("{base} · no matches"));
    find(&mut app, "message");
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(status(&mut app), format!("{base} · 2/5"));
}

fn ranged() -> (App, String) {
    let (mut app, base) = five_turns();
    find(&mut app, "message");
    press(&mut app, &[KeyCode::Char('n')]);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    (app, base)
}

#[test]
fn the_status_line_counts_a_range_of_one() {
    let (mut app, base) = ranged();
    assert!(status(&mut app).starts_with(&format!("{base} · 1 selected · ")));
}

fn copied_range() -> (App, String) {
    let (mut app, base) = ranged();
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    ctrl(&mut app, 'c');
    (app, base)
}

#[test]
fn the_status_lines_range_matches_and_copy_read_in_the_text_colour() {
    let (mut app, base) = copied_range();
    let buffer = draw(&mut app, 120, 24);
    let line = row(&buffer, 22);
    assert_eq!(line, format!("{base} · 2 selected · 2/5 · copied"));
    assert_eq!(["2 selected", "2/5", "copied"].map(|text| fg_at(&buffer, column_of(&line, text), 22)), [P.text; 3]);
}

#[test]
fn a_blank_search_counts_nothing_on_the_status_line() {
    let (mut app, base) = copied_range();
    find(&mut app, "");
    assert_eq!(status(&mut app), format!("{base} · 2 selected · copied"));
}

#[test]
fn a_newer_flash_replaces_the_older_for_its_own_three_seconds() {
    let (mut app, base) = copied_range();
    find(&mut app, "");
    advance(2000);
    press(&mut app, &[KeyCode::Delete, KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    let deleted = format!("{base} · deleted 2 messages");
    assert_eq!(status(&mut app), deleted);
    advance(2999);
    assert_eq!(status(&mut app), deleted);
    advance(1);
    assert_eq!(status(&mut app), base);
}

#[test]
fn a_deletion_in_a_chat_no_longer_shown_flashes_nothing() {
    let (mut app, _) = five_turns();
    let turn = shown_chat(&app).turns[0].id;
    app.perform(Action::DeleteTurns(vec![turn]));
    app.perform(Action::CreateChat);
    settle(&mut app);
    assert_eq!((app.flashed(), app.parked[0].chat.turns.len()), (None, 4));
}

#[test]
fn a_refusal_shows_above_the_composer_and_nothing_on_the_status_row() {
    let (mut app, _events) = start();
    draw(&mut app, 80, 24);
    alt(&mut app, 'm');
    let buffer = draw(&mut app, 80, 24);
    let shown = (row(&buffer, 17), fg_at(&buffer, 3, 17), row(&buffer, app.layout.status_top()));
    assert_eq!(shown, (format!("   {NO_CHAT}"), P.error, String::new()));
}

#[test]
fn a_refused_send_shows_above_the_composer_and_keeps_its_text() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    type_text(&mut app, "Hello there");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Choose a connection provider first."), fg_at(&buffer, 3, 17)), (17, P.error));
    assert_eq!(composer(&app), "Hello there");
}

fn refused_connection() -> App {
    let (mut app, _events) = start();
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_row(&mut app, "Port");
    let refused = ashyo::transport::Error::EndpointRefused { message: None };
    app.handle_event(StreamEvent::Failed { chat_id: shown_chat(&app).id.clone(), error: Error::Transport(refused) });
    app
}

#[test]
fn a_network_failure_under_a_box_shows_dimmed_above_the_composer_and_outlasts_its_keys_and_pastes_until_one_after() {
    let mut app = refused_connection();
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1");
    let (buffer, text) = (draw(&mut app, 80, 24), "Connection refused.");
    assert_eq!((row(&buffer, 17), fg_at(&buffer, 3, 17)), (format!("   {text}"), dim(P.error, P.text)));
    assert!(!row(&buffer, app.layout.status_top()).contains(text), "not on the status row");
    app.paste("5");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((app.boxes.len(), row_of(&buffer, text), fg_at(&buffer, 3, 17)), (0, 17, P.error), "undimmed");
    press(&mut app, &[KeyCode::Char('x')]);
    assert_eq!(app.notice, None);
}

fn reported() -> (App, String) {
    let (mut app, _events) = start();
    let first = new_chat(&mut app);
    new_chat(&mut app);
    draw(&mut app, 80, 24);
    command(&mut app, "/nope");
    (app, first)
}

fn failed(text: &str) -> Report {
    Report::Failure(text.to_owned())
}

#[test]
fn a_click_and_the_wheel_keep_a_report_and_a_key_dismisses_it_doing_its_work() {
    let (mut app, _) = reported();
    click(&mut app, 5, 2);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 2);
    assert_eq!((app.notice.clone(), app.focus), (Some(failed("unknown command /nope")), Focus::Transcript));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!((app.notice.clone(), app.focus), (None, Focus::Composer));
}

#[test]
fn a_paste_dismisses_a_report() {
    let (mut app, _) = reported();
    app.handle_input(Event::Paste("abc".to_owned()));
    assert_eq!((app.notice.clone(), composer(&app)), (None, "/nopeabc"));
}

#[test]
fn a_newer_report_replaces_it_and_showing_another_chat_dismisses_it_once_drawn() {
    let (mut app, first) = reported();
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    assert_eq!(app.notice, Some(failed("Not now.")));
    draw(&mut app, 80, 24);
    open_chat(&mut app, &first);
    assert_eq!(app.notice, None);
}

#[test]
fn a_long_report_keeps_one_row_cut_with_an_ellipsis() {
    let (mut app, _events) = start();
    let text = format!("first line\n{}", "word ".repeat(40));
    app.report(Report::Failure(text.clone()));
    let buffer = draw(&mut app, 40, 24);
    let shown = format!("   {}…", &text.replace('\n', " ")[..33]);
    assert_eq!((row(&buffer, app.layout.refusal_top()), app.layout.refusal), (shown, 1), "its lines joined");
}

#[test]
fn ctrl_v_pastes_the_tools_clipboard_into_the_composer_focusing_it() {
    let (mut app, _events) = start();
    to_transcript(&mut app);
    app.read_clipboard = Box::new(|| Ok("from the tool".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!((composer(&app), app.focus), ("from the tool", Focus::Composer));
}

#[test]
fn a_terminal_paste_reads_its_carriage_returns_as_line_breaks() {
    let (mut app, _events) = start();
    app.handle_input(Event::Paste("one\rtwo\r\nthree".to_owned()));
    assert_eq!(composer(&app), "one\ntwo\nthree");
}

#[test]
fn a_failed_tool_asks_the_terminal_logging_a_warning_and_its_answer_is_pasted() {
    let (mut app, _events) = start();
    app.read_clipboard = Box::new(|| Ok("from the tool".to_owned()));
    ctrl(&mut app, 'v');
    app.read_clipboard = Box::new(|| Err("no tool works\n".to_owned()));
    let mark = logfile::mark();
    ctrl(&mut app, 'v');
    assert_eq!(
        (app.output.clone(), logfile::messages_since(mark)),
        (vec![clipboard::QUERY.to_owned()], vec!["WARN no tool works".to_owned()])
    );
    chord(&mut app, KeyCode::Char(']'), KeyModifiers::ALT);
    let reply = clipboard::copy(", and the terminal");
    let reply = reply.trim_start_matches("\x1b]").trim_end_matches('\x07');
    for c in reply.chars() {
        let modifiers = if c.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
        chord(&mut app, KeyCode::Char(c), modifiers);
    }
    ctrl(&mut app, 'g');
    assert_eq!(composer(&app), "from the tool, and the terminal");
}

#[test]
fn a_terminals_clipboard_answer_reads_unpadded_and_only_as_its_own() {
    assert_eq!(clipboard::answer("52;c;"), Some(String::new()));
    assert_eq!(clipboard::answer("52;c;aGl"), Some("hi".to_owned()), "unpadded, with stray trailing bits");
    assert_eq!(clipboard::answer("51;c;aGk="), None);
}

#[test]
fn the_search_prompt_takes_the_terminals_paste_and_not_ctrl_v() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    app.handle_input(Event::Paste("tea".to_owned()));
    app.read_clipboard = Box::new(|| Ok(" pot".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(app.search.as_ref().unwrap().text(), "tea");
}

#[test]
fn a_name_field_takes_the_terminals_paste_a_newline_a_space_and_not_ctrl_v() {
    let (mut app, _events) = start();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    run_act(&mut app, "New");
    app.handle_input(Event::Paste("my\nname".to_owned()));
    app.read_clipboard = Box::new(|| Ok(".txt".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(field_text(&app).as_deref(), Some("my name"));
}

#[test]
fn a_box_that_takes_no_text_swallows_a_paste() {
    let (mut app, _events) = start();
    app.boxes.push(itemized(synthetic_prompt(), false));
    app.handle_input(Event::Paste("lost".to_owned()));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && !composer(&app).contains("lost"));
}

fn generating() -> (App, mpsc::Sender<StreamEvent>, String) {
    let (mut app, events) = start();
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    (app, events, id)
}

#[test]
fn a_replys_scanner_interrupt_key_and_time_lead_the_status_bar_a_stall_skipping_to_the_step_its_40_ms_grid_reached() {
    let (mut app, ..) = generating();
    advance(370);
    let buffer = draw(&mut app, 80, 24);
    let shown = (row(&buffer, 22), app.tick());
    assert_eq!(shown, ("⬝⬝⬝■■■■■ interrupt ctrl+q · 0s".to_owned(), Some(app.now() + Duration::from_millis(30))));
    let colors = [9, 19, 26, 28].map(|x| buffer[(x, 22)].fg);
    assert_eq!((colors, buffer[(9, 22)].modifier), ([P.text, P.dim, P.muted, P.dim], Modifier::BOLD));
}

fn scanned(step: u32) -> (String, Vec<Color>) {
    theme::show(ColorScheme::BlueGraphite);
    let cells = scanner(step);
    (cells.iter().map(|cell| cell.content.as_ref()).collect(), cells.iter().filter_map(|cell| cell.style.fg).collect())
}

#[test]
fn the_scanners_head_sweeps_right_and_back_holding_at_each_end_while_its_trail_drains() {
    assert_eq!(
        [0, 7, 9, 14, 18, 24, 30, 54].map(|step| scanned(step).0),
        ["■⬝⬝⬝⬝⬝⬝⬝", "⬝⬝■■■■■■", "⬝⬝⬝■■■■■", "⬝⬝⬝⬝⬝⬝⬝⬝", "⬝⬝⬝⬝⬝■■■", "■■■■■■⬝⬝", "⬝⬝⬝⬝⬝⬝⬝⬝", "■⬝⬝⬝⬝⬝⬝⬝"]
    );
}

#[test]
fn the_scanners_head_and_trail_blend_the_accent_into_the_background_and_its_unlit_cells_breathe() {
    let rgb = |colors: &[(u8, u8, u8)]| colors.iter().map(|&(r, g, b)| Color::Rgb(r, g, b)).collect::<Vec<_>>();
    let trail = [(27, 43, 58), (35, 57, 78), (48, 82, 111), (67, 119, 162), (102, 183, 231), (97, 175, 239)];
    assert_eq!(scanned(5).1, rgb(&[&trail[..], &[(53, 91, 124); 2]].concat()));
    assert_eq!([scanned(0).1[1], scanned(7).1[0]], *rgb(&[(27, 43, 58), (63, 111, 151)]), "from 0.3 to full");
}

#[test]
fn a_reply_not_yet_started_reads_waiting_longer_as_its_seconds_pass() {
    let (mut app, ..) = generating();
    assert_shows(&mut app, "Assistant · #1");
    assert_hides(&mut app, "Waiting");
    for (millis, label, time) in [
        (3000, "  Waiting for model… (3s)", "3s"),
        (5000, "  Still waiting for first response… (8s)", "8s"),
        (22_000, "  Provider is taking unusually long… (30s)", "30s"),
    ] {
        advance(millis);
        assert!(status(&mut app).ends_with(&format!("ctrl+q · {time}")));
        assert_shows(&mut app, label);
    }
}

fn streaming() -> (App, String) {
    let (mut app, events, id) = generating();
    advance(30_000);
    let reply = add_model_turn(&app, &id, "", "");
    for event in [turn_event!(Start, &id, reply), delta(&id, "Once upon"), delta(&id, " a time")] {
        events.send(event).unwrap();
    }
    app.receive(None);
    (app, id)
}

#[test]
fn a_replys_deltas_replace_the_waiting_line_and_its_time_reads_in_minutes() {
    let (mut app, ..) = streaming();
    assert_hides(&mut app, "Provider is taking");
    assert_shows(&mut app, "  Once upon a time");
    advance(35_000);
    assert!(status(&mut app).ends_with("ctrl+q · 1m 05s"));
}

#[test]
fn a_wake_within_16_ms_of_a_frame_is_held_to_its_16_ms_mark_and_one_at_the_mark_draws_at_once() {
    let (mut app, _events) = start();
    app.tick();
    advance(15);
    assert_eq!(app.held_until(), Some(app.now() + Duration::from_millis(1)));
    advance(1);
    assert_eq!(app.held_until(), None);
}

#[test]
fn a_failed_generation_replaces_the_older_report_and_takes_its_reply_down() {
    let (mut app, id) = streaming();
    app.report(Report::Failure("Busy.".to_owned()));
    app.handle_event(StreamEvent::Failed { chat_id: id, error: Error::ApiKeyRequired });
    assert_eq!((app.live().is_none(), failure(&mut app).as_deref()), (true, Some("API key is required.")));
    assert_hides(&mut app, "Once upon a time");
    assert_hides(&mut app, "interrupt");
}

#[test]
fn a_discarded_generation_leaves_the_empty_chat() {
    let (mut app, _events, id) = generating();
    app.handle_event(turn_event!(Discarded, &id, None, stopped: false));
    assert!(app.live().is_none());
    assert_shows(&mut app, "No messages yet.");
}

fn sent_hi() -> (App, String, TurnView) {
    let (mut app, events) = start();
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    let sent = add_user_turn(&app, &id, "Hi.");
    events.send(turn_event!(Append, &id, sent)).unwrap();
    app.drain_events();
    add_user_turn(&app, &id, "Unseen.");
    app.refresh();
    let reply = add_model_turn(&app, &id, "", "");
    let start = TurnView { index: 1, ..reply.clone() };
    for event in [turn_event!(Start, &id, start), delta(&id, "Once upon"), delta(&id, " a time.")] {
        app.handle_event(event);
    }
    (app, id, reply)
}

fn under(app: &mut App) -> bool {
    let buffer = draw(app, 80, 24);
    row_of(&buffer, "  Hi.") < row_of(&buffer, "  Once upon a time.")
}

#[test]
fn a_sent_message_lands_from_its_event_and_a_turn_without_one_stays_unseen() {
    let (mut app, ..) = sent_hi();
    assert_eq!(transcript(&app), ["Hi."]);
    assert_hides(&mut app, "Unseen.");
}

#[test]
fn a_streaming_reply_is_drawn_after_the_sent_message_without_joining_the_transcript() {
    let (mut app, ..) = sent_hi();
    assert_shows(&mut app, "Assistant · #2");
    assert_shows(&mut app, "  Once upon a time.");
    assert_eq!(transcript(&app), ["Hi."]);
    assert!(under(&mut app));
}

#[test]
fn a_finished_reply_is_patched_in_after_the_sent_message() {
    let (mut app, id, mut reply) = sent_hi();
    reword(&mut reply, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &id, reply.clone()));
    assert_eq!(
        (app.live().is_none(), transcript(&app)),
        (true, vec!["Hi.".to_owned(), "Once upon a time.".to_owned()])
    );
    assert!(under(&mut app));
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
    app.handle_event(delta(&id, &content));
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

type Alerts = Arc<Mutex<Vec<String>>>;

struct Alerting {
    app: App,
    id: String,
    reply: TurnView,
    sent: Alerts,
}

const IN_TEA: &str = "in Tea &amp; &lt;Cake&gt;";

fn alerting() -> Alerting {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    app.perform(Action::RenameChat("Tea & <Cake>".to_owned()));
    let sent: Alerts = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&sent);
    app.notify = Arc::new(move |body| {
        kept.lock().unwrap().push(body.to_owned());
        Ok(())
    });
    let reply = add_model_turn(&app, &id, "Hi.", "");
    Alerting { app, id, reply, sent }
}

fn ended(alerting: &mut Alerting, events: Vec<StreamEvent>) -> Vec<String> {
    set_live(&mut alerting.app, Generate::Send(String::new()));
    for event in events {
        alerting.app.handle_event(event);
    }
    settle(&mut alerting.app);
    std::mem::take(&mut *alerting.sent.lock().unwrap())
}

fn finished(alerting: &Alerting) -> Vec<StreamEvent> {
    vec![turn_event!(Finished, &alerting.id, alerting.reply.clone())]
}

fn unfocused() -> Alerting {
    let mut alerting = alerting();
    alerting.app.handle_input(Event::FocusLost);
    alerting
}

#[test]
fn a_reply_alerts_nothing_while_the_terminal_is_focused_from_startup() {
    let mut alerting = alerting();
    let events = finished(&alerting);
    assert_eq!(ended(&mut alerting, events), Vec::<String>::new());
}

#[test]
fn an_unfocused_reply_an_empty_reply_and_a_failure_each_alert_naming_the_chat() {
    let mut alerting = unfocused();
    let events = finished(&alerting);
    assert_eq!(ended(&mut alerting, events), [format!("Assistant replied {IN_TEA}")]);
    let id = alerting.id.clone();
    let empty =
        vec![turn_event!(Start, &id, alerting.reply.clone()), turn_event!(Discarded, &id, None, stopped: false)];
    assert_eq!(ended(&mut alerting, empty), [format!("Assistant sent an empty reply {IN_TEA}")]);
    let failed = vec![StreamEvent::Failed { chat_id: id, error: Error::ApiKeyRequired }];
    assert_eq!(ended(&mut alerting, failed), [format!("Generation failed {IN_TEA}: API key is required.")]);
}

#[test]
fn a_generation_the_user_stopped_alerts_nothing() {
    let mut alerting = unfocused();
    let id = alerting.id.clone();
    for event in [turn_event!(Stopped, &id, alerting.reply.clone()), turn_event!(Discarded, &id, None, stopped: true)] {
        assert_eq!(ended(&mut alerting, vec![event]), Vec::<String>::new());
    }
}

#[test]
fn a_parked_chats_failure_alerts_and_is_only_logged() {
    let mut alerting = unfocused();
    command(&mut alerting.app, "/temp");
    alerting.app.handle_event(StreamEvent::Failed { chat_id: alerting.id.clone(), error: Error::ApiKeyRequired });
    settle(&mut alerting.app);
    let alerted = std::mem::take(&mut *alerting.sent.lock().unwrap());
    assert_eq!(
        (alerted, &alerting.app.notice),
        (vec![format!("Generation failed {IN_TEA}: API key is required.")], &None)
    );
}

#[test]
fn a_temporary_chats_alert_marks_its_default_name() {
    let mut alerting = unfocused();
    command(&mut alerting.app, "/temp");
    let temporary = shown_chat(&alerting.app).id.clone();
    let replied = turn_event!(Finished, &temporary, add_model_turn(&alerting.app, &temporary, "Hi.", ""));
    let named = format!("Assistant replied in {} (temp)", shown_chat(&alerting.app).name);
    assert_eq!(ended(&mut alerting, vec![replied]), [named]);
}

#[test]
fn the_reply_alert_setting_alerts_always_when_unfocused_or_never() {
    let mut alerting = alerting();
    alerting.app.handle_input(Event::FocusGained);
    alerting.app.ui.reply_alert = ashyo::config::ReplyAlert::Always;
    let events = finished(&alerting);
    assert_eq!(ended(&mut alerting, events).len(), 1, "always");
    alerting.app.handle_input(Event::FocusLost);
    alerting.app.ui.reply_alert = ashyo::config::ReplyAlert::Off;
    let events = finished(&alerting);
    assert_eq!(ended(&mut alerting, events), Vec::<String>::new(), "off");
}

#[test]
fn a_failed_notification_rings_the_bell_instead() {
    let mut alerting = unfocused();
    alerting.app.notify = Arc::new(|_| Err(std::io::Error::other("no daemon")));
    alerting.app.output.clear();
    let events = finished(&alerting);
    ended(&mut alerting, events);
    assert_eq!(alerting.app.output, [crate::tui::alert::BELL]);
}

struct Swiping {
    app: App,
    id: String,
    greetings: TurnView,
    preview: TurnView,
}

fn swiping() -> Swiping {
    let (mut app, _events) = start();
    let id = chat_with_greetings(&mut app);
    let greetings = shown_chat(&app).turns[0].clone();
    let mut preview = greetings.clone();
    let swiped = said(&mut preview).clone();
    Arc::make_mut(&mut preview.turn).append_item(swiped, queued());
    reword(&mut preview, "");
    set_live(&mut app, Generate::Swipe(greetings.id));
    app.handle_event(turn_event!(Start, &id, preview.clone()));
    app.handle_event(delta(&id, "Howdy."));
    Swiping { app, id, greetings, preview }
}

#[test]
fn a_swipe_previews_its_alternate_without_joining_the_transcript() {
    let Swiping { mut app, .. } = swiping();
    assert_shows(&mut app, "  Howdy.");
    assert_shows(&mut app, "‹ 3/3 ›");
    assert_eq!(transcript(&app), ["Hi."]);
}

#[test]
fn a_discarded_swipe_puts_the_turn_back() {
    let Swiping { mut app, id, greetings, .. } = swiping();
    app.handle_event(turn_event!(Discarded, &id, Some(greetings), stopped: false));
    assert!(app.live().is_none());
    assert_shows(&mut app, "‹ 1/2 ›");
    assert_hides(&mut app, "Howdy.");
}

#[test]
fn a_stopped_swipes_outcome_turn_takes_its_place() {
    let Swiping { mut app, id, mut preview, .. } = swiping();
    reword(&mut preview, "Howdy.");
    app.handle_event(turn_event!(Stopped, &id, preview));
    assert_eq!((app.live().is_none(), transcript(&app)), (true, vec!["Howdy.".to_owned()]));
    assert_shows(&mut app, "‹ 3/3 ›");
}

fn thirty() -> (App, String) {
    let (mut app, _events) = start();
    let id = chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    (app, id)
}

fn marked_thirty() -> (App, String) {
    let (mut app, id) = thirty();
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    (app, id)
}

fn block_starts(app: &App) -> Vec<usize> {
    let blocks = &shown_transcript(app).blocks;
    (0..blocks.len()).map(|at| blocks.start(at)).collect()
}

fn mark_place(app: &App) -> (Option<usize>, usize) {
    (shown_chat(app).marked(), shown_transcript(app).top)
}

#[test]
fn no_message_is_marked_without_the_transcripts_focus() {
    let (mut app, _) = thirty();
    let buffer = draw(&mut app, 80, 24);
    assert!((0..app.layout.transcript).all(|y| buffer[(0, y)].symbol() != "┃"));
}

#[test]
fn the_focused_transcript_marks_the_newest_messages_card_rows_in_the_accent() {
    let (mut app, _) = marked_thirty();
    let buffer = draw(&mut app, 80, 24);
    let newest = row_of(&buffer, "message 29");
    let marks = [newest - 1, newest].map(|y| (buffer[(0, y)].symbol().to_owned(), fg_at(&buffer, 0, y)));
    assert_eq!(marks, [("┃".to_owned(), P.accent), ("┃".to_owned(), P.accent)]);
    assert_eq!(
        (row(&buffer, newest - 2), shown_chat(&app).marked()),
        (String::new(), Some(29)),
        "a blank between cards"
    );
}

#[test]
fn up_marks_the_message_above_and_the_window_follows() {
    let (mut app, _) = marked_thirty();
    let last = shown_transcript(&app).blocks.total() - usize::from(app.layout.transcript);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(mark_place(&app), (Some(28), block_starts(&app)[28].min(last)));
}

#[test]
fn a_mark_on_the_last_message_stays_put_as_one_is_appended() {
    let (mut app, id) = marked_thirty();
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "message 30")));
    assert_eq!(shown_chat(&app).marked(), Some(29));
}

#[test]
fn leaving_the_transcript_clears_the_mark_and_ctrl_home_from_the_composer_scrolls() {
    let (mut app, _) = marked_thirty();
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    assert_eq!(shown_chat(&app).marked(), None);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!((app.focus, shown_transcript(&app).top), (Focus::Composer, 0));
}

fn near_the_top() -> App {
    let (mut app, _) = marked_thirty();
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    app
}

#[test]
fn entering_the_transcript_marks_the_last_message_and_one_in_the_window_leaves_it_still() {
    let (mut app, _) = marked_thirty();
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    to_transcript(&mut app);
    assert_eq!(shown_chat(&app).marked(), Some(29));
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(mark_place(&app), (Some(2), 0));
}

#[test]
fn g_and_shift_g_are_unbound() {
    let mut app = near_the_top();
    for code in [KeyCode::Char('g'), KeyCode::Char('G')] {
        press(&mut app, &[code]);
        let place = (shown_chat(&app).marked(), shown_transcript(&app).top, shown_transcript(&app).pinned);
        assert_eq!(place, (Some(2), 0, false), "{code:?}");
    }
}

#[test]
fn end_and_home_scroll_without_moving_the_mark() {
    let mut app = near_the_top();
    for (code, pinned) in [(KeyCode::End, true), (KeyCode::Home, false)] {
        press(&mut app, &[code]);
        draw(&mut app, 80, 24);
        let place = (shown_transcript(&app).pinned, shown_transcript(&app).top == 0, shown_chat(&app).marked());
        assert_eq!(place, (pinned, !pinned, Some(2)), "{code:?}");
    }
}

#[test]
fn a_mark_one_past_the_bottom_lands_a_quarter_down_the_window() {
    let mut app = near_the_top();
    press(&mut app, &[KeyCode::Down; 3]);
    assert_eq!(mark_place(&app), (Some(5), 0), "still while each is wholly in it");
    press(&mut app, &[KeyCode::Down]);
    let visible = usize::from(app.layout.transcript);
    assert_eq!(mark_place(&app), (Some(6), block_starts(&app)[6] - visible / 4));
}

#[test]
fn ctrl_end_marks_the_last_message_and_pins_the_window() {
    let mut app = near_the_top();
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!((shown_chat(&app).marked(), shown_transcript(&app).pinned), (Some(29), true));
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

fn range_place(app: &App) -> (Option<(usize, usize)>, usize) {
    (shown_chat(app).selection(), shown_transcript(app).top)
}

fn first_row(app: &App, turn: usize) -> usize {
    shown_transcript(app).blocks.start(shown_chat(app).block_at(&shown_transcript(app).blocks, turn).unwrap())
}

fn ranged_thirty() -> App {
    let (mut app, _) = marked_thirty();
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    app
}

#[test]
fn shift_up_anchors_a_range_at_the_mark_each_message_in_it_drawn_marked() {
    let mut app = ranged_thirty();
    let buffer = draw(&mut app, 80, 24);
    let barred = |text: &str| buffer[(0, row_of(&buffer, text))].symbol() == "┃";
    let bars = ["User · #28", "message 27", "User · #29", "message 28", "User · #30", "message 29"].map(barred);
    assert_eq!(bars, [false, false, true, true, true, true]);
}

#[test]
fn up_extends_a_range_scrolling_only_as_far_as_the_marks_message() {
    let mut app = ranged_thirty();
    let top = shown_transcript(&app).top;
    press(&mut app, &[KeyCode::Up; 3]);
    assert_eq!(range_place(&app), (Some((25, 29)), top), "still while the mark is in the window");
    press(&mut app, &[KeyCode::Up; 5]);
    assert_eq!(range_place(&app), (Some((20, 29)), first_row(&app, 20)));
}

fn ranged_from_twenty() -> App {
    let mut app = ranged_thirty();
    press(&mut app, &[KeyCode::Up; 8]);
    app
}

#[test]
fn page_up_and_down_extend_a_range_a_windows_height_of_rows() {
    let mut app = ranged_from_twenty();
    press(&mut app, &[KeyCode::PageUp]);
    assert_eq!(range_place(&app), (Some((14, 29)), first_row(&app, 14)));
    press(&mut app, &[KeyCode::PageDown]);
    let bottom = first_row(&app, 20) + 2 - usize::from(app.layout.transcript);
    assert_eq!(range_place(&app), (Some((20, 29)), bottom), "scrolling the mark's last row to the bottom");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(shown_chat(&app).selection(), Some((21, 29)), "down extends it by one");
}

#[test]
fn home_extends_a_range_to_the_first_message_and_shift_with_a_paging_key_is_unbound() {
    let mut app = ranged_from_twenty();
    press(&mut app, &[KeyCode::Home]);
    assert_eq!(range_place(&app), (Some((0, 29)), 0));
    for code in [KeyCode::Home, KeyCode::End, KeyCode::PageUp, KeyCode::PageDown] {
        chord(&mut app, code, KeyModifiers::SHIFT);
        assert_eq!(range_place(&app), (Some((0, 29)), 0), "shift+{code:?}");
    }
}

fn back_on_the_anchor() -> App {
    let mut app = ranged_from_twenty();
    press(&mut app, &[KeyCode::Home]);
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    app
}

#[test]
fn ctrl_end_moves_a_range_back_onto_its_anchor_a_range_of_one() {
    let app = back_on_the_anchor();
    let bottom = first_row(&app, 29) + 2 - usize::from(app.layout.transcript);
    assert_eq!(range_place(&app), (Some((29, 29)), bottom));
}

#[test]
fn a_range_of_one_acts_as_the_mark_and_while_editing_paging_only_scrolls() {
    let mut app = back_on_the_anchor();
    press(&mut app, &[KeyCode::Char('e')]);
    assert!(shown_chat(&app).edit.is_some());
    press(&mut app, &[KeyCode::PageUp]);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(range_place(&app), (Some((29, 29)), 0));
    type_text(&mut app, "!");
    assert!(rows(&draw(&mut app, 80, 24)).iter().any(|row| row.contains("message 29!")));
}

#[test]
fn esc_ends_a_range_and_does_nothing_else() {
    let mut app = ranged_thirty();
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).anchor.is_none() && app.boxes.is_empty());
}

#[test]
fn a_range_started_off_screen_anchors_where_down_starts_and_leaving_the_transcript_ends_it() {
    let (mut app, _) = marked_thirty();
    press(&mut app, &[KeyCode::Home]);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(range_place(&app), (Some((0, 1)), 0));
    chord(&mut app, KeyCode::Down, KeyModifiers::CONTROL);
    to_transcript(&mut app);
    let chat = shown_chat(&app);
    assert_eq!((chat.anchor, chat.marked()), (None, Some(29)));
}

#[test]
fn a_transcript_empty_on_entry_marks_nothing_for_delete_until_down_sets_a_mark() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    to_transcript(&mut app);
    app.handle_event(turn_event!(Append, &id, add_user_turn(&app, &id, "Hello.")));
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Delete]);
    assert!(app.confirmation().is_none() && shown_chat(&app).marked().is_none());
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(shown_chat(&app).marked(), Some(0));
}

fn asked_for_two() -> App {
    let mut app = five();
    draw(&mut app, 80, 24);
    mark(&mut app, 1);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Home, KeyCode::Delete]);
    app
}

#[test]
fn delete_on_a_range_asks_once_for_all_its_messages_through_a_refresh() {
    let mut app = asked_for_two();
    asks_delete(&mut app, "Delete 2 messages?", None);
    app.refresh();
    assert!(app.confirmation().is_some());
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.confirmation().is_none() && transcript(&app).len() == 5, "keep closes it");
}

#[test]
fn a_deleted_range_leaves_the_mark_on_the_first_message_left() {
    let mut app = asked_for_two();
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    let (chat, kept) = (shown_chat(&app), ["message 2", "message 3", "message 4"].map(String::from));
    assert_eq!(
        (transcript(&app), chat.anchor, chat.marked(), app.focus),
        (kept.to_vec(), None, Some(0), Focus::Transcript)
    );
}

#[test]
fn a_reply_starting_closes_a_delete_question() {
    let mut app = asked_for_two();
    set_live(&mut app, Generate::Send(String::new()));
    app.refresh();
    assert!(app.confirmation().is_none());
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

fn slashed() -> (App, String) {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    let hidden = row(&draw(&mut app, 80, 23), 0);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    (app, hidden)
}

#[test]
fn slash_opens_the_search_line_over_the_transcripts_top_row_keeping_the_status() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    let status = row(&draw(&mut app, 80, 23), 21);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home, KeyCode::Char('/')]);
    assert_eq!(row(&draw(&mut app, 80, 24), 0), "   🔍");
    type_text(&mut app, "MESSAGE 1");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!([row(&buffer, 0), row(&buffer, 22)], ["   🔍 MESSAGE 1".to_owned(), status]);
    let buffer = draw(&mut app, 160, 24);
    let wide = (buffer[(0, 0)].bg, buffer[(20, 0)].bg);
    assert_eq!(wide, (P.shadow, P.base), "the panel, the plain line");
}

#[test]
fn a_click_on_the_search_line_does_nothing_and_a_drag_onto_it_stops_below_it() {
    let (mut app, hidden) = slashed();
    let marked = shown_chat(&app).marked();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 10, 0);
    assert_eq!((shown_chat(&app).marked(), app.drag.is_none()), (marked, true));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 10, 0);
    let copied = drag_copy(&mut app, (10, 3), (4, 0));
    assert!(!copied.contains(hidden.trim()), "{copied:?}, {hidden:?}");
}

fn searched_message_1() -> (App, Vec<usize>) {
    let (mut app, _) = slashed();
    type_text(&mut app, "MESSAGE 1");
    press(&mut app, &[KeyCode::Enter]);
    let (blocks, turns) = (&shown_transcript(&app).blocks, &shown_chat(&app).turns);
    let block = |message: &Uuid| {
        let turn = turns.iter().find(|turn| turn.active().unwrap().id == *message).unwrap();
        blocks.start(blocks.position(&super::chat::Key::Turn(turn.id)).unwrap())
    };
    let found =
        listed(&shown_transcript(&app).matches).iter().map(|(_, said, (_, line), _)| block(said) + 1 + line).collect();
    (app, found)
}

#[test]
fn enter_searches_in_any_case_closing_the_line_on_the_first_match() {
    let (app, found) = searched_message_1();
    assert!(app.search.is_none());
    assert_eq!((found.len(), shown_transcript(&app).top), (11, found[0]), "message 1 and message 10 to 19");
}

#[test]
fn the_current_match_alone_reads_bold_on_the_accent() {
    let (mut app, found) = searched_message_1();
    let buffer = draw(&mut app, 80, 24);
    let y = (found[0] - shown_transcript(&app).top) as u16;
    assert_eq!(row(&buffer, y), "   message 1", "at the page's edge");
    assert_eq!((buffer[(3, y)].bg, buffer[(3, y)].fg), (P.accent, P.on_accent));
    assert!(buffer[(3, y)].modifier.contains(Modifier::BOLD));
    assert_eq!((buffer[(2, y)].bg, buffer[(12, y)].bg), (P.base, P.base), "only the run that matches");
}

#[test]
fn the_kept_window_outlasts_a_wake_and_follows_the_current_match_clamped() {
    let (mut app, found) = searched_message_1();
    let y = (found[0] - shown_transcript(&app).top) as u16;
    for (current, look) in [(1, (P.search, P.search_text)), (99, (P.accent, P.on_accent))] {
        app.transcript_mut().expect("a chat is shown").current = current;
        let buffer = draw(&mut app, 80, 24);
        assert_eq!((buffer[(6, y)].bg, buffer[(6, y)].fg), look, "match {current}");
        app.handle_event(StreamEvent::Wake);
        assert!(shown_session(&app).kept.is_some(), "kept past a wake after match {current}'s draw");
    }
}

#[test]
fn a_window_takes_from_a_block_only_the_rows_it_draws() {
    let (mut app, _events) = start();
    reply_chat(&mut app, &"A line.\n\n".repeat(6));
    let (chat, look) = (shown_chat(&app), app.look());
    let blocks = chat.blocks(&look);
    let block = blocks.list().iter().max_by_key(|block| chat.block_height(block, &look)).unwrap();
    let (full, kept) = (chat.block_rows(block, &look).drawn, chat.block_rows_in(block, &look, 2..5));
    assert_eq!((full.len() > 5, kept), (true, full[2..5].to_vec()));
}

#[test]
fn a_focus_change_keeps_the_kept_window() {
    let mut app = searched_message_1().0;
    draw(&mut app, 80, 24);
    app.handle_event(StreamEvent::Terminal(Ok(Event::FocusLost)));
    assert!(shown_session(&app).kept.is_some());
}

#[test]
fn n_and_shift_n_step_through_the_matches_wrapping() {
    let (mut app, found) = searched_message_1();
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!((shown_transcript(&app).current, shown_transcript(&app).top), (1, found[1]));
    press(&mut app, &[KeyCode::Char('N'), KeyCode::Char('N')]);
    let top = found[10].min(shown_transcript(&app).blocks.total() - 20);
    assert_eq!((shown_transcript(&app).current, shown_transcript(&app).top), (10, top));
}

#[test]
fn esc_closes_the_search_line_leaving_the_search_standing() {
    let (mut app, _) = searched_message_1();
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, "zebra");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.search.is_none() && shown_transcript(&app).query == "MESSAGE 1");
}

#[test]
fn a_search_for_nothing_clears_every_highlight() {
    let (mut app, _) = searched_message_1();
    press(&mut app, &[KeyCode::Char('/'), KeyCode::Enter]);
    let buffer = draw(&mut app, 80, 24);
    assert!(shown_transcript(&app).matches.is_empty());
    assert!((0..20).all(|y| (0..80).all(|x| ![P.accent, P.search].contains(&buffer[(x, y)].bg))));
}

const RUN: &str = "Run:\r\n~~~sh\nls\n~~~";

fn run_done() -> (App, TurnView) {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, RUN);
    let reply = add_model_turn(&app, &id, "Done.", "Think.");
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    (app, reply)
}

#[test]
fn ctrl_c_copies_a_reply_without_its_reasoning_and_a_message_as_stored() {
    let (mut app, _) = run_done();
    mark(&mut app, 1);
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy("Done.")));
    mark(&mut app, 0);
    chord(&mut app, KeyCode::Char('C'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.output.pop(), Some(clipboard::copy(RUN)), "line ends too");
}

fn hidden_range() -> (App, TurnView) {
    let (mut app, reply) = run_done();
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('h')]);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    (app, reply)
}

#[test]
fn ctrl_c_copies_a_range_as_plain_text_the_hidden_message_too() {
    let (mut app, _) = hidden_range();
    ctrl(&mut app, 'c');
    let range = "User: Run:\n~~~sh\nls\n~~~\n\nAssistant: Done.";
    assert_eq!(app.output.pop(), Some(clipboard::copy(range)));
}

#[test]
fn ctrl_c_copies_nothing_holding_the_message_being_written_and_every_other_message() {
    let (mut app, reply) = hidden_range();
    set_live(&mut app, Generate::Swipe(reply.id));
    ctrl(&mut app, 'c');
    assert!(app.output.is_empty(), "a range holding it");
    press(&mut app, &[KeyCode::Esc]);
    mark(&mut app, 1);
    ctrl(&mut app, 'c');
    assert!(app.output.is_empty(), "it alone");
    mark(&mut app, 0);
    ctrl(&mut app, 'c');
    assert_eq!(app.output.pop(), Some(clipboard::copy(RUN)));
}

fn deleting_greetings() -> App {
    let (mut app, _events) = start();
    chat_with_greetings(&mut app);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Delete]);
    app
}

#[test]
fn the_delete_key_asks_and_the_question_takes_no_paste_or_click_and_docks_nothing() {
    let mut app = deleting_greetings();
    asks_delete(&mut app, "Delete?", None);
    draw(&mut app, 80, 30);
    let (top, composer_y) = (shown_transcript(&app).top, app.layout.text_top());
    app.handle_input(Event::Paste("pasted".to_owned()));
    click(&mut app, 10, composer_y);
    assert_eq!((composer(&app), shown_transcript(&app).top, app.focus), ("", top, Focus::Transcript));
    assert_eq!((draw(&mut app, 80, 30), app.layout.prompt).1, 0);
}

#[test]
fn esc_closes_the_delete_question() {
    let mut app = deleting_greetings();
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.confirmation().is_none() && app.focus == Focus::Transcript);
}

#[test]
fn the_delete_key_asks_nothing_while_a_reply_generates() {
    let mut app = deleting_greetings();
    press(&mut app, &[KeyCode::Esc]);
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Delete]);
    assert!(app.confirmation().is_none());
}

#[test]
fn a_deleted_turn_goes_with_every_swipe() {
    let mut app = deleting_greetings();
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    settle(&mut app);
    assert!(app.confirmation().is_none() && transcript(&app).is_empty());
}

#[test]
fn another_chat_closes_the_delete_question() {
    let mut app = deleting_greetings();
    app.perform(Action::CreateChat);
    assert!(app.confirmation().is_none());
}

fn order(app: &App) -> String {
    transcript(app).iter().map(|said| said.replace("message ", "")).collect()
}

fn four_marked() -> (App, Vec<Uuid>) {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 4);
    let originals = shown_chat(&app).turns.iter().map(|turn| turn.id).collect();
    mark(&mut app, 0);
    (app, originals)
}

#[test]
fn minus_on_the_first_message_moves_nothing() {
    let (mut app, _) = four_marked();
    press(&mut app, &[KeyCode::Char('-')]);
    assert!(app.pending.is_empty());
}

#[test]
fn plus_moves_the_marked_message_down_once_its_answer_lands_the_mark_along() {
    let (mut app, originals) = four_marked();
    press(&mut app, &[KeyCode::Char('+')]);
    assert_eq!(order(&app), "0123", "busy until the answer lands");
    press(&mut app, &[KeyCode::Char('+')]);
    settle(&mut app);
    assert_eq!((order(&app), shown_chat(&app).marked()), ("1023".to_owned(), Some(1)));
    let shared: Vec<bool> = shown_chat(&app).turns.iter().map(|turn| originals.contains(&turn.id)).collect();
    assert_eq!(shared, [false, false, true, true], "the moved pair copied, the rest shared");
}

fn moved_range() -> App {
    let (mut app, _) = four_marked();
    press(&mut app, &[KeyCode::Char('+')]);
    settle(&mut app);
    draw(&mut app, 80, 24);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Char('+')]);
    settle(&mut app);
    app
}

#[test]
fn plus_moves_a_range_keeping_it_and_nothing_moves_below_the_last() {
    let mut app = moved_range();
    assert_eq!((order(&app), shown_chat(&app).selection()), ("1302".to_owned(), Some((2, 3))));
    press(&mut app, &[KeyCode::Char('+')]);
    assert!(app.pending.is_empty());
}

#[test]
fn minus_moves_a_range_back_up() {
    let mut app = moved_range();
    press(&mut app, &[KeyCode::Char('-')]);
    settle(&mut app);
    assert_eq!((order(&app), shown_chat(&app).selection()), ("1023".to_owned(), Some((1, 2))));
}

#[test]
fn nothing_moves_while_a_reply_generates() {
    let (mut app, _) = four_marked();
    press(&mut app, &[KeyCode::Down]);
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Char('-')]);
    assert!(app.pending.is_empty());
}

fn hidden_turns(app: &App) -> Vec<bool> {
    shown_chat(app).turns.iter().map(|turn| turn.hidden).collect()
}

fn first_hidden() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 3);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('h')]);
    app
}

#[test]
fn h_hides_the_marked_message_tagging_it_in_the_warning_color_and_dimming_its_text_alone() {
    let mut app = first_hidden();
    assert_eq!(hidden_turns(&app), [true, false, false]);
    let emptied = Arc::make_mut(&mut shown_chat_mut(&mut app).turns[2].turn);
    (emptied.hidden, emptied.active_message) = (true, None);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "· hidden");
    let line = row(&buffer, y);
    let colors = (fg_at(&buffer, column_of(&line, "hidden"), y), fg_at(&buffer, column_of(&line, "· hidden"), y));
    let texts = ["message 0", "message 1", "(no message)"].map(|text| fg_at(&buffer, 3, row_of(&buffer, text)));
    assert_eq!((colors, texts), ((P.warning, P.muted), [dim(P.text, P.text), P.text, dim(P.muted, P.text)]));
}

#[test]
fn h_on_a_range_unhides_it_whole_while_any_is_hidden_and_hides_it_whole_while_none_is() {
    let mut app = first_hidden();
    draw(&mut app, 80, 24);
    chord(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Char('h')]);
    assert_eq!(hidden_turns(&app), [false; 3]);
    assert_hides(&mut app, "· hidden");
    press(&mut app, &[KeyCode::Char('h')]);
    assert_eq!(hidden_turns(&app), [true, true, false]);
}

#[test]
fn h_hides_nothing_while_a_reply_generates() {
    let mut app = first_hidden();
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Char('h')]);
    assert_eq!(hidden_turns(&app), [true, false, false]);
}

#[test]
fn i_opens_the_itemization_of_one_generated_message_even_while_a_reply_generates() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), Model("Answer.", "")]);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Char('i')]);
    assert!(app.boxes.is_empty(), "nothing on a range of two");
    press(&mut app, &[KeyCode::Esc]);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('i')]);
    assert!(app.boxes.is_empty(), "nothing on a typed message");
    mark(&mut app, 1);
    let reply = turn_id(&app, "Answer.");
    set_live(&mut app, Generate::Swipe(reply));
    press(&mut app, &[KeyCode::Char('i')]);
    assert!(matches!(app.boxes.last(), Some(Surface::Itemization(_))), "on the reply being written");
}

#[test]
fn e_does_nothing_on_a_range_of_two_or_while_a_reply_generates() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), User("second")]);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Char('e')]);
    assert!(shown_chat(&app).edit.is_none(), "nothing on a range of two");
    press(&mut app, &[KeyCode::Esc]);
    set_live(&mut app, Generate::Send(String::new()));
    press(&mut app, &[KeyCode::Char('e')]);
    assert!(shown_chat(&app).edit.is_none(), "nothing while a reply generates");
}

#[test]
fn a_message_popup_opens_under_its_header_in_the_shadow() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[Model("Answer.", "")]);
    to_transcript(&mut app);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Delete]);
    let buffer = draw(&mut app, 80, 24);
    let header = row_of(&buffer, "#1 ");
    assert_eq!((buffer[(3, header + 1)].bg, buffer[(5, header + 3)].bg), (P.shadow, P.accent));
}

fn thirty_marked() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    to_transcript(&mut app);
    app
}

#[test]
fn a_message_popup_near_the_bottom_flips_above_and_draws_nothing_past_the_transcript() {
    let mut app = thirty_marked();
    let closed = draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Delete]);
    let buffer = draw(&mut app, 80, 24);
    let header = row_of(&buffer, "User · #30");
    let edges = (buffer[(3, header - 5)].bg, buffer[(3, header - 1)].bg, row(&buffer, header));
    assert_eq!(edges, (P.shadow, P.shadow, row(&closed, header)));
    let below = usize::from(app.layout.transcript);
    assert_eq!(rows(&buffer)[below..], rows(&closed)[below..]);
}

fn header_scrolled_off() -> App {
    let mut app = thirty_marked();
    draw(&mut app, 80, 24);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Down]);
    let (session, look, visible) = app.session().expect("a chat is shown");
    let blocks = &session.transcript.blocks;
    let start = blocks.start(session.chat.block_at(blocks, 1).unwrap());
    session.place_window(start + 1, &look, visible);
    press(&mut app, &[KeyCode::Delete]);
    app
}

#[test]
fn a_message_popup_opens_on_the_first_visible_row_with_its_header_scrolled_off_and_the_wheel_does_nothing() {
    let mut app = header_scrolled_off();
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 0), buffer[(3, 1)].bg), ("┃  message 1".to_owned(), P.shadow));
    let top = shown_transcript(&app).top;
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    assert_eq!(shown_transcript(&app).top, top);
}

#[test]
fn a_message_popup_scrolls_the_window_to_the_mark() {
    let mut app = header_scrolled_off();
    press(&mut app, &[KeyCode::Esc]);
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    press(&mut app, &[KeyCode::Delete]);
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 0).contains("User · #2") && buffer[(3, 1)].bg == P.shadow);
}

#[test]
fn a_transcript_key_held_with_super_does_nothing() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), Model("Answer.", "")]);
    mark(&mut app, 0);
    chord(&mut app, KeyCode::Char('e'), KeyModifiers::SUPER);
    assert!(shown_chat(&app).edit.is_none(), "super+e opens no edit");
}

fn editing_first() -> App {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("first"), Model("Answer.", "")]);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    type_text(&mut app, " edited");
    app
}

#[test]
fn an_edit_in_the_card_swallows_tab_and_delete_and_saves_nothing_while_typed() {
    let mut app = editing_first();
    assert_shows(&mut app, "┃  editing (enter: save, esc: cancel)");
    press(&mut app, &[KeyCode::Tab, KeyCode::Delete]);
    assert!(app.confirmation().is_none());
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "line");
    assert_shows(&mut app, "┃  line");
    assert_eq!(transcript(&app), ["first", "Answer."]);
}

fn edited_first() -> App {
    let mut app = editing_first();
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "line");
    press(&mut app, &[KeyCode::Enter]);
    app
}

#[test]
fn enter_saves_the_edit_patching_the_transcript_and_marking_the_header_edited() {
    let mut app = edited_first();
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "editing (enter");
    assert_eq!(transcript(&app), ["first edited\nline", "Answer."]);
    app.ui.show_message_timestamps = false;
    assert!(header(&app).ends_with(" · edited"), "timestamps hidden too");
}

#[test]
fn the_edit_field_wraps_at_the_page_width() {
    let mut app = edited_first();
    press(&mut app, &[KeyCode::Char('e')]);
    replace(&mut app, "The quick brown fox jumps over the lazy dog");
    let buffer = draw(&mut app, 40, 24);
    let y = row_of(&buffer, "The quick");
    let rows: Vec<String> = (y..y + 3).map(|y| row(&buffer, y)).collect();
    assert_eq!(rows, ["┃  The quick brown fox jumps over the", "┃  lazy dog", "┃  editing (enter: save, esc: cancel)"]);
}

#[test]
fn esc_puts_the_edited_text_back() {
    let mut app = edited_first();
    press(&mut app, &[KeyCode::Char('e')]);
    replace(&mut app, "The quick brown fox");
    press(&mut app, &[KeyCode::Esc]);
    assert!(shown_chat(&app).edit.is_none());
    assert_hides(&mut app, "quick brown");
    assert_eq!(transcript(&app)[0], "first edited\nline");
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
fn the_transcript_arrows_swipe_only_with_the_last_message_alone_marked() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("Hi."), Model("Hello.", "")]);
    mark(&mut app, 0);
    assert_shows(&mut app, "‹ 1/1 ›");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(failure(&mut app), None, "an earlier message marked");
    let chat = shown_chat_mut(&mut app);
    (chat.anchor, chat.mark) = (Some(0), Some(1));
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(failure(&mut app), None, "a range that ends at the last message");
    shown_chat_mut(&mut app).anchor = Some(1);
    press(&mut app, &[KeyCode::Right]);
    assert_refused(&mut app, "a range of the last message alone generates past its last swipe");
}

#[test]
fn the_arrows_and_the_counter_leave_a_message_sent_as_the_model() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("Hi.")]);
    command(&mut app, "/send from=model Hello.");
    assert_eq!(transcript(&app), ["Hi.", "Hello."]);
    assert_hides(&mut app, "‹");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(failure(&mut app), None, "the composer's arrows");
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(failure(&mut app), None, "the transcript's arrows");
}

fn five() -> App {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 5);
    app
}

#[test]
fn a_number_commands_usage_shows_above_the_composer_taking_a_row_from_the_transcript() {
    let mut app = five();
    command(&mut app, "/delete");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /delete <n,n-m>"));
    let buffer = draw(&mut app, 80, 24);
    let above = app.layout.composer_top() - 1;
    assert_eq!((row(&buffer, above), fg_at(&buffer, 3, above)), ("   usage: /delete <n,n-m>".to_owned(), P.error));
    assert_eq!(app.layout.transcript, 17);
}

#[test]
fn hide_and_unhide_take_a_number_list() {
    let mut app = five();
    command(&mut app, "/hide 4, 2 - 3,3");
    assert_eq!(hidden_turns(&app), [false, true, true, true, false]);
    command(&mut app, "/unhide 5-3");
    assert_eq!(hidden_turns(&app), [false, true, false, false, false]);
}

#[test]
fn a_malformed_or_missing_number_is_refused() {
    let mut app = five();
    command(&mut app, "/hide x");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /hide <n,n-m>"));
    command(&mut app, "/delete 2,6-4");
    assert_eq!(refused(&mut app).as_deref(), Some("no message #6; the chat has 5 messages"));
}

#[test]
fn the_number_commands_do_nothing_while_a_reply_generates_keeping_the_text() {
    let mut app = five();
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["/delete 1", "/hide 1", "/unhide 2"] {
        command(&mut app, text);
        assert_eq!((composer(&app).to_owned(), refused(&mut app)), (text.to_owned(), None), "{text}");
    }
    assert_eq!(hidden_turns(&app), [false; 5]);
}

#[test]
fn delete_takes_a_number_list() {
    let mut app = five();
    command(&mut app, "/delete 4-3,1");
    settle(&mut app);
    assert_eq!(transcript(&app), ["message 1", "message 4"]);
}

fn ruled() -> (App, Buffer, u16) {
    let (mut app, _events) = start();
    app.ui.show_message_timestamps = false;
    let id = app.runtime.create_chat(false);
    for n in 0..30 {
        add_user_turn(&app, &id, &format!("message {n}"));
    }
    let named = app.runtime.with_chat(&id, |chat| chat.path()[3].id).unwrap();
    let reply = add_model_turn(&app, &id, "Reply.", "").active().unwrap().id;
    let message = Candidate::new(CandidateKind::ChatMessage, Role::User, String::new());
    let kept = Candidate { parent_id: Some(named.to_string()), ..message };
    let plan = Plan { rejected: vec![EvictionRun::default()], ..Plan::new(vec![kept]) };
    let snapshot = synthetic_snapshot(plan);
    staging::populate(&app.runtime, &id, |chat| chat.keep_snapshot(reply, snapshot));
    app.runtime.flush();
    app.runtime.close_chat(&id).unwrap();
    open_chat(&mut app, &id);
    wait_until(&mut app, |app| shown_chat(app).context_marker(&app.ui) == Some(3) && !shown_chat(app).loading());
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Char('c')]);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "‐");
    (app, buffer, y)
}

#[test]
fn c_marks_the_message_under_the_history_rule_a_quarter_down_the_window() {
    let (app, buffer, y) = ruled();
    assert_eq!(shown_chat(&app).marked(), Some(3));
    let rule = format!("   {}", "‐".repeat(74));
    assert_eq!((y, row(&buffer, y), fg_at(&buffer, 3, y)), (4, rule, P.warning));
    assert_eq!(row(&buffer, y + 2), "┃  User · #4", "the marked message under it");
}

#[test]
fn the_history_rule_is_never_marked_nor_copied() {
    let (mut app, buffer, y) = ruled();
    assert_eq!((buffer[(0, y)].symbol(), buffer[(0, y + 2)].symbol()), (" ", "┃"));
    assert_eq!(drag_copy(&mut app, (2, y), (20, y + 3)), "message 3");
}

#[test]
fn with_the_marker_off_c_does_nothing_and_no_rule_is_drawn() {
    let (mut app, ..) = ruled();
    app.ui.show_context_marker = false;
    mark(&mut app, 10);
    press(&mut app, &[KeyCode::Char('c')]);
    assert_eq!(shown_chat(&app).marked(), Some(10));
    assert_hides(&mut app, "‐");
}

#[test]
fn stopping_a_generation_returns_before_the_backend_answers_its_abort() {
    let (mut app, _events) = start();
    let gate = Gate::default();
    let held = gate.clone();
    let requests = routes().route(KOBOLDCPP, move |path, body| match path {
        "/api/extra/generate/stream" | "/api/extra/abort" => http::Answer::Held(Vec::new(), held.clone()),
        _ => koboldcpp_backend(path, body).into(),
    });
    new_chat(&mut app);
    connect(&mut app);
    app.perform(Action::Generate(Generate::Send("Hi".to_owned())));
    while requests.arrived().path != "/api/extra/generate/stream" {}
    to_transcript(&mut app);
    ctrl(&mut app, 'q');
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
fn a_drag_past_the_transcripts_last_row_stays_on_its_drawn_rows() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 24);
    let rows = app.layout.transcript;
    hold(&mut app, (4, 0), (10, rows + 1));
    let ((_, head), transcript) = (shown_session(&app).selection_bounds().unwrap(), shown_transcript(&app));
    assert!(transcript.blocks.start(head.0) + head.1 < transcript.top + usize::from(rows));
}

#[test]
fn the_history_keeps_a_sent_text_trimmed_and_reads_each_entry_s_age() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    command(&mut app, "  /inspect  ");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "/inspect", "trimmed before it is kept");
    let age = |seconds: i64| super::completion::entry_age(ago(&app, seconds), app.wall_now());
    assert_eq!(
        [age(0), age(9), age(10), age(59), age(60), age(3599), age(3600), age(86_399), age(86_400), age(365 * 86_400)],
        ["now", "now", "10s", "59s", "1m", "59m", "1h", "23h", "1d", "1y"]
    );
}

fn reported_0644(app: &App) -> bool {
    matches!(&app.notice, Some(Report::Failure(text)) if text.contains("permissions 0644"))
}

fn logged_0644(mark: usize) -> usize {
    logfile::errors_since(mark, "permissions 0644").len()
}

struct Failing {
    app: App,
    parked: String,
    other: String,
}

fn refreshed(app: &mut App, parked: &str) {
    app.handle_event(StreamEvent::Refreshed { chat_id: parked.to_owned() });
}

fn parked_failing() -> (Failing, usize) {
    let (mut app, _events) = start();
    let parked = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    let other = new_chat(&mut app);
    auth_at_mode(0o644);
    let mark = logfile::mark();
    refreshed(&mut app, &parked);
    refreshed(&mut app, &parked);
    (Failing { app, parked, other }, mark)
}

#[test]
fn a_parked_chats_settings_failure_is_logged_once_and_not_shown() {
    let (Failing { app, .. }, mark) = parked_failing();
    assert_eq!((app.notice.is_none(), logged_0644(mark)), (true, 1));
}

#[test]
fn a_parked_chats_settings_failure_is_reported_once_it_is_shown_without_logging_it_again() {
    let (Failing { mut app, parked, .. }, mark) = parked_failing();
    open_chat(&mut app, &parked);
    assert!(reported_0644(&app), "{:?}", app.notice);
    assert_eq!(logged_0644(mark), 1);
}

#[test]
fn a_parked_chats_unchanged_failure_is_not_logged_again() {
    let (Failing { mut app, parked, other }, _) = parked_failing();
    open_chat(&mut app, &parked);
    open_chat(&mut app, &other);
    let mark = logfile::mark();
    refreshed(&mut app, &parked);
    assert_eq!(logged_0644(mark), 0);
}

#[test]
fn a_parked_chats_failure_that_changed_and_came_back_is_reported_again() {
    let (Failing { mut app, parked, other }, _) = parked_failing();
    open_chat(&mut app, &parked);
    open_chat(&mut app, &other);
    for mode in [0o640, 0o644] {
        auth_at_mode(mode);
        refreshed(&mut app, &parked);
    }
    app.set_notice(None);
    open_chat(&mut app, &parked);
    assert!(reported_0644(&app), "{:?}", app.notice);
}

#[test]
fn a_parked_chats_failure_is_logged_again_after_a_read_succeeded_while_shown() {
    let (Failing { mut app, parked, other }, _) = parked_failing();
    open_chat(&mut app, &parked);
    auth_at_mode(0o600);
    app.refresh();
    open_chat(&mut app, &other);
    auth_at_mode(0o644);
    let mark = logfile::mark();
    refreshed(&mut app, &parked);
    assert_eq!(logged_0644(mark), 1);
}

#[test]
fn a_refresh_failure_reported_again_after_an_undrawn_replacement_is_logged_once() {
    let (mut app, _events) = start();
    on_openrouter_defaults(&app);
    app.perform(Action::OpenSettings);
    auth_at_mode(0o644);
    let mark = logfile::mark();
    app.refresh();
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    app.refresh();
    assert!(reported_0644(&app), "reported again once replaced before a draw: {:?}", app.notice);
    assert_eq!(logged_0644(mark), 1, "but logged once");
}

fn mode(report: &Report) -> String {
    match report {
        Report::Failure(text) => text.split("permissions ").nth(1).map_or(text.clone(), |rest| rest[..4].to_owned()),
        Report::Notice(text) => panic!("a notice, {text:?}"),
    }
}

fn taken(app: &mut App) -> Option<String> {
    app.notice.take().as_ref().map(mode)
}

fn renamed(app: &mut App) {
    app.perform(Action::RenameChat("Renamed".to_owned()));
}

fn two_failing() -> (App, String, String) {
    let (mut app, _events) = start();
    let first = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    let second = new_chat(&mut app);
    on_openrouter(&mut app, "m");
    auth_at_mode(0o644);
    renamed(&mut app);
    (app, first, second)
}

#[test]
fn a_settings_failure_is_reported_once_and_a_repeat_dropped() {
    let (mut app, ..) = two_failing();
    assert_eq!(taken(&mut app).as_deref(), Some("0644"));
    renamed(&mut app);
    assert_eq!(taken(&mut app), None);
}

#[test]
fn each_chat_reports_a_settings_failure_once_however_often_it_is_shown() {
    let (mut app, first, second) = two_failing();
    taken(&mut app);
    open_chat(&mut app, &first);
    assert_eq!(taken(&mut app).as_deref(), Some("0644"));
    open_chat(&mut app, &second);
    open_chat(&mut app, &first);
    assert_eq!(taken(&mut app), None);
}

#[test]
fn a_new_settings_failure_message_or_one_after_a_read_succeeded_is_reported() {
    let (mut app, ..) = two_failing();
    auth_at_mode(0o640);
    renamed(&mut app);
    assert_eq!(taken(&mut app).as_deref(), Some("0640"), "a new message");
    auth_at_mode(0o600);
    renamed(&mut app);
    auth_at_mode(0o640);
    renamed(&mut app);
    assert_eq!(taken(&mut app).as_deref(), Some("0640"), "a read that succeeded between");
}

fn notice_mode(app: &App) -> Option<String> {
    app.notice.as_ref().map(mode)
}

#[test]
fn a_settings_failure_over_a_box_once_drawn_is_not_reported_again_when_it_closes() {
    let (mut app, ..) = two_failing();
    app.perform(Action::OpenLibrary);
    auth_at_mode(0o604);
    renamed(&mut app);
    assert_eq!(notice_mode(&app).as_deref(), Some("0604"));
    draw(&mut app, 80, 24);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && app.notice.is_none());
}

#[test]
fn a_settings_failure_replaced_before_a_draw_shows_on_the_next_refresh() {
    let (mut app, ..) = two_failing();
    app.perform(Action::OpenLibrary);
    auth_at_mode(0o606);
    app.perform(Action::Fail(Failure::refusal("Not now.")));
    assert_eq!(notice_mode(&app).as_deref(), Some("Not now."));
    draw(&mut app, 80, 24);
    app.refresh();
    assert_eq!(notice_mode(&app).as_deref(), Some("0606"));
}

#[test]
fn a_settings_failure_a_refresh_or_rescan_finds_under_a_box_is_the_chats_own_and_outlasts_its_keys() {
    let (mut app, _, shown) = two_failing();
    app.open_picker();
    for (at, event) in [(0o640, StreamEvent::Refreshed { chat_id: shown }), (0o604, StreamEvent::Rescanned)] {
        auth_at_mode(at);
        app.handle_event(event);
        press(&mut app, &[KeyCode::Down]);
        assert_eq!((notice_mode(&app), app.aside().is_some()), (Some(format!("{at:04o}")), true), "on the notice line");
    }
}

#[test]
fn with_no_chat_shown_a_settings_failure_is_reported_once_remembered_by_the_app() {
    let (mut app, _events) = start();
    on_openrouter_defaults(&app);
    app.perform(Action::OpenSettings);
    auth_at_mode(0o644);
    app.refresh();
    assert_eq!(taken(&mut app).as_deref(), Some("0644"));
    app.refresh();
    assert_eq!(app.notice, None);
}

#[test]
fn up_recalls_a_command_that_ran_and_no_refused_held_or_cancelled_send_nor_a_quit_that_asked() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    for text in ["Hi", "/delte 3", "/inspect", "Hi"] {
        command(&mut app, text);
    }
    press(&mut app, &[KeyCode::Esc]);
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["Hi", "/quit"] {
        command(&mut app, text);
    }
    press(&mut app, &[KeyCode::Char('n'), KeyCode::Up, KeyCode::Up]);
    assert_eq!(app.recall, Some((0, "/inspect".to_owned())), "the one entry");
}

fn sent_three() -> App {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    app.runtime.with_chat(&id, |chat| ["first", "second\nline", "third"].map(|text| chat.keep_input(text, 3))).unwrap();
    app
}

#[test]
fn up_and_down_walk_the_history_whole_entries_and_past_the_newest_empty_the_composer() {
    let mut app = sent_three();
    for (keys, text, why) in [
        (&[KeyCode::Up][..], "third", "up recalls the newest"),
        (&[KeyCode::Up, KeyCode::Up, KeyCode::Up], "first", "an entry recalled whole; the oldest takes the press"),
        (&[KeyCode::Down, KeyCode::Down], "third", "down walks back"),
        (&[KeyCode::Down, KeyCode::Down], "", "past the newest empties the composer, and stays empty"),
    ] {
        press(&mut app, keys);
        assert_eq!(composer(&app), text, "{why}");
    }
    assert_eq!(app.recall, None, "once emptied, the walk ended");
}

#[test]
fn a_recall_is_one_undo_step() {
    let mut app = sent_three();
    press(&mut app, &[KeyCode::Up]);
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "");
}

#[test]
fn an_edit_ends_the_walk() {
    let mut app = sent_three();
    press(&mut app, &[KeyCode::Up]);
    type_text(&mut app, "!");
    press(&mut app, &[KeyCode::Up]);
    assert!(composer(&app) == "third!" && app.recall.is_none());
}

#[test]
fn a_send_ends_the_walk_and_leads_it() {
    let mut app = sent_three();
    routes().route(KOBOLDCPP, koboldcpp_backend);
    connect(&mut app);
    press(&mut app, &[KeyCode::Up]);
    command(&mut app, "fourth");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "fourth");
}

#[test]
fn up_walks_the_history_only_with_the_composer_focused() {
    let mut app = sent_three();
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "");
}

#[test]
fn each_chat_recalls_only_what_was_sent_while_it_showed() {
    let (mut app, _events) = start();
    command(&mut app, "/tree");
    let first = new_chat(&mut app);
    command(&mut app, "/inspect");
    new_chat(&mut app);
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "", "nothing was sent while this chat showed");
    open_chat(&mut app, &first);
    alt(&mut app, 'h');
    assert_eq!(dock_values(&mut app), ["/new", "/inspect"], "and nothing sent with no chat shown");
}

#[test]
fn alt_h_opens_no_dock_with_no_entry() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    alt(&mut app, 'h');
    assert!(app.dock.is_none());
}

fn inputs() -> App {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let inputs = [("just now", 2), ("minutes", 180), ("two\nlines", 3 * 86_400)]
        .map(|(text, seconds)| Input { text: text.to_owned(), at: Timestamp::from_jiff(ago(&app, seconds)).unwrap() });
    app.runtime.with_chat(&id, |chat| chat.inputs = inputs.to_vec()).unwrap();
    app
}

#[test]
fn alt_h_opens_the_history_dock_only_with_the_composer_focused() {
    let mut app = inputs();
    to_transcript(&mut app);
    alt(&mut app, 'h');
    assert!(app.dock.is_none());
}

fn history_dock() -> App {
    let mut app = inputs();
    alt(&mut app, 'h');
    app
}

#[test]
fn the_history_dock_lists_the_shown_chats_inputs_newest_first_each_on_one_line_with_its_age() {
    let rows = [
        "  »just now                                                               now",
        "   minutes                                                                 3m",
        "   two lines                                                               3d",
    ];
    assert_eq!(dock_rows(&mut history_dock()), rows);
}

fn narrowed_history() -> App {
    let mut app = history_dock();
    type_text(&mut app, "ES");
    app
}

#[test]
fn the_history_dock_narrows_by_a_substring_in_any_case() {
    let mut app = narrowed_history();
    assert_eq!(dock_values(&mut app), ["minutes", "two\nlines"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Down]);
    assert_eq!(app.dock.as_ref().unwrap().cursor, 1);
}

#[test]
fn enter_puts_the_history_entry_in_the_composer_in_one_step() {
    let mut app = narrowed_history();
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(composer(&app) == "two\nlines" && app.dock.is_none());
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "ES");
}

#[test]
fn tab_takes_the_history_row_and_keeps_the_dock_until_esc() {
    let mut app = narrowed_history();
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((composer(&app).to_owned(), dock_values(&mut app)), ("minutes".to_owned(), vec!["minutes".to_owned()]));
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.dock.is_none() && composer(&app) == "minutes");
}

#[test]
fn alt_h_opens_no_dock_when_no_entry_holds_the_text() {
    let mut app = inputs();
    replace(&mut app, "zzz");
    alt(&mut app, 'h');
    assert!(app.dock.is_none());
}

#[test]
fn the_card_header_follows_its_switches_and_its_token_figures() {
    let (mut app, _events) = start();
    let figures = Figures {
        content_tokens: Some(12),
        completion_tokens: 20,
        reasoning_tokens: 3,
        generation_duration: 1.75,
        received: None,
    };
    figured_chat(&mut app, figures);
    let (name, time) = participant_and_time(&app);
    for (flip, expected, why) in [
        (
            None,
            format!("{name} · #1 · {time} · koboldcpp · m"),
            "the defaults: indices and timestamps on, the count and the duration off",
        ),
        (Some("count"), format!("{name} · #1 · {time} · koboldcpp · m · 15t"), "the token count"),
        (Some("duration"), format!("{name} · #1 · {time} · koboldcpp · m · 15t · 1.75s"), "the duration"),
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
    model.timing.generation_duration = -1.0;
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

fn toggle_timing(app: &mut App, at: usize) {
    mark(app, at);
    press(app, &[KeyCode::Char('t')]);
}

fn timings(app: &App) -> Vec<String> {
    card_rows(app).into_iter().filter_map(|row| Some(row.split_once("Generation time: ")?.1.to_owned())).collect()
}

fn timed(figures: Figures) -> App {
    let (mut app, _events) = start();
    figured_chat(&mut app, figures);
    app
}

const FULL: Figures = Figures {
    content_tokens: Some(12),
    completion_tokens: 20,
    reasoning_tokens: 3,
    generation_duration: 1.75,
    received: Some(0.75),
};

const SPARSE: Figures = Figures {
    content_tokens: Some(12),
    completion_tokens: 0,
    reasoning_tokens: 0,
    generation_duration: 0.5,
    received: None,
};

#[test]
fn t_draws_the_timing_lines_under_the_marked_messages_header_and_t_again_hides_them() {
    let mut app = timed(FULL);
    assert_eq!(card_rows(&app)[1], "Answer.", "hidden by default");
    toggle_timing(&mut app, 0);
    let queued_at = super::format::timestamp(Some(queued()));
    let model = shown_chat(&app).turns[0].active().and_then(|message| message.reply.as_deref()).unwrap();
    let received_at = super::format::timestamp(model.timing.reply_received_time);
    let lines = [
        format!("Generation queued: {queued_at}"),
        format!("Reply received: {received_at}"),
        "Time to first token: 0.75s".to_owned(),
        "Generation time: 1.75s".to_owned(),
        "Token rate: 13.1 t/s".to_owned(),
        "Answer.".to_owned(),
    ];
    assert_eq!(card_rows(&app)[1..7], lines, "the rate the completion and reasoning tokens over the generation time");
    toggle_timing(&mut app, 0);
    assert_eq!(card_rows(&app)[1], "Answer.");
}

#[test]
fn sparse_timing_reads_unknown_and_zero_and_drops_the_rate() {
    let mut app = timed(SPARSE);
    toggle_timing(&mut app, 0);
    let queued_at = super::format::timestamp(Some(queued()));
    let lines = [
        format!("Generation queued: {queued_at}"),
        "Reply received: unknown".to_owned(),
        "Time to first token: 0s".to_owned(),
        "Generation time: 0.50s".to_owned(),
        "Answer.".to_owned(),
    ];
    assert_eq!(card_rows(&app)[1..6], lines);
}

#[test]
fn a_reply_received_before_its_queueing_reads_zero_to_first_token() {
    let mut app = timed(Figures { received: Some(-2.0), ..SPARSE });
    toggle_timing(&mut app, 0);
    assert_eq!(card_rows(&app)[3], "Time to first token: 0s");
}

#[test]
fn t_on_a_reply_with_no_duration_does_nothing_silently() {
    let mut app = timed(Figures::default());
    let revised = shown_chat(&app).revised();
    toggle_timing(&mut app, 0);
    assert_eq!((shown_chat(&app).revised(), failure(&mut app)), (revised, None));
}

#[test]
fn each_alternate_keeps_its_timing_choice_and_a_new_swipe_streams_and_finishes_with_it_hidden() {
    use ashyo::runtime::Direction::{Left, Right};
    let (mut app, _events) = start();
    let id = figured_chat(&mut app, Figures { completion_tokens: 20, generation_duration: 1.5, ..Figures::default() });
    toggle_timing(&mut app, 0);
    let turn = shown_chat(&app).turns[0].id;
    set_live(&mut app, Generate::Swipe(turn));
    app.handle_event(delta(&id, "Again."));
    (app.ui.show_message_token_count, app.ui.show_message_duration) = (true, true);
    let rows = card_rows(&app);
    let figured = rows.iter().filter(|row| row.contains("Generation") || row.contains(" · 20t")).count();
    assert_eq!(
        (figured, rows[0].ends_with(" · m · 0.50s")),
        (0, true),
        "the swipe streams with its own live generation time and no figure of the alternate it replaces: {rows:#?}"
    );
    let swiped = app.runtime.with_chat(&id, |chat| {
        let mut message = model_message(chat, "Again.");
        message.reply_mut().timing.generation_duration = 2.0;
        chat.append_message(turn, message)
    });
    swiped.unwrap().unwrap();
    app.handle_event(turn_event!(Stopped, &id, tail_view(&app, &id)));
    assert!(timings(&app).is_empty(), "finished, the new alternate hides its timing");
    cycle(&mut app, 0, Left);
    assert_eq!(timings(&app), ["1.50s"], "the earlier alternate shows its timing again");
    cycle(&mut app, 0, Right);
    assert!(timings(&app).is_empty(), "and the new one still hides its own");
}

#[test]
fn a_system_message_shows_its_name_and_tree_role_in_the_text_colour() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("Hello."), System("The storm passes.")]);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "System · #2");
    let x = column_of(&row(&buffer, y), "System");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].modifier.contains(Modifier::BOLD)), (P.text, true));
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1[2], "»  system: The storm passes.");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(tree_colors(&mut app)[2], (P.text, false), "its role color off the highlight");
}

#[test]
fn the_send_command_takes_text() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[]);
    command(&mut app, "/send");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /send [from=user|model|system] <text>"));
}

#[test]
fn the_send_command_adds_a_message_under_its_role_its_argument_spanning_lines() {
    use ashyo::chat::Role;
    let (mut app, _events) = start();
    chat_of(&mut app, &[]);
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
    assert_eq!(added, [(Role::User, "Hello."), (Role::Assistant, "Hi."), (Role::System, "Night\nfalls.")]);
}

#[test]
fn the_send_command_adds_nothing_while_a_reply_generates_keeping_the_text() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[]);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/send More.");
    assert_eq!(refused(&mut app), None);
    assert_eq!((composer(&app), shown_chat(&app).turns.len()), ("/send More.", 0));
}

#[test]
fn a_replys_timing_reasoning_body_and_swipe_counter_start_at_the_pages_edge_the_reasoning_two_further() {
    let (mut app, _events) = start();
    app.ui.verbose = true;
    chat_of(&mut app, &[Model("Here's a story.", "Hmm.")]);
    said(&mut shown_chat_mut(&mut app).turns[0]).reply_mut().timing.generation_duration = 1.5;
    toggle_timing(&mut app, 0);
    let lines: Vec<(usize, String)> = (card_rows(&app)[1..12].iter())
        .map(|line| {
            let text = line.trim_start();
            (line.len() - text.len(), text.split(' ').next().unwrap().to_owned())
        })
        .collect();
    let at = |column: usize, word: &str| (column, word.to_owned());
    let expected = [
        at(0, "Generation"),
        at(0, "Reply"),
        at(0, "Time"),
        at(0, "Generation"),
        at(0, ""),
        at(0, "▼"),
        at(2, "Hmm."),
        at(0, ""),
        at(0, "Here's"),
        at(0, ""),
        at(0, "‹"),
    ];
    assert_eq!(lines, expected);
}

fn thought_chat(app: &mut App) -> String {
    chat_of(
        app,
        &[Model("Answer 1.", "Thought 1."), Model("Answer 2.", "Thought 2."), Model("Answer 3.", "Thought 3.")],
    )
}

#[test]
fn ctrl_o_flips_verbose_mode_from_either_pane_and_saves_it() {
    let (mut app, _events) = start();
    thought_chat(&mut app);
    let flipped = |app: &App| {
        let open = card_rows(app).iter().filter(|row| row.starts_with("  Thought ")).count();
        (open, app.flashed().map(str::to_owned), app.runtime.config().ui.verbose)
    };
    ctrl(&mut app, 'o');
    assert_eq!(flipped(&app), (3, Some("verbose on".to_owned()), true), "from the composer");
    to_transcript(&mut app);
    ctrl(&mut app, 'o');
    assert_eq!(flipped(&app), (0, Some("verbose off".to_owned()), false), "and from the transcript");
}

#[test]
fn a_replys_reasoning_line_reads_thought_without_its_time_and_space_folds_nothing() {
    let (mut app, _events) = start();
    thought_chat(&mut app);
    said(&mut shown_chat_mut(&mut app).turns[0]).reply_mut().timing.generation_duration = 12.0;
    mark(&mut app, 0);
    let (revised, rows) = (shown_chat(&app).revised(), card_rows(&app));
    assert_eq!(rows.iter().filter(|row| *row == "▶ Thought").count(), 3, "{rows:#?}");
    press(&mut app, &[KeyCode::Char(' ')]);
    assert_eq!((shown_chat(&app).revised(), card_rows(&app)), (revised, rows), "Space folds nothing");
}

#[test]
fn the_reasoning_line_reads_thinking_while_reasoning_streams_with_no_reply_text() {
    let (mut app, _events) = start();
    let id = thought_chat(&mut app);
    let swiped = shown_chat(&app).turns[2].id;
    set_live(&mut app, Generate::Swipe(swiped));
    let mut thought = delta(&id, "");
    if let StreamEvent::Delta { reasoning, .. } = &mut thought {
        *reasoning = "Live thought.".to_owned();
    }
    app.handle_event(thought);
    let lines = |app: &App| card_rows(app).into_iter().filter(|row| row.starts_with("▶ ")).collect::<Vec<_>>();
    assert_eq!(lines(&app), ["▶ Thought", "▶ Thought", "▶ Thinking…"], "reasoning alone so far");
    app.handle_event(delta(&id, "Answer."));
    assert_eq!(lines(&app), ["▶ Thought"; 3], "and once the reply text arrives");
}

#[test]
fn a_reply_ends_on_its_upright_thought_line_unless_text_or_an_edit_field_follows_a_blank_row() {
    let (mut app, _events) = start();
    app.ui.show_message_timestamps = false;
    chat_of(&mut app, &[Model("", "Hmm."), User("Next.")]);
    let around = |app: &App| {
        let (chat, look, rows) = (shown_chat(app), app.look(), card_rows(app));
        let blocks = chat.blocks(&look);
        let at = rows.iter().position(|row| row.ends_with("▶ Thought")).unwrap();
        let laid = (0..blocks.len()).map(|at| blocks.height(at)).sum::<usize>();
        (rows[at - 1..at + 3].join("|"), all_rows(app)[at].line.style, laid == rows.len())
    };
    assert_eq!(around(&app), ("|▶ Thought||User · #2".to_owned(), Style::new().fg(P.muted), true), "no text");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    assert_eq!(around(&app), ("|▶ Thought|| ".to_owned(), Style::new().fg(P.muted), true), "an edit field");
}

#[test]
fn timing_lines_follow_the_copy_a_move_or_a_change_makes() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for seconds in [1.0, 2.0, 3.0] {
        add_figured_turn(&app, &id, Figures { generation_duration: seconds, ..Figures::default() });
    }
    open_chat(&mut app, &id);
    toggle_timing(&mut app, 1);
    let moved = shown_chat(&app).turns[1].id;
    app.perform(Action::MoveTurns(vec![moved], 0));
    settle(&mut app);
    assert_eq!((timings(&app), shown_chat(&app).place(moved)), (vec!["2.00s".to_owned()], None), "on a move's copy");
    let shared = shown_chat(&app).turns[2].id;
    toggle_timing(&mut app, 2);
    press(&mut app, &[KeyCode::Char('h')]);
    let both = vec!["2.00s".to_owned(), "3.00s".to_owned()];
    assert_eq!((timings(&app), shown_chat(&app).place(shared)), (both, None), "and on a change's copy");
}

fn cycle(app: &mut App, at: usize, direction: ashyo::runtime::Direction) {
    let turn = shown_chat(app).turns[at].id;
    app.perform(Action::CycleTurn(turn, direction));
    settle(app);
}

#[test]
fn timing_lines_stay_on_an_unshown_alternate_through_a_moves_copy() {
    use ashyo::runtime::Direction::{Left, Right};
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "first");
    let timed = |chat: &ashyo::chat::Chat, seconds| {
        let mut message = model_message(chat, "Answer.");
        message.reply_mut().timing.generation_duration = seconds;
        message
    };
    let reply = add_turn(&app, &id, |chat| timed(chat, 1.0)).id;
    app.runtime.with_chat(&id, |chat| chat.append_message(reply, timed(chat, 2.0))).unwrap().unwrap();
    open_chat(&mut app, &id);
    toggle_timing(&mut app, 1);
    cycle(&mut app, 1, Left);
    app.perform(Action::MoveTurns(vec![reply], 0));
    settle(&mut app);
    cycle(&mut app, 0, Right);
    assert_eq!(timings(&app), ["2.00s"], "the alternate the copy did not show keeps its timing lines");
}

#[test]
fn a_selection_holds_its_text_as_heights_above_settle() {
    let (mut app, _events) = start();
    fenced_chat(&mut app, 100);
    let buffer = draw(&mut app, 80, 24);
    let mut y = row_of(&buffer, "Turn 99 opens");
    hold(&mut app, (3, y), (15, y));
    for _ in 0..3 {
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.scroll(-1, &look, visible);
        let buffer = draw(&mut app, 80, 24);
        y = row_of(&buffer, "Turn 99 opens");
        assert!(buffer[(3, y)].bg == P.selection && buffer[(16, y)].bg != P.selection, "the band on its text");
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 15, y);
    assert_eq!(app.output.pop(), Some(clipboard::copy("Turn 99 opens")), "the release copies its text");
    hold(&mut app, (3, y), (15, y));
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 99 ")]));
    settle(&mut app);
    draw(&mut app, 80, 24);
    assert!(!shown_session(&app).selection.on, "its card deleted, the selection goes");
}

#[test]
fn a_search_matches_message_content_never_its_card() {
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
        model.timing.generation_duration = 5.0;
        message
    });
    add_user_turn(&app, &id, "The last word.");
    open_chat(&mut app, &id);
    app.perform(Action::SetTurnsHidden(vec![figured.id], true));
    draw(&mut app, 80, 24);
    let at = shown_chat(&app).place(figured.id).unwrap();
    toggle_timing(&mut app, at);
    to_transcript(&mut app);
    let time = super::format::time(queued());
    let card = ["Assistant", &time, "koboldcpp", "modelname", "hidden", "#12 ", "Generation queued", "Thought"];
    let drawn = |app: &App| {
        let rows = all_rows(app);
        rows.iter().map(|row| super::format::spans_text(&row.line.spans)).collect::<Vec<_>>().join("\n")
    };
    let found = |app: &mut App, query: &str| {
        find(app, query);
        shown_transcript(app).matches.len()
    };
    for query in card {
        assert!(drawn(&app).contains(query) && found(&mut app, query) == 0, "{query:?} is drawn, not content");
    }
    assert!(!drawn(&app).contains("Pondering") && found(&mut app, "Pondering") == 0, "folded reasoning");
    for (query, count) in [("Turn 5 opens", 1), ("Answer", 1), ("goes on", 198)] {
        assert_eq!(found(&mut app, query), count, "{query:?}");
    }
}

#[test]
fn verbose_mode_searches_each_replys_reasoning_ahead_of_its_text_even_blank_or_edited() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[Model("A needle.", "A needle."), Model("", "A needle."), Model("A needle.", "A needle.")]);
    mark(&mut app, 2);
    press(&mut app, &[KeyCode::Char('e')]);
    let place = |turn: &Uuid| shown_chat(&app).place(*turn).unwrap();
    let found = listed(&shown_chat(&app).found("needle", 1, true));
    let bodies: Vec<_> = found.iter().map(|(turn, _, line, _)| (place(turn), *line)).collect();
    assert_eq!(bodies, [(0, (true, 0)), (0, (false, 0)), (1, (true, 0)), (2, (true, 0))]);
}

fn needle_chat(app: &mut App) -> String {
    let id = app.runtime.create_chat(false);
    for n in 0..10 {
        add_user_turn(app, &id, &format!("message {n}"));
    }
    let lines: Vec<String> = (1..=6).map(|n| format!("Line {n}.")).collect();
    add_model_turn(app, &id, &format!("{}\n\nOne needle.\n\nThe last needle.", lines.join("\n\n")), "A needle.");
    open_chat(app, &id);
    draw(app, 80, 24);
    id
}

fn needle_near_the_end(app: &mut App) -> String {
    let id = needle_chat(app);
    to_transcript(app);
    find(app, "needle");
    id
}

fn composer_grown_to_five_rows(app: &mut App) {
    app.focus = Focus::Composer;
    app.handle_input(Event::Paste("1\n2\n3\n4\n5".to_owned()));
    to_transcript(app);
}

#[test]
fn enter_in_the_search_line_places_the_first_match_under_the_composer_as_it_stands() {
    let (mut app, _events) = start();
    app.ui.verbose = true;
    needle_chat(&mut app);
    composer_grown_to_five_rows(&mut app);
    find(&mut app, "needle");
    first_match_on_top(&mut app);
}

#[test]
fn n_places_the_next_match_under_the_composer_as_it_stands() {
    let (mut app, _events) = start();
    app.ui.verbose = true;
    needle_near_the_end(&mut app);
    press(&mut app, &[KeyCode::Char('N')]);
    draw(&mut app, 80, 24);
    composer_grown_to_five_rows(&mut app);
    press(&mut app, &[KeyCode::Char('n')]);
    first_match_on_top(&mut app);
}

#[test]
fn a_match_in_reasoning_is_highlighted_as_the_current_one() {
    let (mut app, _events) = start();
    app.ui.verbose = true;
    needle_near_the_end(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "A needle.");
    let x = column_of(&row(&buffer, y), "needle");
    assert_eq!((buffer[(x, y)].bg, buffer[(x, y)].fg), (P.accent, P.on_accent));
}

fn first_match_on_top(app: &mut App) {
    let buffer = draw(app, 80, 24);
    let view = shown_transcript(app);
    assert_eq!((view.matches.len(), view.current, app.layout.body), (3, 0, 5), "the reasoning joins, first");
    assert_eq!(row_of(&buffer, "A needle."), 0, "on top of the shorter window:\n{}", rows(&buffer).join("\n"));
}

#[test]
fn ctrl_o_searches_again_at_once_and_jumps_to_the_first_match_under_the_composer_as_it_stands() {
    let (mut app, _events) = start();
    needle_near_the_end(&mut app);
    press(&mut app, &[KeyCode::Char('n')]);
    app.focus = Focus::Composer;
    app.handle_input(Event::Paste("1\n2\n3\n4\n5".to_owned()));
    ctrl(&mut app, 'o');
    first_match_on_top(&mut app);
}

#[test]
fn a_chat_parked_through_a_verbose_mode_change_searches_again_when_shown_under_its_own_draft() {
    let (mut app, _events) = start();
    let id = needle_near_the_end(&mut app);
    press(&mut app, &[KeyCode::Char('n')]);
    new_chat(&mut app);
    draw(&mut app, 80, 24);
    app.runtime.with_chat(&id, |chat| chat.set_draft("1\n2\n3\n4\n5")).unwrap();
    app.perform(Action::Set(Target::Ui("verbose"), json!(true)));
    open_chat(&mut app, &id);
    first_match_on_top(&mut app);
}

#[test]
fn messages_a_search_renders_on_two_workers_answer_in_the_order_they_were_given() {
    let (first, second) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    let answers = chat::spread(&[0, 1, 2], 2, |&job| {
        if job < 2 {
            first.wait();
        }
        if job > 0 {
            second.wait();
        }
        job * 10
    });
    assert_eq!(answers, [0, 10, 20], "job 1's worker answers after the other worker's jobs 0 and 2");
}

#[test]
fn a_search_finds_every_match_a_full_rendering_holds() {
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
    let flags = Flags::new();
    let lines = (shown_chat(&app).turns.iter())
        .map(|turn| {
            let message = turn.active().unwrap();
            let mut rendering = Rendering::new(flags, Style::new());
            rendering.update(message.content.as_str(), Style::new(), flags, false);
            let lines = rendering.lines().iter().map(|line| line.text()).collect::<Vec<_>>();
            (turn.id, message.id, lines)
        })
        .collect::<Vec<_>>();
    let mut needles: Vec<String> = ["οδοσ", "\n", " "].map(String::from).into();
    needles.extend(lines.iter().flat_map(|(.., lines)| lines.clone()));
    needles.sort();
    needles.dedup();
    for needle in &needles {
        let full: Vec<_> = (lines.iter())
            .flat_map(|(turn, message, lines)| {
                (lines.iter().enumerate())
                    .flat_map(|(at, line)| (0..matches(line, needle).len()).map(move |nth| (at, nth)))
                    .map(|(at, nth)| (*turn, *message, (false, at), nth))
            })
            .collect();
        let first = listed(&chat::Chat::open(&app.runtime, id.clone()).unwrap().found(needle, 1, false));
        let again = listed(&shown_chat(&app).found(needle, 1, false));
        assert_eq!((&first, &again), (&full, &full), "{needle:?}");
    }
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
    assert!(row(&buffer, 0).contains("名前"), "the match's row at the top:\n{}", rows(&buffer).join("\n"));
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    app.ui.show_message_indices = false;
    draw(&mut app, 100, 24);
    app.ui.show_message_indices = true;
    draw(&mut app, 100, 24);
    press(&mut app, &[KeyCode::Down; 8]);
    let buffer = draw(&mut app, 100, 24);
    let shown = (0..app.layout.transcript).any(|y| row(&buffer, y).contains("User · #9"));
    assert!(shown, "the mark's header in the window:\n{}", rows(&buffer).join("\n"));
}

fn message_of(app: &App, said: &str) -> Uuid {
    let turn = shown_chat(app).turns.iter().find(|turn| turn.id == turn_id(app, said)).cloned();
    turn.unwrap().active().unwrap().id
}

fn matched(app: &App, id: Uuid) -> usize {
    listed(&shown_transcript(app).matches).iter().filter(|(_, message, ..)| *message == id).count()
}

fn deleted_needle() -> (App, Uuid) {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..5 {
        add_user_turn(&app, &id, &format!("needle {n}"));
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let deleted = message_of(&app, "needle 2");
    app.transcript_mut().expect("a chat is shown").current = 4;
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "needle 2")]));
    settle(&mut app);
    (app, deleted)
}

#[test]
fn after_a_delete_the_current_match_stays_current_and_the_deleted_messages_go() {
    let (mut app, deleted) = deleted_needle();
    let buffer = draw(&mut app, 80, 24);
    let (x, y) = reach(&buffer, "needle 4", false);
    assert_eq!(buffer[(x, y)].bg, P.accent, "on its copy");
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!((shown_transcript(&app).matches.len(), matched(&app, deleted)), (4, 0));
}

fn edited_needle() -> (App, Uuid, Uuid) {
    let (mut app, _) = deleted_needle();
    let (edited_turn, edited) = (turn_id(&app, "needle 3"), message_of(&app, "needle 3"));
    press(&mut app, &[KeyCode::Char('n')]);
    app.perform(Action::EditMessage(edited_turn, edited, "One needle.\n\nNo match.\n\nTwo needles.".to_owned()));
    let copy = shown_chat(&app).turns[2].active().unwrap().id;
    press(&mut app, &[KeyCode::Char('N')]);
    (app, edited, copy)
}

#[test]
fn an_edit_on_a_shared_message_lands_on_a_copy_whose_matches_are_found_again() {
    let (app, edited, copy) = edited_needle();
    assert_ne!(copy, edited);
    assert_eq!((shown_transcript(&app).matches.len(), matched(&app, copy)), (5, 2));
}

#[test]
fn n_shows_each_current_match_after_an_edit() {
    let (mut app, ..) = edited_needle();
    for _ in 0..5 {
        press(&mut app, &[KeyCode::Char('n')]);
        let (_, message, (_, line), _) = shown_transcript(&app).matches.get(shown_transcript(&app).current).unwrap();
        let buffer = draw(&mut app, 80, 24);
        let said = shown_chat(&app).turns.iter().find_map(|turn| turn.active().filter(|m| m.id == message));
        let first = said.unwrap().content.split("\n\n").nth(line / 2).unwrap().to_owned();
        assert!(rows(&buffer).iter().any(|row| row.ends_with(&first)), "{first:?} shown");
    }
}

#[test]
fn n_steps_to_each_match_on_one_line_and_brings_its_row_into_view() {
    let (mut app, _events) = start();
    reply_chat(&mut app, &format!("A needle opens it, {}and a needle closes it.", "word ".repeat(400)));
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "needle");
    press(&mut app, &[KeyCode::Char('n')]);
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 22).contains("2/2"), "both matches counted, the second current: {:?}", row(&buffer, 22));
    let closing = (0..20).find(|&y| row(&buffer, y).contains("needle") && !row(&buffer, y).contains("opens"));
    let y = closing.unwrap_or_else(|| panic!("the second match's row in the window:\n{}", rows(&buffer).join("\n")));
    let x = column_of(&row(&buffer, y), "needle");
    assert_eq!((buffer[(x, y)].bg, buffer[(x, y)].fg), (P.accent, P.on_accent), "the second match is current");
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
        listed(&shown_transcript(&app).matches).iter().all(|(_, message, ..)| *message != shown.id),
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
    let copy = app.runtime.edit_message(&id, said_turn, said, "needle there").unwrap();
    assert!(copy.was.is_some());
    app.handle_event(StreamEvent::Finished { chat_id: id.clone(), turn: copy.clone() });
    let Session { transcript, .. } = app.parked.iter().find(|session| session.chat.id == id).unwrap();
    assert!(!transcript.matches.is_empty() && listed(&transcript.matches).iter().all(|(turn, ..)| *turn == copy.id));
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
    assert_eq!(
        listed(&shown_transcript(&app).matches),
        [(turn.id, message, (false, 0), 0)],
        "the edit's match is found"
    );
    assert_eq!(row(&draw(&mut app, 80, 24), 0), "   A needle.", "and stepped to");
}

#[test]
fn a_match_straddling_a_wrap_is_highlighted_on_both_rows() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..2 {
        add_user_turn(&app, &id, &format!("Turn {n} goes on, so {}hides a needle.", "word ".repeat(10)));
    }
    add_user_turn(&app, &id, "```rust\nlet code = \"hides a needle\";\n```");
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    to_transcript(&mut app);
    find(&mut app, "hides a needle");
    let buffer = draw(&mut app, 80, 24);
    for (n, look) in [(0, (P.accent, P.on_accent)), (1, (P.search, P.search_text))] {
        let y = row_of(&buffer, &format!("Turn {n} goes on,"));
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
fn every_match_in_a_cut_line_highlights_its_ellipsis() {
    let (mut app, _events) = start();
    reply_chat(&mut app, "```\nlet said = \"a code line far too wide, its needle cut needle\";\n```");
    draw(&mut app, 40, 30);
    to_transcript(&mut app);
    find(&mut app, "needle");
    let buffer = draw(&mut app, 40, 30);
    let y = row_of(&buffer, "let said");
    assert!(!row(&buffer, y).contains("needle") && buffer[(36, y)].symbol() == "…", "{:?}", row(&buffer, y));
    assert_eq!((buffer[(36, y)].bg, buffer[(35, y)].bg == P.accent), (P.accent, false), "the … stands for the match");
    press(&mut app, &[KeyCode::Char('n')]);
    let buffer = draw(&mut app, 40, 30);
    assert!(row(&buffer, 28).contains("2/2"), "{:?}", row(&buffer, 28));
    assert_eq!(buffer[(36, y)].bg, P.accent, "the … stands for the second match too");
}

fn twelve_long() -> (App, String) {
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
    app.ui.verbose = true;
    open_chat(&mut app, &id);
    (app, id)
}

fn partial(app: &mut App, id: &str, above: usize) {
    let mut view = app.runtime.chat_view(id).unwrap();
    view.turns.drain(..view.turns.len() - 3);
    (view.above, view.loading) = (above, Some(Loading::Path(3, 12)));
    let chat = chat::Chat::viewed(&app.runtime, id.to_owned(), view).unwrap();
    app.shown = Some(Session { transcript: Transcript::default(), ..Session::new(chat, chat::Blocks::default()) });
}

fn top_row(app: &mut App) -> String {
    row(&draw(app, 80, 24), 0)
}

fn arrived_parked() -> (App, String) {
    let (mut app, id) = twelve_long();
    partial(&mut app, &id, 9);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    command(&mut app, "/new");
    app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
    app.wait(Until::Loaded(&id));
    app.perform(Action::OpenChat(id.clone()));
    (app, id)
}

#[test]
fn a_partly_loaded_chat_numbers_its_messages_from_the_stored_count() {
    let (mut app, id) = twelve_long();
    partial(&mut app, &id, 9);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert!(top_row(&mut app).contains("#10 "));
}

#[test]
fn turns_arriving_above_while_parked_keep_the_view_laid_out_as_from_scratch() {
    let (mut app, id) = arrived_parked();
    assert!(top_row(&mut app).contains("#10 "), "the view where it was");
    let fresh = chat::Chat::open(&app.runtime, id.clone()).unwrap().blocks(&app.look());
    let heights = |blocks: &chat::Blocks| (0..9).map(|at| blocks.height(at)).collect::<Vec<_>>();
    assert_eq!(heights(&shown_transcript(&app).blocks), heights(&fresh));
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home]);
    assert!(top_row(&mut app).contains("#1 "), "the first message above it");
}

#[test]
fn a_stale_count_shifts_the_numbers_until_the_whole_path_is_in_the_mark_kept() {
    let (mut app, id) = arrived_parked();
    to_transcript(&mut app);
    for (above, last) in [(15, "#18 "), (7, "#10 ")] {
        partial(&mut app, &id, above);
        mark(&mut app, 0);
        assert!(screen(&mut app).contains(last), "from {above}");
        app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
        wait_until(&mut app, |app| shown_chat(app).turns.len() == 12);
        let shown = screen(&mut app);
        assert!(shown.contains("#12 ") && !shown.contains("#13 "), "from {above}");
        assert_eq!(shown_chat(&app).marked(), Some(9), "the mark on its message");
    }
}

#[test]
fn a_delete_among_arrived_turns_keeps_the_mark_on_its_message() {
    let (mut app, id) = arrived_parked();
    to_transcript(&mut app);
    partial(&mut app, &id, 9);
    mark(&mut app, 0);
    app.handle_event(StreamEvent::Loaded { chat_id: id.clone() });
    wait_until(&mut app, |app| shown_chat(app).turns.len() == 12);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "message 2\n")]));
    settle(&mut app);
    press(&mut app, &[KeyCode::Home]);
    let shown = screen(&mut app);
    assert!(shown.contains("message 3") && !shown.contains("message 2 "));
    assert_eq!(shown_chat(&app).marked(), Some(8));
}

fn loading_path() -> (App, String) {
    let (mut app, _events) = start();
    let id = chat_of(&mut app, &[User("Hello there."), Model("Reply.", "")]);
    shown_chat_mut(&mut app).loading = Some(Loading::Path(3, 12_345));
    (app, id)
}

#[test]
fn a_loading_chat_shows_its_progress_muted_above_the_composer() {
    let (mut app, _) = loading_path();
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row(&buffer, 17), fg_at(&buffer, 3, 17)), ("   loading 3/12.3k messages".to_owned(), P.muted));
}

#[test]
fn a_chat_loading_its_path_takes_no_message_or_command_keeping_the_text() {
    let (mut app, _) = loading_path();
    for text in ["Hello", "/tree"] {
        command(&mut app, text);
        assert_eq!(composer(&app), text, "{text}");
        assert!(app.boxes.is_empty() && refused(&mut app).is_none());
    }
}

#[test]
fn a_chat_loading_its_path_takes_no_search_edit_itemization_or_hide() {
    let (mut app, _) = loading_path();
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Char('/'), KeyCode::Char('e'), KeyCode::Char('i'), KeyCode::Char('h')]);
    assert!(app.boxes.is_empty() && app.search.is_none() && shown_chat(&app).edit.is_none());
    assert!(shown_chat(&app).turns.iter().all(|turn| !turn.hidden));
}

#[test]
fn a_chat_loading_or_opening_exports_nothing() {
    let (mut app, id) = loading_path();
    ctrl(&mut app, 's');
    assert_eq!(picker(&mut app).chosen().map(|entry| entry.id.clone()), Some(id.clone()));
    app.perform(Action::StartExport);
    assert!(matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "loading");
    shown_chat_mut(&mut app).loading = None;
    app.opening.push((id, String::new()));
    app.perform(Action::StartExport);
    assert!(matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "opening");
}

fn loading_branches() -> (App, String) {
    let (mut app, id) = loading_path();
    shown_chat_mut(&mut app).loading = Some(Loading::Branches);
    (app, id)
}

#[test]
fn a_chat_loading_its_branches_shows_so_and_offers_no_tree_or_itemization() {
    let (mut app, _) = loading_branches();
    assert_eq!(row(&draw(&mut app, 80, 24), 17), "   loading other branches");
    command(&mut app, "/tree");
    assert_eq!((composer(&app), app.boxes.is_empty()), ("/tree", true));
    clear(&mut app);
    mark(&mut app, 1);
    press(&mut app, &[KeyCode::Char('i')]);
    assert!(app.boxes.is_empty());
}

#[test]
fn a_chat_loading_its_branches_takes_an_edit_a_search_an_export_and_a_change() {
    let (mut app, _) = loading_branches();
    mark(&mut app, 1);
    press(&mut app, &[KeyCode::Char('e')]);
    assert!(shown_chat_mut(&mut app).edit.take().is_some(), "an edit");
    press(&mut app, &[KeyCode::Char('/')]);
    assert!(app.search.take().is_some(), "a search");
    ctrl(&mut app, 's');
    app.perform(Action::StartExport);
    assert!(!matches!(picker(&mut app).mode, super::super::picker::Mode::Rows), "an export");
    app.boxes.clear();
    command(&mut app, "/send Hello");
    assert_eq!(shown_chat(&app).turns.len(), 3, "a change");
}

#[test]
fn the_loading_progress_goes_once_the_load_is_in() {
    let (mut app, id) = loading_branches();
    app.handle_event(StreamEvent::Loaded { chat_id: id });
    assert!(!screen(&mut app).contains("loading"));
}

#[test]
fn a_load_event_a_closed_chat_left_queued_shows_nothing() {
    let (mut app, id) = loading_branches();
    command(&mut app, "/new");
    app.runtime.close_chat(&id).unwrap();
    app.handle_event(StreamEvent::Loaded { chat_id: id });
    assert_eq!(failure(&mut app), None);
}

#[test]
fn a_failed_load_closes_a_parked_chat_leaving_the_runtimes_log_line_alone() {
    let (mut app, id) = loading_branches();
    command(&mut app, "/new");
    let error = Error::NotLoaded { chat: "Hello".to_owned(), source: Box::new(Error::ChatNotLoaded) };
    let mark = logfile::mark();
    app.handle_event(StreamEvent::LoadFailed { chat_id: id.clone(), error });
    assert_eq!(open_chats_named(&app, &id), 0);
    let logged = logfile::errors_since(mark, "Could not load Hello: Chat not loaded.").len();
    assert_eq!((failure(&mut app), logged), (None, 0));
}

fn opened_with(app: &mut App, text: &str) -> String {
    let id = app.runtime.create_chat(false);
    add_model_turn(app, &id, text, "");
    open_chat(app, &id);
    id
}

fn branches_failed(app: &mut App, id: &str) {
    let error = Error::BranchesNotLoaded { chat: id.to_owned(), reason: "Chat not loaded.".to_owned() };
    app.handle_event(StreamEvent::BranchesFailed { chat_id: id.to_owned(), error });
}

fn reply_failed(app: &mut App, id: &str) {
    app.handle_event(StreamEvent::Failed { chat_id: id.to_owned(), error: Error::ApiKeyRequired });
}

fn branch_notice(app: &mut App) -> (String, Color) {
    let buffer = draw(app, 160, 24);
    let y = (0..24).find(|&y| row(&buffer, y).contains("Could not")).expect("the failure shows");
    (row(&buffer, y).trim().to_owned(), fg_at(&buffer, app.transcript_left(), y))
}

const CLOSES: &str = "Could not load the other branches: Chat not loaded. The chat will close when";

fn tea_failing() -> (App, String) {
    let (mut app, _events) = start();
    let id = opened_with(&mut app, "Tea");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Char('e')]);
    set_live(&mut app, Generate::Send(String::new()));
    branches_failed(&mut app, &id);
    (app, id)
}

#[test]
fn a_branch_failure_shows_at_once_naming_what_the_close_waits_for() {
    let (mut app, id) = tea_failing();
    let both = format!("{CLOSES} the reply finishes and you save or cancel the edit.");
    assert_eq!(branch_notice(&mut app), (both, P.error));
    app.handle_event(turn_event!(Discarded, &id, None, stopped: false));
    assert_eq!(branch_notice(&mut app).0, format!("{CLOSES} you save or cancel the edit."));
}

#[test]
fn a_chat_whose_branches_failed_takes_no_change() {
    let (mut app, _) = tea_failing();
    command(&mut app, "/send Hi");
    assert_eq!(composer(&app), "/send Hi");
}

#[test]
fn a_chat_whose_branches_failed_closes_once_its_reply_and_edit_end_saying_why() {
    let (mut app, id) = tea_failing();
    app.handle_event(turn_event!(Discarded, &id, None, stopped: false));
    to_transcript(&mut app);
    let mark = logfile::mark();
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(open_chats_named(&app, &id), 0);
    let named = format!("Could not load the other branches of {id}: Chat not loaded.");
    assert_eq!(failure(&mut app).as_deref(), Some(named.as_str()));
    assert_eq!(logfile::errors_since(mark, &named).len(), 0, "the runtime's log line is the only one");
}

fn parked_replying(first: &str, second: &str) -> (App, String, String) {
    let (mut app, _events) = start();
    let parked = opened_with(&mut app, first);
    set_live(&mut app, Generate::Send(String::new()));
    let shown = opened_with(&mut app, second);
    branches_failed(&mut app, &parked);
    (app, parked, shown)
}

#[test]
fn a_parked_chats_branch_failure_waits_unseen_and_closes_once_its_reply_ends_only_logged() {
    let (mut app, parked, shown) = parked_replying("Coffee", "Milk");
    assert!(open_chats_named(&app, &parked) == 1 && !screen(&mut app).contains("Could not"));
    app.handle_event(turn_event!(Discarded, &parked, None, stopped: false));
    assert_eq!(open_chats_named(&app, &parked), 0);
    assert_eq!((shown_chat(&app).id.clone(), failure(&mut app)), (shown, None));
}

#[test]
fn a_failed_reply_closes_a_parked_chat_whose_branches_failed_unseen() {
    let (mut app, parked, _) = parked_replying("Juice", "Water");
    reply_failed(&mut app, &parked);
    assert_eq!((open_chats_named(&app, &parked), failure(&mut app)), (0, None));
}

#[test]
fn a_shown_chat_whose_reply_failed_after_its_branches_says_why_it_closed() {
    let (mut app, _events) = start();
    let doomed = opened_with(&mut app, "Soda");
    set_live(&mut app, Generate::Send(String::new()));
    branches_failed(&mut app, &doomed);
    reply_failed(&mut app, &doomed);
    assert_eq!(failure(&mut app), Some(format!("Could not load the other branches of {doomed}: Chat not loaded.")));
}

#[test]
fn a_chat_with_nothing_in_progress_closes_straight_away_on_a_branch_failure() {
    let (mut app, _events) = start();
    let shown = opened_with(&mut app, "Milk");
    branches_failed(&mut app, &shown);
    assert_eq!(open_chats_named(&app, &shown), 0);
}

fn renumbered() -> (App, mpsc::Sender<StreamEvent>, String) {
    let (mut app, events) = start();
    let id = long_chat(&mut app, 200);
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 0 ")]));
    settle(&mut app);
    (app, events, id)
}

#[test]
fn a_delete_renumbers_the_window_and_keeps_the_mark_on_the_newest() {
    let (mut app, ..) = renumbered();
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Turn 199 opens");
    assert!(row(&buffer, y - 4).contains("Assistant · #199"), "{}", row(&buffer, y - 4));
    assert_eq!(buffer[(0, y)].symbol(), "┃");
}

#[test]
fn a_move_renumbers_the_window_and_the_mark_goes_with_it() {
    let (mut app, ..) = renumbered();
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 199 ")], 197));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    let (moved, passed) = (row_of(&buffer, "Turn 199 opens"), row_of(&buffer, "Turn 198 opens"));
    assert!(moved < passed && row(&buffer, moved - 4).contains("#198 ") && row(&buffer, passed - 4).contains("#199 "));
    assert!(buffer[(0, moved)].symbol() == "┃" && buffer[(0, passed)].symbol() != "┃");
}

#[test]
fn an_appended_turn_takes_the_next_number() {
    let (mut app, events, id) = renumbered();
    let added = add_model_turn(&app, &id, "Turn 200 opens.\n\nIt goes on.\n\nIt closes.", "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    assert_shows(&mut app, "Assistant · #200");
}

#[test]
fn every_change_leaves_the_layout_a_whole_layout_would() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..40 {
        match n % 3 {
            _ if n == 16 => add_figured_turn(&app, &id, Figures { generation_duration: 1.0, ..Figures::default() }),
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
    let timed = |app: &mut App| toggle_timing(app, shown_chat(app).place(turn_id(app, "Answer.")).unwrap());
    step(&mut app, "one block's timing lines", &timed);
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

#[test]
fn a_delta_wraps_into_the_rows_a_full_wrap_gives() {
    let (mut app, _events) = start();
    let mut pieces = Vec::new();
    for length in [98, 101] {
        pieces.extend([format!("\n\n{}", "x".repeat(length)), " &amp".to_owned(), ";".to_owned()]);
    }
    pieces.extend(["\n\n```".to_owned(), "\nshort".to_owned(), format!("\n{}", "c".repeat(101))]);
    let id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Start, &id, add_model_turn(&app, &id, "", "")));
    app.handle_event(delta(&id, "It began."));
    for piece in &pieces {
        app.handle_event(delta(&id, piece));
        draw(&mut app, 120, 30);
        let streamed = all_rows(&app);
        draw(&mut app, 121, 30);
        draw(&mut app, 120, 30);
        assert_eq!(all_rows(&app), streamed, "a full wrap after {piece:?}");
    }
}

#[test]
fn a_streaming_block_keeps_the_laid_out_height_as_its_reasoning_arrives() {
    let (mut app, _events) = start();
    app.ui.verbose = true;
    let id = reply_chat(&mut app, "Answer.");
    let swiped = shown_chat(&app).turns[0].id;
    let totals = |app: &mut App| {
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.lay_out(&look, visible);
        let mut fresh = session.chat.blocks(&look);
        fresh.settle();
        (session.transcript.blocks.total(), fresh.total())
    };
    for generate in [Generate::Swipe(swiped), Generate::Send(String::new())] {
        let sending = matches!(generate, Generate::Send(_));
        set_live(&mut app, generate);
        if sending {
            app.handle_event(turn_event!(Start, &id, add_model_turn(&app, &id, "", "")));
        }
        totals(&mut app);
        let mut thought = delta(&id, "");
        if let StreamEvent::Delta { reasoning, .. } = &mut thought {
            *reasoning = "One.\nTwo.\nThree.".to_owned();
        }
        app.handle_event(thought);
        let (laid, fresh) = totals(&mut app);
        assert_eq!(laid, fresh, "sending {sending}: the block grows by the reasoning's rows, never laid again");
        shown_chat_mut(&mut app).live = None;
    }
}

fn held_window() -> App {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, generation_duration: 2.0, ..Figures::default() });
    add_long_turns(&app, &id, 0..200);
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 101);
    app
}

fn window_top(app: &mut App, width: u16) -> (u16, bool) {
    let buffer = draw(app, width, 24);
    (row_of(&buffer, "Assistant"), row(&buffer, row_of(&buffer, "opens")).contains("Turn 100 opens"))
}

#[test]
fn the_window_holds_its_rows_through_a_flag_change_and_timing_lines_above() {
    let mut app = held_window();
    assert_eq!(window_top(&mut app, 80), (0, true), "the card's first row at the top");
    app.ui.show_message_indices = false;
    assert_eq!(window_top(&mut app, 80), (0, true), "a flag changed");
    let chat = shown_chat_mut(&mut app);
    chat.mark = Some(0);
    chat.toggle_timing();
    chat.mark = Some(101);
    assert_eq!(window_top(&mut app, 80), (0, true), "the timing lines under the first header");
}

#[test]
fn the_window_holds_its_rows_through_an_edit_above_and_a_resize() {
    let mut app = held_window();
    let first = shown_chat(&app).turns[1].clone();
    let text = "One.\n\nTwo.\n\nThree.\n\nFour.\n\nFive.".to_owned();
    app.perform(Action::EditMessage(first.id, first.active().unwrap().id, text));
    assert_eq!(window_top(&mut app, 80), (0, true), "an edit above");
    assert_eq!(window_top(&mut app, 100), (0, true), "a resize");
    assert_eq!(window_top(&mut app, 80), (0, true));
}

fn tall(name: &str) -> String {
    (0..15).map(|n| format!("{name} {n}.")).collect::<Vec<_>>().join("\n\n")
}

fn anchored() -> (App, mpsc::Sender<StreamEvent>, String) {
    let (mut app, events) = start();
    let id = app.runtime.create_chat(false);
    add_long_turns(&app, &id, 0..60);
    for name in ["Tall", "Taller"] {
        add_model_turn(&app, &id, &tall(name), "");
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 30);
    (app, events, id)
}

fn anchor_top(app: &mut App) -> (u16, String) {
    let buffer = draw(app, 80, 24);
    let opens = row(&buffer, row_of(&buffer, "opens")).trim_start_matches(['┃', ' ']).to_owned();
    (row_of(&buffer, "Assistant"), opens)
}

#[test]
fn a_moved_turn_carries_the_window_and_deleted_the_next_surviving_card_takes_its_place() {
    let (mut app, ..) = anchored();
    assert_eq!(anchor_top(&mut app), (0, "Turn 30 opens.".to_owned()));
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 30 ")], 31));
    settle(&mut app);
    assert_eq!(anchor_top(&mut app), (0, "Turn 30 opens.".to_owned()), "moved");
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 30 ")]));
    settle(&mut app);
    assert_eq!(anchor_top(&mut app), (0, "Turn 32 opens.".to_owned()), "deleted");
}

#[test]
fn deleting_the_last_card_on_top_puts_the_previous_one_there() {
    let (mut app, ..) = anchored();
    let last = shown_chat(&app).turns.len() - 1;
    mark_at_top(&mut app, last);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Taller 0.")), (0, 1));
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Taller 0.")]));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Tall 0.")), (0, 1));
}

#[test]
fn a_pinned_window_holds_as_the_tail_grows() {
    let (mut app, events, id) = anchored();
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    draw(&mut app, 80, 24);
    let added = add_model_turn(&app, &id, &tall("Newest"), "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    let buffer = draw(&mut app, 80, 24);
    assert!(shown_transcript(&app).pinned && row(&buffer, 14).contains("Newest 14."));
}

#[test]
fn the_row_total_settles_as_estimates_become_rows_shown() {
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
            (0..13).map(|y| row(&next, y)).collect::<Vec<_>>(),
            (5..18).map(|y| row(&buffer, y)).collect::<Vec<_>>()
        );
        assert!(shown_transcript(&app).blocks.total() <= total);
        buffer = next;
    }
    assert_eq!(shown_transcript(&app).blocks.total(), 17 * 7 + 83 * 9, "settled where the window went");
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
    app.ui.show_message_indices = false;
    total(&mut app, 40);
    app.ui.show_message_indices = true;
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
        let shifted: Vec<String> = (3..18).map(|y| row(&next, y)).collect();
        assert_eq!(shifted, (0..15).map(|y| row(&buffer, y)).collect::<Vec<_>>(), "three rows up");
        buffer = next;
    }
}
