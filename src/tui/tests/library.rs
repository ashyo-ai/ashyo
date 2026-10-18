use ashyo::config::{CharacterFilter, GenerationType, LoreEntry, LorePosition, SelectiveLogic};
use ashyo::view::{ADD_LORE_BOOK, NEW_EXAMPLE};

use super::*;

#[test]
fn the_library_lists_the_kinds_over_the_item_s_rows() {
    let (mut app, _events) = start("library-box");
    command(&mut app, "/library");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, "Library");
    let kinds: Vec<&str> =
        (rows.iter().take(9)).map(|row| row.split('│').next().unwrap().trim_start_matches('❯').trim()).collect();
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
            "Lore books",
        ],
        "the kinds in order"
    );
    let right: Vec<&str> = (rows.iter()).filter_map(|row| row.split('│').nth(1)).collect();
    assert!(
        right[0].starts_with("  Connection preset ") && right[0].ends_with(" Local"),
        "the row naming the item shown, where a heading's text starts: {:?}",
        right[0]
    );
    assert!(right[3].ends_with(" KoboldCPP"), "the Provider row ends in its display text:\n{}", right.join("\n"));
    press(&mut app, &[KeyCode::Right]);
    assert!(drawn_rows(&mut app)[0].starts_with("❯ Connection preset "), "the chevron's blank alone");
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    let labels: Vec<String> = (board(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert!(
        labels.contains(&"Account".to_owned()) && !labels.iter().any(|row| row == "API key" || row == "Credential"),
        "an account row, no key or credential row"
    );
    select_row(&mut app, "Port", 0);
    assert!(note_row(&mut app).starts_with("min 1 · max 65535"), "the field's note in the description rows");
    let before = (board(&mut app).category, board(&mut app).cursor);
    for c in "qhjklnirxm".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(on_rows(&mut app), "{c} asks nothing");
    }
    assert!(app.boxes.last().and_then(content::<Library>).is_some(), "q closes nothing");
    assert_eq!((board(&mut app).category, board(&mut app).cursor), before, "no letter moves");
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
    assert_eq!(board(&mut app).current().unwrap().label, "Connection preset");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Local", "Router"]);
    assert_eq!(box_list(&mut app).cursor, 0, "on the item shown");
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Local", "esc chooses nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Router");
    assert!(on_rows(&mut app) && shown(&mut app) == "Router");
    assert!((board(&mut app).rows.iter()).any(|row| row.label == "Model"), "the chosen item's fields");
    press(&mut app, &[KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right]);
    assert_eq!(shown(&mut app), "Router", "each kind keeps the item it shows");
}

#[test]
fn a_connection_preset_s_model_provider_and_account_rows_list_in_place() {
    let (mut app, _events) = start("library-lists");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    app.list_model_providers = Arc::new(|_, _| Ok(listed_providers()));
    stage_stub_account(&app.runtime);
    app.runtime.add_account(openrouter::KEY, "Work").unwrap();
    let values = json!({"provider": "openrouter", "protocol": "chat_completions", "account": STUB_ACCOUNT});
    (app.runtime).save_library_object(Kind::Connection, None, "Router", values.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    pick(&mut app, "Connection preset", 0, "Router");
    pick(&mut app, "Model", 0, "Auto Router");
    assert_eq!(value_of(&mut app, "Model", 0).0, "openrouter/auto", "the preset's models, with no chat open");
    pick(&mut app, "Model providers", 0, "Chutes · chutes");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "chutes");
    pick(&mut app, "Account", 0, "Work");
    assert_eq!(value_of(&mut app, "Account", 0).0, "Work");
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
}

