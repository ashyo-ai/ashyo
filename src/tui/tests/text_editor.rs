use super::*;

fn open_description(app: &mut App, text: &str) {
    let values = json!({"description": text});
    app.runtime.save_library_object(Kind::Persona, Some("Ada"), "Ada", values.as_object().unwrap()).unwrap();
    command(app, "/library");
    highlight_kind(app, Kind::Persona);
    board(app).show(Kind::Persona, "Ada".to_owned());
    app.refresh();
    open_row(app, "Description");
}

fn cursor(app: &mut App) -> usize {
    written(app).composer.editor.cursor()
}

fn line(app: &mut App) -> usize {
    let editor = &written(app).composer.editor;
    editor.text()[..editor.cursor()].matches('\n').count()
}

fn selected(app: &mut App) -> Option<String> {
    written(app).selected_text().map(str::to_owned)
}

fn description(app: &mut App) -> String {
    value_of(app, "Description", 0).0
}

fn persona_description() -> App {
    let (mut app, _events) = start();
    new_chat(&mut app);
    open_settings(&mut app, Category::Participants);
    open_row(&mut app, "Description");
    app
}

#[test]
fn a_text_area_opens_in_the_whole_box_over_its_keys() {
    let mut app = persona_description();
    let (_, rows) = picker_box(&mut app);
    assert_eq!(rows[0], "A curious human.", "from the content's left edge:\n{}", rows.join("\n"));
    assert!(rows[1..].iter().all(String::is_empty), "nothing else in the box:\n{}", rows.join("\n"));
    assert_eq!(footer(&mut app), KEYS);
}

#[test]
fn tab_types_nothing_in_a_text_area() {
    let mut app = persona_description();
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(written(&mut app).text(), "A curious human.");
}

#[test]
fn ctrl_s_saves_a_text_area_and_brings_the_panes_back() {
    let mut app = persona_description();
    ctrl(&mut app, 's');
    assert!(on_rows(&mut app));
    assert_eq!(box_title(&mut app), SETTINGS);
}

#[test]
fn a_refused_save_keeps_the_editor_open_with_the_reason_in_the_footer() {
    let mut app = me();
    type_text(&mut app, " Again.");
    app.runtime.rename_preset(Kind::Persona, "Ada", "Eve").unwrap();
    ctrl(&mut app, 's');
    let reason = refused(&mut app).expect("the save is refused");
    assert_eq!(written(&mut app).text(), "Me. Again.", "the editor stays open over its text");
    let note = note_row(&mut app);
    assert!(!note.is_empty() && reason.starts_with(&note), "the reason in the footer: {note:?}, {reason:?}");
    type_text(&mut app, "!");
    assert_eq!(refused(&mut app), Some(reason), "the reason stays while typing");
}

fn me() -> App {
    let (mut app, _events) = start();
    open_description(&mut app, "Me.");
    app
}

fn changed() -> App {
    let mut app = me();
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Esc]);
    app
}

#[test]
fn esc_clears_a_selection_first() {
    let mut app = me();
    ctrl(&mut app, 'a');
    assert_eq!(footer(&mut app), SELECTED_KEYS);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((selected(&mut app), footer(&mut app)), (None, KEYS.to_owned()));
}

#[test]
fn esc_closes_a_text_unchanged_or_typed_back_to_its_saved_text() {
    let mut app = me();
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Esc]);
    assert!(on_rows(&mut app));
}

#[test]
fn esc_over_changes_asks_in_a_popup_on_discard() {
    let mut app = changed();
    let answers = ANSWERS.map(str::to_owned).to_vec();
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(CLOSING.to_owned()), answers));
    assert_eq!(highlighted(&app).as_deref(), Some("Discard and close"));
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back");
    assert!(draw(&mut app, 120, 30).content.iter().any(|cell| cell.bg == P.raised), "on the raised color");
}

#[test]
fn esc_or_cancel_over_changes_goes_back_to_the_text() {
    let mut app = changed();
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && written(&mut app).text() == "Me.x", "esc");
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    assert!(popup(&app).is_none() && written(&mut app).text() == "Me.x", "cancel");
}

