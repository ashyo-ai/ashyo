use super::super::scroll::WHEEL_STEP;
use super::*;

fn open_description(app: &mut App, text: &str) {
    let values = json!({"description": text});
    app.runtime.save_library_object(Kind::Persona, Some("Ada"), "Ada", values.as_object().unwrap()).unwrap();
    command(app, "/library");
    highlight_kind(app, Kind::Persona);
    library(app).show(Kind::Persona, "Ada".to_owned());
    app.refresh();
    select_row(app, "Description", 0);
    press(app, &[KeyCode::Enter]);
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

fn description(app: &App) -> String {
    let config = app.runtime.config();
    config.personas.iter().find(|persona| persona.name == "Ada").unwrap().description.clone()
}

#[test]
fn an_idle_frame_wraps_no_text_in_the_text_editor() {
    use super::super::editor::LAID_TEXTS;
    let (mut app, _events) = start("text-editor-idle");
    open_description(&mut app, &"A description long enough to scroll. ".repeat(300));
    draw(&mut app, 120, 30);
    let laid = LAID_TEXTS.with(Cell::get);
    draw(&mut app, 120, 30);
    assert_eq!(LAID_TEXTS.with(Cell::get) - laid, 0, "the box's width and the width beside its scrollbar both kept");
}

#[test]
fn a_text_area_opens_in_the_whole_box_and_ctrl_s_saves_it() {
    let (mut app, _events) = start("text-editor");
    new_chat(&mut app);
    open_settings(&mut app, Category::Participants);
    select_row(&mut app, "Description", 0);
    press(&mut app, &[KeyCode::Enter]);
    let (_, rows) = picker_box(&mut app);
    assert_eq!(
        rows[0],
        "A curious human.",
        "the text from the content's left edge, no pane beside it:\n{}",
        rows.join("\n")
    );
    assert!(rows[1..].iter().all(String::is_empty), "nothing else in the box:\n{}", rows.join("\n"));
    assert_eq!(footer(&mut app), KEYS);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(written(&mut app).text(), "A curious human.", "tab types nothing");
    ctrl(&mut app, 's');
    assert!(on_rows(&mut app));
    assert_eq!(box_title(&mut app), "Settings", "the panes back");
}

#[test]
fn a_refused_save_keeps_the_editor_open_with_the_reason_in_the_footer() {
    let (mut app, _events) = start("text-refusal");
    open_description(&mut app, "Me.");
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

#[test]
fn esc_clears_a_selection_then_closes_or_asks_over_changes() {
    let (mut app, _events) = start("text-esc");
    open_description(&mut app, "Me.");
    ctrl(&mut app, 'a');
    assert_eq!(footer(&mut app), SELECTED_KEYS);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((selected(&mut app), footer(&mut app)), (None, KEYS.to_owned()), "esc clears the selection first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "unchanged, esc closes");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Esc]);
    assert!(on_rows(&mut app), "typed back to the saved text is unchanged");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Esc]);
    let answers = ANSWERS.map(str::to_owned).to_vec();
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(CLOSING.to_owned()), answers));
    assert_eq!(highlighted(&app).as_deref(), Some("Discard and close"));
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back");
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && written(&mut app).text() == "Me.x", "esc goes back to the text");
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    assert!(popup(&app).is_none() && written(&mut app).text() == "Me.x", "cancel goes back to the text");
    press(&mut app, &[KeyCode::Esc, KeyCode::Enter]);
    assert!(on_rows(&mut app) && description(&app) == "Me.", "discard closes unsaved");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "y");
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab, KeyCode::Enter]);
    assert!(on_rows(&mut app) && description(&app) == "Me.y", "save then close");
}

#[test]
fn the_text_editor_moves_and_selects_by_line_whole_text_and_screen() {
    let (mut app, _events) = start("text-moves");
    let text: String = (0..40).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    open_description(&mut app, &text);
    draw(&mut app, 120, 30);
    let visible = usize::from(app.box_content().0.height);
    assert_eq!(cursor(&mut app), text.len(), "the cursor starts at the end");
    let shift = KeyModifiers::SHIFT;
    let control = KeyModifiers::CONTROL;
    chord(&mut app, KeyCode::Home, shift);
    assert_eq!(selected(&mut app).as_deref(), Some("line 39"), "shift+home selects to the line's start");
    chord(&mut app, KeyCode::Home, control);
    assert_eq!((cursor(&mut app), selected(&mut app)), (0, None), "ctrl+home goes to the text's start");
    chord(&mut app, KeyCode::End, shift);
    assert_eq!(selected(&mut app).as_deref(), Some("line 0"), "shift+end selects to the line's end");
    chord(&mut app, KeyCode::End, control | shift);
    assert_eq!(selected(&mut app), Some(text.clone()), "ctrl+shift+end selects to the text's end");
    press(&mut app, &[KeyCode::Home]);
    assert_eq!((cursor(&mut app), selected(&mut app)), (text.len() - "line 39".len(), None));
    chord(&mut app, KeyCode::Home, control | shift);
    assert_eq!(selected(&mut app).map(|text| text.len()), Some(text.len() - "line 39".len()));
    draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 120, 30);
    assert_eq!((line(&mut app), written(&mut app).offset), (visible, visible), "a screen down, text and cursor");
    chord(&mut app, KeyCode::PageDown, shift);
    let rows = selected(&mut app).unwrap().matches('\n').count();
    assert_eq!((line(&mut app), rows), (2 * visible, visible), "shift extends a screen of rows");
    press(&mut app, &[KeyCode::PageUp]);
    assert_eq!((line(&mut app), selected(&mut app)), (visible, None));
    press(&mut app, &[KeyCode::PageUp, KeyCode::PageUp]);
    assert_eq!(cursor(&mut app), 0, "the first row's page up goes to the start");
    chord(&mut app, KeyCode::End, control);
    press(&mut app, &[KeyCode::Home, KeyCode::PageDown]);
    assert_eq!(cursor(&mut app), text.len(), "the last row's page down goes to the end");
}

