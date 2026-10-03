use super::*;

#[test]
fn the_library_lists_the_kinds_over_the_item_s_rows() {
    let (mut app, _events) = start("library-box");
    command(&mut app, "/library");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "Library");
    let kinds: Vec<&str> =
        (rows.iter().take(8)).map(|row| row.split('│').next().unwrap().trim_start_matches('❯').trim()).collect();
    assert_eq!(
        kinds,
        [
            "Connection presets",
            "Sampler presets (chat)",
            "Sampler presets (text)",
            "System prompts",
            "Context templates",
            "Instruct templates",
            "Personas",
            "Characters",
        ],
        "the kinds in order"
    );
    let right: Vec<&str> = (rows.iter()).filter_map(|row| row.split('│').nth(1)).collect();
    assert!(
        right[0].starts_with("  Connection preset ") && right[0].ends_with(" Local"),
        "the row naming the item shown, where a heading's text starts: {:?}",
        right[0]
    );
    assert_eq!(right[1..3], ["", "  Route"], "a blank line under the item row, then a group heading");
    assert!(
        right[3].starts_with("    Provider ") && right[3].ends_with(" KoboldCPP"),
        "the item's fields, each its display text, two blanks in from a heading:\n{}",
        right.join("\n")
    );
    let blank = 4 + (right[4..].iter()).position(|row| row.is_empty()).unwrap();
    let next = right[blank + 1].strip_prefix("  ").unwrap();
    assert!(
        !next.starts_with(' ') && right[blank + 2].starts_with("    ") && !right[blank + 2].starts_with("     "),
        "a blank line over the next group's heading, its rows two blanks in:\n{}",
        right.join("\n")
    );
    press(&mut app, &[KeyCode::Right]);
    assert!(drawn_rows(&mut app)[0].starts_with("❯ Connection preset "), "the chevron's blank alone");
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    let labels: Vec<String> = (library(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert!(
        labels.contains(&"Account".to_owned()) && !labels.iter().any(|row| row == "API key" || row == "Credential"),
        "an account row, no key or credential row"
    );
    select_row(&mut app, "Port", 0);
    assert!(drawn_rows(&mut app).iter().any(|row| row.starts_with("❯   Port ")), "a group member highlighted");
    assert!(note_row(&mut app).starts_with("min 1 · max 65535"), "the field's note in the description rows");
    let before = (library(&mut app).category, library(&mut app).cursor);
    for c in "qhjklnirxm".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(on_rows(&mut app), "{c} asks nothing");
    }
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))), "q closes nothing");
    assert_eq!((library(&mut app).category, library(&mut app).cursor), before, "no letter moves");
    highlight_kind(&mut app, Kind::Persona);
    press(&mut app, &[KeyCode::Down]);
    let drawn = drawn_rows(&mut app);
    assert!(drawn[0].starts_with("  Persona ") && drawn[1].is_empty(), "{}", drawn.join("\n"));
    assert!(
        drawn[2].starts_with("❯ ") && !drawn[2].starts_with("❯  "),
        "↓ skips the blank line to a sibling in the item row's column:\n{}",
        drawn.join("\n")
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_item_row_chooses_the_item_shown_in_place() {
    let (mut app, _events) = start("library-items");
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    (app.runtime).save_library_object(Kind::Connection, None, "Router", values.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(library(&mut app).current().unwrap().label, "Connection preset");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Local", "Router"]);
    assert_eq!(box_list(&mut app).cursor, 0, "on the item shown");
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Local", "esc chooses nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Router");
    assert!(on_rows(&mut app) && shown(&mut app) == "Router");
    assert!((library(&mut app).rows.iter()).any(|row| row.label == "Model"), "the chosen item's fields");
    press(&mut app, &[KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right]);
    assert_eq!(shown(&mut app), "Router", "each kind keeps the item it shows");
}

#[test]
fn the_library_refuses_a_value_as_the_settings_box_does() {
    let (mut app, _events) = start("library-refusal");
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &Map::new()).unwrap();
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    set_field(&mut app, "Top A", 0, "5");
    let settings = refused(&mut app).expect("the settings box refuses it");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::TextCompletions);
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(shown(&mut app), "Cold");
    set_field(&mut app, "Top A", 0, "5");
    assert_eq!(refused(&mut app), Some(settings), "the library row's refusal");
}