#[test]
fn the_item_row_s_actions_open_in_a_popup() {
    let (mut app, _events) = start("library-toolbar");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    assert_eq!(acts(&mut app), ["New", "Import", "Export", "Rename", "Delete"]);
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
    set_field(&mut app, "Name", 0, " ");
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED));
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Persona", 0);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ITEM, Some("Robert"));
    assert_ne!(note_row(&mut app), "Robert", "the line lives in the popup");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) != "Robert", "the first item shown");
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
    assert_eq!(acts(&mut app), ["New", "Import"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).0.as_deref(), Some("New sampler preset"), "enter runs the only action");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes a field with no menu behind it");
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Warm");
    assert_eq!(
        board(&mut app).current().unwrap().label,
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
    board(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    press(&mut app, &[KeyCode::Right]);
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
    run_act(&mut app, "Edit text");
    replace(&mut app, "Howdy.");
    ctrl(&mut app, 's');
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
    assert_eq!(footer(&mut app), "enter: change, esc: close");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("", true)], "a blank enabled greeting");
    assert_eq!(written(&mut app).text(), "", "its text open");
    app.handle_input(Event::Paste("Wel".to_owned()));
    type_text(&mut app, "come.");
    ctrl(&mut app, 's');
    assert_eq!(greetings(&mut app), [greeting("Hello.", true), greeting("Welcome.", true)]);
}

#[test]
fn a_character_s_examples_are_entries_each_edited_whole_in_the_text_editor() {
    let (mut app, _events) = start("example-entries");
    let examples = json!({"example_messages": ["A: One.\nB: Two."]});
    app.runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", examples.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    board(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Example messages ")).unwrap();
    assert_eq!(drawn[at + 1..at + 3], ["    A: One. B: Two.", &format!("    {NEW_EXAMPLE}")], "{}", drawn.join("\n"));
    let buffer = draw(&mut app, 120, 30);
    let y = row_of(&buffer, NEW_EXAMPLE);
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), NEW_EXAMPLE), y), P.muted, "the add row reads muted");
    let examples = |app: &mut App| {
        let config = app.runtime.config();
        config.characters.iter().find(|character| character.name == "Aria").unwrap().example_messages.clone()
    };
    select_row(&mut app, "Example messages", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app), "the list's own row opens nothing");
    assert_eq!(footer(&mut app), "← →: switch pane, esc: close");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!((box_title(&mut app), written(&mut app).text()), ("Example 1".to_owned(), "A: One.\nB: Two."));
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "C: Three.");
    ctrl(&mut app, 's');
    let whole = "A: One.\nB: Two.\nC: Three.";
    assert_eq!(examples(&mut app), [whole], "a multi-line example saved whole");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(examples(&mut app), [whole, ""], "the add row adds a blank example");
    assert_eq!((box_title(&mut app), written(&mut app).text()), ("Example 2".to_owned(), ""), "its text open");
}