#[test]
fn discard_and_close_leaves_the_text_unsaved() {
    let mut app = changed();
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && description(&mut app) == "Me.");
}

#[test]
fn save_then_close_saves_the_text() {
    let mut app = changed();
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(on_rows(&mut app) && description(&mut app) == "Me.x");
}

fn forty_lines() -> (App, String) {
    let (mut app, _events) = start();
    let text: String = (0..40).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    open_description(&mut app, &text);
    draw(&mut app, 120, 30);
    (app, text)
}

#[test]
fn the_text_editors_cursor_starts_at_the_end_and_shift_home_selects_to_the_lines_start() {
    let (mut app, text) = forty_lines();
    assert_eq!(cursor(&mut app), text.len());
    chord(&mut app, KeyCode::Home, KeyModifiers::SHIFT);
    assert_eq!(selected(&mut app).as_deref(), Some("line 39"));
}

#[test]
fn ctrl_home_goes_to_the_texts_start_and_shift_end_selects_to_the_lines_end() {
    let (mut app, _) = forty_lines();
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!((cursor(&mut app), selected(&mut app)), (0, None));
    chord(&mut app, KeyCode::End, KeyModifiers::SHIFT);
    assert_eq!(selected(&mut app).as_deref(), Some("line 0"));
}

#[test]
fn ctrl_shift_end_and_home_select_to_the_texts_ends() {
    let (mut app, text) = forty_lines();
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(selected(&mut app), Some(text.clone()));
    press(&mut app, &[KeyCode::Home]);
    assert_eq!((cursor(&mut app), selected(&mut app)), (text.len() - "line 39".len(), None));
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(selected(&mut app).map(|text| text.len()), Some(text.len() - "line 39".len()));
}

#[test]
fn page_down_moves_a_screen_shift_extends_it_and_page_up_comes_back() {
    let (mut app, _) = forty_lines();
    let visible = usize::from(app.box_content().height);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 120, 30);
    assert_eq!((line(&mut app), written(&mut app).offset), (visible, visible));
    chord(&mut app, KeyCode::PageDown, KeyModifiers::SHIFT);
    let rows = selected(&mut app).unwrap().matches('\n').count();
    assert_eq!((line(&mut app), rows), (2 * visible, visible));
    press(&mut app, &[KeyCode::PageUp]);
    assert_eq!((line(&mut app), selected(&mut app)), (visible, None));
}

#[test]
fn page_up_on_the_first_row_goes_to_the_start_and_page_down_on_the_last_to_the_end() {
    let (mut app, text) = forty_lines();
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::End, KeyCode::PageUp]);
    assert_eq!(cursor(&mut app), 0);
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Home, KeyCode::PageDown]);
    assert_eq!(cursor(&mut app), text.len());
}

fn me_hi() -> App {
    let (mut app, _events) = start();
    open_description(&mut app, "Me. Hi");
    type_text(&mut app, "!");
    app
}

#[test]
fn ctrl_z_undoes_and_ctrl_r_redoes_in_the_text_editor() {
    let mut app = me_hi();
    ctrl(&mut app, 'z');
    assert_eq!(written(&mut app).text(), "Me. Hi");
    ctrl(&mut app, 'r');
    assert_eq!(written(&mut app).text(), "Me. Hi!");
}