#[test]
fn a_list_reads_the_same_in_every_row_and_note() {
    let router = json!({"name": "Router", "provider": "openrouter", "protocol": "chat_completions",
        "model_providers": ["cerebras", "stepfun"]});
    let (mut app, _events) = launch_on(runtime_with("list-display", json!({"connection_presets": [router]})));
    press(&mut app, &[KeyCode::Esc]);
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Router · OpenRouter · Chat Completions");
    let shown = "cerebras, stepfun";
    assert_eq!(value_of(&mut app, "Model providers", 0), (shown.to_owned(), false));
    select_row(&mut app, "Model providers", 0);
    run_act(&mut app, "Remove cerebras");
    run_act(&mut app, "Remove stepfun");
    assert_eq!(value_of(&mut app, "Model providers", 0), ("Any provider".to_owned(), true));
    let note = with_row(&mut app, "Model providers", 0, |row| row.note.clone());
    assert_eq!(note, Some(format!("Inherits: {shown}")), "the inherited list");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/library");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, shown, "the library row");
    select_row(&mut app, "Model providers", 0);
    run_act(&mut app, "Remove cerebras");
    assert!(on_rows(&mut app), "a removal closes the menu");
    run_act(&mut app, "Remove stepfun");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

#[test]
fn the_item_row_s_actions_open_in_a_popup() {
    let (mut app, _events) = start("library-toolbar");
    errors_naming("");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    assert_eq!(acts(&mut app), ["New", "Rename", "Delete"], "no Import card but on the characters");
    run_act(&mut app, "New");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("New persona".to_owned()), Some(String::new())));
    assert_eq!(footer(&mut app), "enter: save, esc: back");
    type_text(&mut app, "Ada");
    press(&mut app, &[KeyCode::Enter]);
    assert!(refused(&mut app).is_some(), "the name is taken");
    assert_eq!(field_text(&app).as_deref(), Some("Ada"), "the field stays open until a name is taken");
    erase(&mut app);
    type_text(&mut app, "Bob");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && on_rows(&mut app) && shown(&mut app) == "Bob", "the new item shown");
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Bob".to_owned())), "the name");
    erase(&mut app);
    type_text(&mut app, "Robert");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Robert");
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ITEM, Some("Robert"));
    assert_ne!(note_row(&mut app), "Robert", "the line lives in the popup");
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Robert", "enter on keep keeps it");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) != "Robert", "the first item shown");
    highlight_kind(&mut app, Kind::Character);
    assert_eq!(acts(&mut app), ["New", "Import card", "Rename", "Delete"]);
    run_act(&mut app, "Import card");
    assert_eq!(asked(&app), (Some("Import card".to_owned()), Some(CARD_PATH.to_owned()), Vec::new()));
    assert_eq!(footer(&mut app), "enter: give, esc: back");
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!((failure(&mut app), field_text(&app)), (None, Some(" ".to_owned())), "an empty path does nothing");
    erase(&mut app);
    let card = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/library-toolbar/card.json");
    let directory = card.parent().unwrap().to_str().unwrap().to_owned();
    for path in ["/nonexistent/card.png", &directory] {
        type_text(&mut app, path);
        press(&mut app, &[KeyCode::Enter]);
        let refusal = format!("No card file at {path}.");
        assert_eq!(refused(&mut app), Some(refusal.clone()), "a path naming no file is the user's to fix");
        assert_eq!(errors_naming(&refusal), 0, "a refusal is not logged");
        assert_eq!(field_text(&app).as_deref(), Some(path), "the field stays open with its text");
        erase(&mut app);
    }
    fs::write(&card, "{}").unwrap();
    fs::set_permissions(&card, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    type_text(&mut app, card.to_str().unwrap());
    press(&mut app, &[KeyCode::Enter]);
    let unreadable = failure(&mut app).expect("a file that cannot be read fails");
    assert!(unreadable.starts_with(card.to_str().unwrap()), "{unreadable}");
    assert_eq!(errors_naming(&unreadable), 1, "a failure is logged once");
    fs::remove_file(&card).unwrap();
    fs::write(&card, r#"{"name": "Nova", "description": "A star."}"#).unwrap();
    erase(&mut app);
    type_text(&mut app, card.to_str().unwrap());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(take_report(&mut app), None, "no success is reported");
    assert!(on_rows(&mut app) && shown(&mut app) == "Nova", "the imported card shown");
}

#[test]
fn an_empty_kind_reads_two_lines_over_its_new_item() {
    let (mut app, _events) = start("library-empty");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::ChatCompletions);
    let (_, rows) = picker_box(&mut app);
    let right: Vec<&str> = (rows.iter().take(4)).map(|row| row.split('│').nth(1).unwrap().trim_end()).collect();
    let (heading, empty) = ("  No sampler presets (chat)", format!("  {EMPTY}"));
    assert_eq!(
        right,
        [heading, &empty, "", &format!("❯ {NEW_ITEM}")],
        "New item in the heading column, after a blank line"
    );
    assert_eq!(acts(&mut app), ["New"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).0.as_deref(), Some("New sampler preset"), "enter runs the only action");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes a field with no menu behind it");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Warm");
    assert_eq!(
        library(&mut app).current().unwrap().label,
        "Sampler preset",
        "the item row, the highlight kept on the first row"
    );
    assert_hides(&mut app, EMPTY);
}

#[test]
fn a_character_s_greetings_are_checkboxes_edited_in_place() {
    let (mut app, _events) = start("greeting-checkboxes");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    library(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(value_of(&mut app, "Greetings", 0).0, "2 of 2 enabled");
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Greetings ")).unwrap();
    assert_eq!(drawn[at + 1..at + 4], ["    [x] Hi.", "    [x] Hello.", "    [ ]"], "{}", drawn.join("\n"));
    let greetings = |app: &mut App| {
        let config = app.runtime.config();
        let aria = config.characters.iter().find(|character| character.name == "Aria").unwrap();
        aria.greetings.iter().map(|greeting| (greeting.text.clone(), greeting.enabled)).collect::<Vec<_>>()
    };
    let greeting = |text: &str, enabled| (text.to_owned(), enabled);
    select_row(&mut app, "Greetings", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hi.", false), greeting("Hello.", true)]);
    assert_eq!(acts(&mut app), ["Edit text", "Delete"]);
    run_act(&mut app, "Edit text");
    replace(&mut app, "Howdy.");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    assert_eq!(greetings(&mut app)[0], greeting("Howdy.", false));
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ENTRY, Some("Howdy."));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app).len(), 2, "keep is the answer shown first");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true)]);
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some(""), "the blank last sub-row");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("", true)], "a blank enabled greeting");
    assert!(matches!(board_mode(&mut app), BoardMode::Edit(_)), "its text open");
    type_text(&mut app, "Welcome.");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("Welcome.", true)]);
}