#[test]
fn a_lore_book_s_entries_are_checkboxes_each_edited_on_a_board_of_its_own() {
    let (mut app, _events) = start("lore-board");
    let entries = json!({"entries": [{"comment": "The mill", "keys": ["mill"]}]});
    app.runtime.save_library_object(Kind::LoreBook, None, "World", entries.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::LoreBook);
    let entries = |app: &mut App| app.runtime.config().lore_book("World").unwrap().entries.clone();
    select_row(&mut app, "Entries", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(!entries(&mut app)[0].enabled, "enter flips the entry's checkbox");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let fresh = LoreEntry { uid: 1, ..LoreEntry::default() };
    assert_eq!(entries(&mut app)[1], fresh, "a new entry with the new-entry values and the next uid");
    assert_eq!(board(&mut app).rows[0].label, "Entry 2", "its board open");
    assert_eq!(board(&mut app).current().unwrap().label, "Comment", "on its first field");
    assert_eq!(footer(&mut app), "enter: change, esc: back");
    set_field(&mut app, "Comment", 0, "Dragons");
    set_field(&mut app, "Keys", 0, "dragon, /wyrms?/i");
    set_field(&mut app, "Priority", 0, "7");
    select_row(&mut app, "Constant", 0);
    press(&mut app, &[KeyCode::Enter]);
    pick(&mut app, "Position", 0, "After character");
    write_field(&mut app, "Content", 0, "Dragons nest on the ridge.");
    let dragons = LoreEntry {
        uid: 1,
        comment: "Dragons".to_owned(),
        keys: vec!["dragon".to_owned(), "/wyrms?/i".to_owned()],
        constant: true,
        priority: Some(7),
        position: LorePosition::AfterChar,
        content: "Dragons nest on the ridge.".to_owned(),
        ..LoreEntry::default()
    };
    assert_eq!(entries(&mut app)[1], dragons);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("Dragons"), "esc goes back to the book, on the entry's row");
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    run_act(&mut app, "Move up");
    assert_eq!(entries(&mut app)[0], dragons);
    run_act(&mut app, "Edit");
    assert_eq!(value_of(&mut app, "Comment", 0).0, "Dragons", "the moved entry's board");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn an_entry_s_matching_rows_pick_check_and_list_its_options() {
    let (mut app, _events) = start("lore-matching");
    let entries = json!({"entries": [{"keys": ["mill"]}]});
    app.runtime.save_library_object(Kind::LoreBook, None, "World", entries.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::LoreBook);
    select_row(&mut app, "Entries", 0);
    press(&mut app, &[KeyCode::Down]);
    run_act(&mut app, "Edit");
    let entry = |app: &mut App| app.runtime.config().lore_book("World").unwrap().entries[0].clone();
    select_row(&mut app, "Selective", 0);
    press(&mut app, &[KeyCode::Enter]);
    pick(&mut app, "Secondary logic", 0, "Not all secondary keys");
    select_row(&mut app, "Match whole words", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Default", "Yes", "No"]);
    choose(&mut app, "No");
    set_field(&mut app, "Scan depth", 0, "4");
    assert_eq!(
        with_row(&mut app, "Scan depth", 0, |row| row.note.clone()).as_deref(),
        Some("min 0 · max 1000 · step 1")
    );
    select_row(&mut app, "Characters", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Aria", "Assistant"], "every character");
    choose(&mut app, "Aria");
    select_row(&mut app, "Exclude listed characters", 0);
    press(&mut app, &[KeyCode::Enter]);
    select_row(&mut app, "Generation types", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    let matching = LoreEntry {
        keys: vec!["mill".to_owned()],
        selective: true,
        selective_logic: SelectiveLogic::NotAll,
        match_whole_words: Some(false),
        scan_depth: Some(4),
        character_filter: CharacterFilter { names: vec!["Aria".to_owned()], exclude: true },
        triggers: vec![GenerationType::Send, GenerationType::Sysgen],
        ..LoreEntry::default()
    };
    assert_eq!(entry(&mut app), matching);
}

#[test]
fn a_character_s_lore_books_are_added_from_the_books_moved_and_removed() {
    let (mut app, _events) = start("character-books");
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    assert_eq!(value_of(&mut app, "Lore books", 0).0, "None", "a persona lists books too");
    highlight_kind(&mut app, Kind::Character);
    select_row(&mut app, "Lore books", 0);
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some(ADD_LORE_BOOK));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(footer(&mut app), "enter: add, esc: back");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, NOTHING_TO_ADD);
    press(&mut app, &[KeyCode::Esc]);
    for name in ["World", "Kingdoms"] {
        app.runtime.save_library_object(Kind::LoreBook, None, name, &Map::new()).unwrap();
    }
    app.refresh();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Kingdoms", "World"]);
    choose(&mut app, "World");
    let books = |app: &mut App| {
        let name = shown(app);
        let config = app.runtime.config();
        config.characters.iter().find(|character| character.name == name).unwrap().lore_books.clone()
    };
    assert_eq!(books(&mut app), ["World"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("World"), "on the book added");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Kingdoms"], "a listed book is not offered again");
    choose(&mut app, "Kingdoms");
    assert_eq!(books(&mut app), ["World", "Kingdoms"]);
    assert_eq!(value_of(&mut app, "Lore books", 0).0, "2 books");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).2, ["Move up", "Remove"], "enter on a book opens its actions");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(books(&mut app), ["Kingdoms", "World"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("Kingdoms"), "the highlight follows the book moved");
    run_act(&mut app, "Remove");
    assert_eq!(books(&mut app), ["World"], "removed without a question");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn only_the_parent_of_checkbox_rows_carries_their_field() {
    use super::super::field::Row;
    use ashyo::view::ListEntry;
    let entry = ListEntry {
        index: None,
        checkbox: String::new(),
        text: String::new(),
        title: String::new(),
        locked: false,
        actions: Vec::new(),
    };
    let field = Field::new(Target::GlobalBans, Control::TextList, json!(["Hi."]));
    let rows = Row::field("Greetings", "", field.clone()).with_entries(&[entry.clone(), entry]);
    assert_eq!(rows.into_iter().map(|row| row.field).collect::<Vec<_>>(), [Some(field), None, None]);
}