#[test]
fn a_paste_in_the_text_editor_is_one_step_its_line_breaks_newlines() {
    let mut app = me_hi();
    app.read_clipboard = Box::new(|| Ok("\r\none\rtwo".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(written(&mut app).text(), "Me. Hi!\none\ntwo");
    ctrl(&mut app, 'z');
    assert_eq!(written(&mut app).text(), "Me. Hi!");
}

#[test]
fn ctrl_c_copies_the_text_editors_selection_and_drops_it() {
    let mut app = me_hi();
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT | KeyModifiers::CONTROL);
    ctrl(&mut app, 'c');
    assert_eq!((app.output.pop(), selected(&mut app)), (Some(clipboard::copy("Hi!")), None));
}

#[test]
fn ctrl_x_cuts_the_text_editors_selection_in_one_step() {
    let mut app = me_hi();
    press(&mut app, &[KeyCode::Left, KeyCode::Left, KeyCode::Left]);
    chord(&mut app, KeyCode::Home, KeyModifiers::SHIFT);
    ctrl(&mut app, 'x');
    assert_eq!((app.output.pop(), written(&mut app).text()), (Some(clipboard::copy("Me. ")), "Hi!"));
    ctrl(&mut app, 'z');
    assert_eq!(written(&mut app).text(), "Me. Hi!");
}

#[test]
fn ctrl_x_with_nothing_selected_cuts_nothing() {
    let mut app = me_hi();
    ctrl(&mut app, 'x');
    assert!(app.output.is_empty() && written(&mut app).text() == "Me. Hi!");
}

#[test]
fn an_overflowing_transcript_composer_or_text_area_keeps_no_room_for_a_scrollbar() {
    let (mut app, _events) = start();
    chat_with_turns(&mut app, 30);
    app.focus = Focus::Composer;
    app.handle_input(Event::Paste("line\n".repeat(14)));
    let thumbs = |app: &mut App| rows(&draw(app, 80, 24)).concat().matches('█').count();
    assert_eq!(thumbs(&mut app), 0, "beside the transcript and the composer");
    let columns = usize::from(app.box_areas().2.width);
    open_description(&mut app, &format!("{}\n{}", "x".repeat(columns), "line\n".repeat(40)));
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    let first = box_at(&mut app, 80, 24).1.swap_remove(0);
    assert_eq!((first, thumbs(&mut app)), ("x".repeat(columns), 0), "a text area's row reaches the box's width");
}

#[test]
fn the_mouse_places_selects_and_scrolls_in_the_text_editor() {
    let (mut app, _events) = start();
    let text: String = (0..40).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    open_description(&mut app, &text);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    draw(&mut app, 120, 30);
    let window = app.box_content();
    click(&mut app, window.x + 2, window.y + 1);
    assert_eq!((line(&mut app), cursor(&mut app)), (1, "line 0\nli".len()), "a click places the cursor");
    let dragged = drag_select(&mut app, (window.x, window.y + 2), (window.x + 6, window.y + 3));
    assert_eq!(dragged, "line 2\nline 3", "a drag selects");
    type_text(&mut app, "x");
    mouse(&mut app, MouseEventKind::ScrollDown, window.x, window.y);
    draw(&mut app, 120, 30);
    let visible = usize::from(window.height);
    assert_eq!(written(&mut app).offset, WHEEL_STEP as usize, "the wheel scrolls");
    assert_eq!(line(&mut app), WHEEL_STEP as usize + visible - 1, "the cursor kept on screen");
    type_text(&mut app, "y");
    ctrl(&mut app, 'z');
    assert!(written(&mut app).text().contains("\nx\n"), "the scroll ended the typing's step");
}

#[test]
fn every_text_area_opens_the_editor_under_its_name() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    let opens = |app: &mut App, label: &str| {
        select_row(app, label, 0);
        press(app, &[KeyCode::Enter]);
        let title = match board_mode(app) {
            BoardMode::Text(text) => text.title.clone(),
            BoardMode::Edit(_) => "inline".to_owned(),
            mode => format!("{mode:?}"),
        };
        press(app, &[KeyCode::Esc]);
        assert!(on_rows(app));
        title
    };
    open_settings(&mut app, Category::Participants);
    assert_eq!(opens(&mut app, "Description"), "Persona description");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/library");
    let library_fields = [
        (Kind::Character, "Description", "Character description"),
        (Kind::InstructTemplate, "User filler message", "User filler message"),
        (Kind::Persona, "Name", "inline"),
    ];
    for (kind, label, title) in library_fields {
        highlight_kind(&mut app, kind);
        assert_eq!(opens(&mut app, label), title, "{kind:?} {label}");
    }
}