#[test]
fn the_text_editor_undoes_pastes_copies_and_cuts() {
    let (mut app, _events) = start("text-edits");
    open_description(&mut app, "Me. Hi");
    type_text(&mut app, "!");
    ctrl(&mut app, 'u');
    assert_eq!(written(&mut app).text(), "Me. Hi", "ctrl+u undoes");
    ctrl(&mut app, 'r');
    assert_eq!(written(&mut app).text(), "Me. Hi!", "ctrl+r redoes");
    app.handle_input(Event::Paste("\r\none\rtwo".to_owned()));
    assert_eq!(written(&mut app).text(), "Me. Hi!\none\ntwo", "a paste's line breaks are newlines");
    ctrl(&mut app, 'u');
    assert_eq!(written(&mut app).text(), "Me. Hi!", "a paste is one step");
    chord(&mut app, KeyCode::Left, KeyModifiers::SHIFT | KeyModifiers::CONTROL);
    ctrl(&mut app, 'c');
    assert_eq!((app.output.pop(), selected(&mut app)), (Some(clipboard::copy("Hi!")), None), "copied");
    chord(&mut app, KeyCode::Home, KeyModifiers::SHIFT);
    ctrl(&mut app, 'x');
    assert_eq!(app.output.pop(), Some(clipboard::copy("Me. ")), "cut");
    assert_eq!(written(&mut app).text(), "Hi!");
    ctrl(&mut app, 'u');
    assert_eq!(written(&mut app).text(), "Me. Hi!", "a cut is one step");
    ctrl(&mut app, 'x');
    assert!(app.output.is_empty() && written(&mut app).text() == "Me. Hi!", "nothing to cut, nothing cut");
}

#[test]
fn the_mouse_places_selects_and_scrolls_in_the_text_editor() {
    let (mut app, _events) = start("text-mouse");
    let text: String = (0..40).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    open_description(&mut app, &text);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    draw(&mut app, 120, 30);
    let window = app.box_content().0;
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
    ctrl(&mut app, 'u');
    assert!(written(&mut app).text().contains("\nx\n"), "the scroll ended the typing's step");
}

#[test]
fn every_text_area_opens_the_editor_under_its_name() {
    let (mut app, _events) = start("text-fields");
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &Map::new()).unwrap();
    new_chat(&mut app);
    let opens = |app: &mut App, label: &str, nth: usize| {
        select_row(app, label, nth);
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
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    assert_eq!(opens(&mut app, "Grammar", 0), "Grammar");
    open_category(&mut app, Category::Prompt);
    assert_eq!(opens(&mut app, "System prompt", 0), "System prompt");
    open_category(&mut app, Category::Participants);
    let titles = [opens(&mut app, "Description", 0), opens(&mut app, "Description", 1)];
    assert_eq!(titles, ["Persona description", "Character description"]);
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/library");
    let library_fields = [
        (Kind::TextCompletions, "Grammar", 0, "Grammar"),
        (Kind::SystemPrompt, "System prompt", 1, "System prompt"),
        (Kind::InstructTemplate, "User filler message", 0, "User filler message"),
        (Kind::InstructTemplate, "User prefix", 0, "inline"),
        (Kind::Persona, "Description", 0, "Persona description"),
        (Kind::Persona, "Name", 0, "inline"),
        (Kind::Character, "Description", 0, "Character description"),
        (Kind::Character, "Personality", 0, "Personality"),
        (Kind::Character, "Scenario", 0, "Scenario"),
    ];
    for (kind, label, nth, title) in library_fields {
        highlight_kind(&mut app, kind);
        assert_eq!(opens(&mut app, label, nth), title, "{kind:?} {label}");
    }
}
