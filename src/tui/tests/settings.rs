use super::*;

#[test]
fn field_values_parse_as_their_control_edits_them() {
    let number =
        |integer| Field::new(Target::Sampler("top_k"), Control::Number, json!(40)).integer(integer, None, None, None);
    assert_eq!(number(true).text(), "40");
    assert_eq!(number(true).parse(" 12 "), Ok(json!(12)));
    assert!(number(true).admits('-', 0, ""), "an integer no bound keeps from zero is signed");
    assert_eq!(number(true).parse(""), Ok(json!(null)));
    assert_eq!(number(true).parse("1.5"), Err("\"1.5\" is not a number.".to_owned()));
    assert_eq!(number(false).parse("1.5"), Ok(json!(1.5)));
    let list = Field::new(Target::GlobalBans, Control::BannedTokens, json!(["a", "b"]));
    assert_eq!(list.text(), "a\nb");
    assert_eq!(list.parse("a\n\n c \n"), Ok(json!(["a", "c"])));
    let order = Field::new(Target::Sampler("sampler_order"), Control::Orderable, json!([1, 0]));
    assert_eq!(order.parse("[0, 1]"), Ok(json!([0, 1])));
    assert!(order.parse("[0,").is_err());
    let bias = Field::new(Target::Sampler("logit_bias"), Control::Json, json!({"1": 5}));
    assert_eq!(bias.parse(" \n"), Ok(json!(null)), "a cleared JSON field is unset");
    let secret = Field::new(Target::Connection("api_key"), Control::Secret, json!(null));
    assert_eq!(secret.text(), "");
    assert_eq!(secret.parse("k"), Ok(json!("k")));
}

#[test]
fn a_number_steps_on_its_grid_within_its_limits() {
    let port = Field::new(Target::Connection("port"), Control::Number, json!(5001)).integer(
        true,
        Some(Number::Integer(1)),
        Some(Number::Integer(65535)),
        Some(Number::Integer(1)),
    );
    let top_p = Field::new(Target::Sampler("top_p"), Control::Number, json!(1.0)).integer(
        false,
        Some(Number::Real(0.0)),
        Some(Number::Real(1.0)),
        Some(Number::Real(0.01)),
    );
    for (field, text, up, stepped, why) in [
        (&port, "65535", true, Some("65535"), "an integer stops at its max"),
        (&top_p, "0.7", true, Some("0.71"), "a real steps up"),
        (&top_p, "0.705", true, Some("0.71"), "off the grid snaps up to it"),
        (&top_p, "0.705", false, Some("0.70"), "off the grid snaps down to it"),
        (&top_p, "0.005", false, Some("0.00"), "a real stops at its min"),
        (&top_p, "0.00", false, Some("0.00"), "a real stays at its min"),
        (&top_p, "", true, None, "nothing steps to nothing"),
        (&top_p, "", false, None, "nothing steps to nothing"),
        (&top_p, "abc", true, None, "garbage steps to nothing"),
        (&top_p, "abc", false, None, "garbage steps to nothing"),
    ] {
        assert_eq!(field.stepped(text, up).as_deref(), stepped, "{text:?}: {why}");
    }
}

#[test]
fn a_first_start_opens_the_connection_settings_over_the_picker() {
    let (mut app, _events) = launch_on(runtime_with("first-run", None));
    assert!(matches!(app.boxes[..], [Surface::Picker(_), Surface::Board(_)]), "Settings over the picker");
    assert_eq!(settings_category(&mut app), Category::Connection);
    assert_eq!(settings(&mut app).chat_id, None, "the defaults for new chats");
    assert_shows(&mut app, FIRST_RUN);
    app.report(Report::Notice("Saved.".to_owned()));
    assert_hides(&mut app, FIRST_RUN);
    press(&mut app, &[KeyCode::Right]);
    assert_shows(&mut app, FIRST_RUN);
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]), "esc closes Settings onto the picker");
    assert_hides(&mut app, FIRST_RUN);
}

#[test]
fn the_settings_box_draws_its_lists_over_the_settings_rows() {
    let (mut app, _events) = start("settings-box");
    let id = new_chat(&mut app);
    command(&mut app, "/settings");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, SETTINGS);
    assert!(rows[0].starts_with("❯ Appearance    │  ") && rows[1].starts_with("  Connection    │"), "{rows:?}");
    let buffer = draw(&mut app, 36, 30);
    let (_, _, window) = app.box_areas();
    assert_eq!(
        (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│"),
        Some(window.x + 10),
        "at an odd content width too narrow for the longest category, the divider sits at half the content"
    );
    let theme = rows[0].split('│').nth(1).unwrap().trim_end();
    assert!(
        theme.starts_with("  Theme colors ") && theme.ends_with(" Blue Graphite"),
        "the name left, the value right, no chevron off focus: {theme:?}"
    );
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Choose the color scheme.", "← →: switch pane, esc: close"],
        "the row's note between the rule and the keys"
    );
    let lists = app.box_content().0.height;
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = app.box_areas();
    assert_eq!(fg_at(&buffer, window.x + 2, window.y + 2), P.muted, "Samplers inert without a protocol");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(settings_category(&mut app), Category::Prompt, "the highlight steps over the inert Samplers");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(settings_category(&mut app), Category::Connection);
    let (_, rows) = picker_box(&mut app);
    assert!(
        rows[0].contains("│  No unsaved changes.") && rows[1].ends_with('│') && rows[2].contains("│  Preset"),
        "the status, a blank line, and the heading: {rows:?}"
    );
    assert!(rows[3].contains("  Preset") && rows[3].ends_with("None"));
    press(&mut app, &[KeyCode::Right]);
    let rows = picker_box(&mut app).1;
    assert!(
        rows[1].starts_with("  Connection    │") && rows[3].contains("│❯   Preset"),
        "the chevron moved to the rows: {rows:?}"
    );
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["enter: change, tab: actions, esc: close"],
        "a row with no note: the rule and the keys alone"
    );
    assert_eq!(app.box_content().0.height, lists + 1, "the lists grow into the note's row");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(board(&mut app).current().unwrap().label, "Connection", "headings are stepped over");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(board(&mut app).current().unwrap().label, "Connection", "the last row stops");
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let buffer = draw(&mut app, 80, 24);
    let (_, _, window) = app.box_areas();
    assert!(board(&mut app).rows.len() + 2 > usize::from(app.box_content().0.height), "the rows overflow");
    let lined = LINED_ROWS.with(Cell::get);
    draw(&mut app, 80, 24);
    let rows = board(&mut app).rows.len();
    assert_eq!(LINED_ROWS.with(Cell::get) - lined, rows, "an overflowing tab builds each row once a frame");
    let cursor = board(&mut app).cursor;
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 80, 24);
    assert!(board(&mut app).cursor == cursor && board(&mut app).offset > 0, "a page leaves the highlight");
    press(&mut app, &[KeyCode::PageUp]);
    draw(&mut app, 80, 24);
    assert_eq!(board(&mut app).offset, 0);
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 20, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(board(&mut app).offset, 3, "the wheel scrolls the rows under it");
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 1, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(
        (board(&mut app).offset, board(&mut app).category_offset),
        (3, 0),
        "the categories fit and do not scroll"
    );
    let bar = cells(&buffer, window.y, window.right() - 1, window.right());
    assert!(bar == "█" || bar == "│", "the rows' bar: {bar:?}");
    open_category(&mut app, Category::Samplers);
    app.runtime.update_chat_settings(&id, &settings_patch!(connection_preset: Some(None))).unwrap();
    app.refresh();
    assert_eq!(settings_category(&mut app), Category::Connection, "the highlight leaves a tab no longer offered");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_settings_rows_edit_values_and_manage_presets_in_place() {
    let (mut app, _events) = start("settings");
    let refused_in_footer = |app: &mut App, reason: &str| {
        assert_eq!(refused(app).as_deref(), Some(reason), "no notice");
        let buffer = draw(app, 120, 30);
        let below = app.box_content().1;
        let note = (below.y..below.bottom())
            .find(|&y| cells(&buffer, y, below.x, below.right()).trim_end() == reason)
            .unwrap_or_else(|| panic!("{reason:?} not in the footer's note rows"));
        assert_eq!(fg_at(&buffer, below.x, note), P.error);
        assert!(matches!(board_mode(app), BoardMode::Edit(_)), "the editor stays open");
    };
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Provider", 0).0, "No provider selected");
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["None", "Local · KoboldCPP · Text Completions"],
        "the options in place of the rows"
    );
    assert_eq!(box_list(&mut app).cursor, 0, "on the current one");
    choose(&mut app, "Local · KoboldCPP · Text Completions");
    assert!(failure(&mut app).is_none() && on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false), "the rows read the selection");
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["min 1 · max 65535 · step 1", "enter: save, esc: cancel"],
        "the row's note and the keys"
    );
    replace(&mut app, "70000");
    press(&mut app, &[KeyCode::Enter]);
    let range = "Port must be between 1 and 65535.";
    refused_in_footer(&mut app, range);
    type_text(&mut app, "1");
    assert_eq!(note_row(&mut app), range, "typing keeps it");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1", "esc clears it");
    set_field(&mut app, "Port", 0, "5003");
    assert_eq!(value_of(&mut app, "Port", 0), ("5003".to_owned(), true));
    assert_shows(&mut app, "∗ Port");
    let buffer = draw(&mut app, 120, 30);
    let y = row_of(&buffer, "∗ Port");
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), "∗ Port"), y), P.warning, "the mark in the warning role");
    assert_shows(&mut app, "Inherits: 5002");
    assert_shows(&mut app, "1 unsaved change.");
    assert_eq!(acts(&mut app), ["Reset"]);
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Inherits: 5002 · min 1 · max 65535 · step 1", "↑↓: move, enter: choose, esc: back"],
        "the row's note kept under its menu, the keys the menu's"
    );
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert!(on_rows(&mut app), "an action that acts closes the menu");
    assert_shows(&mut app, "No unsaved changes.");
    assert_eq!(value_of(&mut app, "Port", 0), ("5002".to_owned(), false));
    open_category(&mut app, Category::Samplers);
    assert_shows(&mut app, "Preset (Text Completions)");
    set_field(&mut app, "Top P", 0, "9");
    assert!(refused(&mut app).is_some(), "out of range, as the runtime says");
    let BoardMode::Edit(editor) = &board(&mut app).mode else { panic!("the refused value stays in the field") };
    assert_eq!(editor.text(), "9");
    press(&mut app, &[KeyCode::Esc]);
    set_field(&mut app, "Temperature", 0, "1..2");
    refused_in_footer(&mut app, "\"1..2\" is not a number.");
    press(&mut app, &[KeyCode::Esc]);
    set_field(&mut app, "Temperature", 0, "0.7");
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), true));
    assert_shows(&mut app, "Default: 1.0");
    select_row(&mut app, "Preset", 0);
    assert_eq!(
        acts(&mut app),
        ["Save as", "Reset all", "Neutralize"],
        "no Save, Rename, or Delete with nothing selected"
    );
    run_act(&mut app, "Save as");
    assert_eq!(asked(&app), (Some("Save as".to_owned()), None, Vec::new()), "a name field");
    assert_eq!((field_text(&app).as_deref(), box_title(&mut app).as_str()), (Some("Untitled"), SETTINGS));
    assert_eq!(footer(&mut app), "enter: save, esc: back", "the field's keys");
    backs_to_menu(&mut app, "Save as");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "My ");
    chord(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
    type_text(&mut app, "!");
    assert_eq!(field_text(&app).as_deref(), Some("My Untitled!"), "the composer's keys move and edit");
    ctrl(&mut app, 'u');
    assert_eq!(field_text(&app).as_deref(), Some("My Untitled"), "undo");
    ctrl(&mut app, 'r');
    for (code, modifiers) in [
        (KeyCode::Tab, KeyModifiers::NONE),
        (KeyCode::BackTab, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        chord(&mut app, code, modifiers);
    }
    assert_eq!(
        field_text(&app).as_deref(),
        Some("My Untitled!"),
        "redo, and tab and the newline chords insert nothing"
    );
    erase(&mut app);
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED), "a name is required");
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ {NAME_REQUIRED}"));
    assert!(row(&buffer, at - 2).contains("╭─ Save as"), "under the field:\n{}", rows(&buffer).join("\n"));
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, at), NAME_REQUIRED), at), P.error);
    assert_eq!(field_text(&app).as_deref(), Some(" "), "the field stays open with its text");
    erase(&mut app);
    type_text(&mut app, "Warm");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.notice, Some(Report::Notice("Saved as Warm.".to_owned())));
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warm");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), false));
    set_field(&mut app, "Temperature", 0, "1.2");
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete", "Reset all", "Neutralize"]);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "None");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(highlighted(&app).as_deref(), Some("Save then switch"));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No unsaved changes.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Warm".to_owned())));
    type_text(&mut app, " with a much longer name");
    assert_eq!(box_at(&mut app, 80, 24).0, SETTINGS, "the title row never shows the typed name");
    erase(&mut app);
    type_text(&mut app, "Warmer");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warmer");
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete preset?", None);
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the confirmation's keys");
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == "Warmer", "enter on keep keeps it");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No saved presets.");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn each_control_edits_its_value_in_its_row() {
    let (mut app, _events) = start("settings-controls");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let before = value_of(&mut app, "Auto-update on connect", 0).0;
    select_row(&mut app, "Auto-update on connect", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_ne!(value_of(&mut app, "Auto-update on connect", 0).0, before, "a boolean flips");
    select_row(&mut app, "Address", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(footer(&mut app), "enter: save, esc: cancel");
    replace(&mut app, "127.0.0.2");
    assert!(
        picker_box(&mut app).1.iter().any(|row| row.contains("│❯   Address  127.0.0.2")),
        "the value edits in its row"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Address", 0).0, "127.0.0.1", "esc puts the value back");
    set_field(&mut app, "Address", 0, "127.0.0.2");
    assert_eq!(value_of(&mut app, "Address", 0), ("127.0.0.2".to_owned(), true), "a text saved");
    select_row(&mut app, "Protocol", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Text Completions"], "an enum's options, read on enter");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Banned tokens/strings", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "two");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Banned tokens/strings", 0).0, "one, two", "a list, one entry a line");
    press(&mut app, &[KeyCode::Enter]);
    ctrl(&mut app, 'a');
    app.handle_input(Event::Paste("three\rfour\r\nfive".to_owned()));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Banned tokens/strings", 0).0, "three, four, five", "a pasted break of any kind");
    set_field(&mut app, "Logit bias", 0, "{\"1\":");
    let refusal = refused(&mut app).unwrap();
    assert!(refusal.starts_with("Invalid JSON: "), "{refusal}");
    replace(&mut app, "{\"1\": -1}");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "JSON");
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Provider", 0, "OpenRouter");
    assert_eq!(value_of(&mut app, "Protocol", 0).0, "Chat Completions", "the provider's protocol follows");
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Reasoning effort", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        list_labels(&mut app),
        ["Unset", "none", "minimal", "low", "medium", "high", "xhigh"],
        "a nullable sampler's options, Unset first"
    );
    choose(&mut app, "high");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "high");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(box_list(&mut app).cursor, 5, "the highlight on the value");
    choose(&mut app, "Unset");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "Unset");
}

#[test]
fn each_sampler_group_is_its_heading_over_its_fields() {
    let (mut app, _events) = start("settings-sampler-groups");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    let (_, rows) = picker_box(&mut app);
    let rows: Vec<&str> = rows.iter().map(|row| row.split('│').nth(1).unwrap_or_default().trim()).collect();
    let at = rows.iter().position(|row| *row == "Output").unwrap_or_else(|| panic!("no heading: {rows:?}"));
    let labels: Vec<&str> = rows[at + 1..at + 3].iter().map(|row| row.split("  ").next().unwrap()).collect();
    assert_eq!(labels, ["Max length", "Seed"], "{rows:?}");
    assert_eq!(rows[at + 4], "Sampling", "{rows:?}");
    assert!(rows[at + 5].starts_with("Temperature"), "{rows:?}");
}

#[test]
fn a_number_field_filters_its_keys_and_takes_no_paste() {
    let (mut app, _events) = start("settings-numbers");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let edited = |app: &mut App| match board_mode(app) {
        BoardMode::Edit(editor) => editor.text().to_owned(),
        _ => panic!("no field is edited"),
    };
    let paste = |app: &mut App| app.handle_input(Event::Paste("7".to_owned()));
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    let port = edited(&mut app);
    type_text(&mut app, "a.x-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-");
    paste(&mut app);
    assert_eq!(edited(&mut app), port, "no letter, fraction, or sign, leading or not, when unsigned, and no paste");
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Address", 0);
    press(&mut app, &[KeyCode::Enter]);
    paste(&mut app);
    assert_eq!(edited(&mut app), "127.0.0.17", "a text field takes the paste");
    press(&mut app, &[KeyCode::Esc]);
    open_category(&mut app, Category::Samplers);
    select_row(&mut app, "Max length", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "300.5-");
    paste(&mut app);
    assert_eq!(edited(&mut app), "3005");
    press(&mut app, &[KeyCode::Esc]);
    select_row(&mut app, "Seed", 0);
    press(&mut app, &[KeyCode::Enter]);
    clear(&mut app);
    type_text(&mut app, "--1-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-2");
    assert_eq!(edited(&mut app), "-1", "a signed field's one leading sign, and no digit before it");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Seed", 0).0, "-1");
    select_row(&mut app, "Temperature", 0);
    press(&mut app, &[KeyCode::Enter]);
    clear(&mut app);
    paste(&mut app);
    type_text(&mut app, "2");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Temperature", 0).0, "2.0", "a float takes an integer, and no paste");
}

#[test]
fn up_and_down_step_the_edited_number() {
    let (mut app, _events) = start("settings-number-steps");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    let step = |app: &mut App, code: KeyCode| {
        press(app, &[code]);
        match board_mode(app) {
            BoardMode::Edit(editor) => {
                assert_eq!(editor.cursor(), editor.text().len(), "the cursor at the end");
                editor.text().to_owned()
            }
            _ => panic!("no field is edited"),
        }
    };
    let saved = value_of(&mut app, "Port", 0);
    select_row(&mut app, "Port", 0);
    press(&mut app, &[KeyCode::Enter]);
    replace(&mut app, "40");
    assert_eq!([KeyCode::Up, KeyCode::Down].map(|code| step(&mut app, code)), ["41", "40"]);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(value_of(&mut app, "Port", 0), saved, "esc puts the saved value back");
}

#[test]
fn the_participant_and_prompt_rows_offer_their_actions() {
    let (mut app, _events) = start("participants");
    chat_with_greetings(&mut app);
    open_settings(&mut app, Category::Participants);
    assert_eq!(value_of(&mut app, "Preset", 1).0, "Aria");
    write_field(&mut app, "Description", 1, "Her, today.");
    assert_eq!(value_of(&mut app, "Description", 1), ("Her, today.".to_owned(), true));
    assert_shows(&mut app, "Preset: Her.");
    let prefer = "Prefer the card's system prompt";
    select_row(&mut app, prefer, 0);
    assert_eq!(
        note_row(&mut app),
        "Use the card's system prompt instead of the chat's; {{original}} inserts the chat's."
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, prefer, 0), ("[x]".to_owned(), true));
    assert_shows(&mut app, "2 unsaved changes.");
    let card = |app: &mut App, text: &str| {
        let values = json!({"system_prompt": text}).as_object().unwrap().clone();
        app.runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", &values).unwrap();
        app.refresh();
    };
    card(&mut app, "Card.");
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete"]);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete Aria?", Some("Chats using this character will switch to Assistant."));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(on_rows(&mut app));
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Rename"], "the default persona is not deleted, and unchanged is not saved");
    open_category(&mut app, Category::Prompt);
    assert_shows(&mut app, "Context template");
    assert_hides(&mut app, "Instruct template");
    let note = |app: &mut App| with_row(app, "System prompt", 0, |row| row.note.clone());
    assert_eq!(note(&mut app).as_deref(), Some(CARD_REPLACES_SYSTEM_PROMPT));
    write_field(&mut app, "System prompt", 0, "Be terse.");
    assert_shows(&mut app, "1 unsaved change.");
    card(&mut app, "Card. {{original}}");
    assert_eq!(note(&mut app), Some(format!("Preset: None · {CARD_INSERTS_SYSTEM_PROMPT}")));
    run_act(&mut app, "Reset");
    assert_hides(&mut app, "Be terse.");
    open_category(&mut app, Category::Participants);
    select_row(&mut app, prefer, 0);
    run_act(&mut app, "Reset");
    assert_eq!(value_of(&mut app, prefer, 0), ("[ ]".to_owned(), false));
    open_category(&mut app, Category::Prompt);
    assert_eq!(note(&mut app), None, "no note once the chat's own system prompt is sent");
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save as", "Rename", "Delete"], "a template is never saved in place");
    select_row(&mut app, "Trim spaces", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "a template field edits the library item");
}

#[test]
fn the_title_row_runs_the_samplers_and_connection_actions() {
    let (mut app, events) = start("settings-actions");
    let warm = json!({"temperature": 0.5}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::ChatCompletions, None, "Warm", &warm).unwrap();
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    open_settings(&mut app, Category::Samplers);
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Neutralize"], "no changes to reset");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.5".to_owned(), false));
    set_field(&mut app, "Temperature", 0, "0.9");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Reset all");
    assert!(!value_of(&mut app, "Temperature", 0).1, "reset all");
    assert_shows(&mut app, "No unsaved changes.");
    run_act(&mut app, "Neutralize");
    let changes = settings(&mut app).changes_in(Category::Samplers).unwrap();
    assert!(changes > 0, "every sampler set to its default");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), true));
    set_field(&mut app, "Top P", 0, "0.5");
    let status = format!("{} unsaved changes.", changes + 1);
    let buffer = draw(&mut app, 120, 40);
    let (_, _, window) = app.box_areas();
    let x = (window.x..window.right())
        .find(|&x| cells(&buffer, window.y, x, window.right()).starts_with(&status))
        .unwrap_or_else(|| panic!("{status:?} not on the status row"));
    assert_eq!(fg_at(&buffer, x, window.y), P.warning, "in the warning role");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save");
    assert_eq!(app.notice, Some(Report::Notice("Saved.".to_owned())));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), false), "saved into the preset");
    open_category(&mut app, Category::Connection);
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as"], "no test among the preset's actions");
    let live = |app: &mut App| {
        let (value, color) = (value_of(app, "Connection", 0).0, color_of(app, "Connection"));
        let refused = value == "Disconnected — connection refused" || value == "Disconnected — not yet checked";
        (refused && color == Some(P.error)) || (value == "Connecting" && color == Some(P.warning))
    };
    assert!(live(&mut app), "the closed endpoint's live status before a test");
    select_row(&mut app, "Connection", 0);
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Tab]);
    assert!(on_rows(&mut app), "tab offers nothing");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None, "no notice and no note");
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        (format!("Disconnected — {}", Error::ApiKeyRequired), Some(P.error)),
        "in the error role"
    );
    settings(&mut app).judge(Ok(()));
    board(&mut app).rebuild();
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        ("Connected".to_owned(), Some(P.success)),
        "in the success role"
    );
    app.perform(Action::Set(Target::Connection("model"), json!("test/other")));
    assert!(live(&mut app), "live again on a change");
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    let stale = settings(&mut app).testing.expect("a test in flight");
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connecting");
    app.perform(Action::Set(Target::Connection("model"), json!("test/third")));
    assert!(with_row(&mut app, "Connection", 0, |row| row.runs.is_some()), "a change drops the test in flight");
    events.send(StreamEvent::Answered { request: stale, answer: Answer::ConnectionTested }).unwrap();
    app.drain_events();
    assert_eq!(
        (settings(&mut app).verdict.clone(), failure(&mut app)),
        (None, None),
        "the superseded answer sets nothing"
    );
}

#[test]
fn a_test_learning_the_context_size_keeps_its_verdict() {
    let (mut app, _events) = start("test-learns-size");
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let answering = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicUsize::new(0));
    let (switch, count) = (Arc::clone(&answering), Arc::clone(&asked));
    let (port, _) = http::serve(move |path, _| {
        if path.ends_with("true_max_context_length") {
            count.fetch_add(1, SeqCst);
            if switch.load(SeqCst) { (200, r#"{"value":13312}"#.to_owned()) } else { (500, String::new()) }
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    new_chat(&mut app);
    on_koboldcpp(&mut app, port);
    app.perform(Action::Set(Target::Connection("context_size_auto_update"), json!(false)));
    wait_until(&mut app, |_| asked.load(SeqCst) >= 1);
    answering.store(true, SeqCst);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Context size", 0).0, "None");
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while value_of(&mut app, "Context size", 0).0 != "13312" {
        assert!(Instant::now() < deadline, "the test never learned it");
        std::thread::sleep(Duration::from_millis(2));
        app.refresh();
    }
    assert!(settings(&mut app).testing.is_some(), "a re-read before the answer keeps the test");
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Connection", 0), ("Connected".to_owned(), false));
    assert_eq!(settings(&mut app).verdict, Some(Ok(())), "the verdict, not the live status");
    std::thread::sleep(Duration::from_millis(300));
    app.drain_events();
    app.tick();
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected", "and keeps it past every later re-read");
}

#[test]
fn the_model_and_model_provider_rows_list_in_place() {
    let (mut app, _events) = start("settings-model-lists");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    app.list_model_providers = Arc::new(|_, _| Ok(listed_providers()));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Model One", "Auto Router", "Model Three •"], "as the model picker lists them");
    assert_eq!(box_list(&mut app).cursor, 2, "on the chat's");
    let rows = picker_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: set, esc: back");
    assert!(
        rows.iter().any(|row| row.contains("Model One  test/model-1") && row.contains("262144 context")),
        "{}",
        rows.join("\n")
    );
    type_text(&mut app, "AUTO");
    assert_eq!(list_labels(&mut app), ["Auto Router"], "typing narrows");
    assert_eq!(footer(&mut app), "enter: set, esc: clear");
    assert_eq!(search_row(&mut app, 120), "🔍 AUTO|", "the search atop the rows pane");
    let shown = picker_box(&mut app).1;
    assert!(
        shown[0].starts_with("  Appearance    │🔍 AUTO") && shown[1].contains("│❯ Auto Router"),
        "the categories untouched, the match below:\n{}",
        shown.join("\n")
    );
    type_text(&mut app, "x");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "no model matches");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "openrouter/auto");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("openrouter/auto"));
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "one");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(list_labels(&mut app).len(), 3, "esc clears the text first");
    assert!(picker_box(&mut app).1[0].contains("│  Model One"), "and the search row goes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    app.list_models = loopback_models(serve(500, String::new()));
    press(&mut app, &[KeyCode::Enter]);
    assert_refused(&mut app, "a failed listing is reported");
    assert!(on_rows(&mut app));
    select_row(&mut app, "Model providers", 0);
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);
    assert_eq!(footer(&mut app), "enter: add, esc: back");
    choose(&mut app, "Chutes · chutes");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "nameless"], "those not yet listed");
    choose(&mut app, "nameless");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "chutes, nameless");
    assert_eq!(acts(&mut app), ["Reset", "Remove chutes", "Remove nameless"]);
    run_act(&mut app, "Remove chutes");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "nameless");
    for provider in ["AtlasCloud · atlas-cloud", "Chutes · chutes"] {
        press(&mut app, &[KeyCode::Enter]);
        choose(&mut app, provider);
    }
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "Nothing left to add.");
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

#[test]
fn a_compatible_model_picker_takes_a_typed_id_and_notes_a_failed_listing() {
    let (mut app, _events) = start("settings-typed-model");
    let models = r#"{"data":[{"id":"deepseek-chat"},{"id":"deepseek-reasoner","context_length":65536}]}"#;
    let base_url = |port: u16| format!("http://127.0.0.1:{port}/v1");
    let id = new_chat(&mut app);
    let connection = json!({"base_url": base_url(serve(200, models.to_owned()))}).as_object().unwrap().clone();
    let patch =
        settings_patch!(connection_provider: Some(Some(openai_compatible::KEY)), connection_overrides: connection);
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["deepseek-chat", "deepseek-reasoner"], "each ID once");
    type_text(&mut app, "deepseek-chat");
    assert_eq!(list_labels(&mut app), ["deepseek-chat"], "a listed ID offers no typed row");
    type_text(&mut app, "-v2");
    assert_eq!(list_labels(&mut app), ["Use deepseek-chat-v2"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "deepseek-chat-v2");
    set_field(&mut app, "Base URL", 0, &base_url(serve(500, String::new())));
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "local");
    assert_eq!(list_labels(&mut app), ["Use local"], "the picker opens on a failed listing");
    let rows = picker_box(&mut app).1;
    let at = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap_or_else(|| panic!("no {text:?}"));
    assert_eq!(at("│❯ Use local"), at("│  Model listing failed.") + 1, "the failure noted above it");
}

#[test]
fn a_loaded_model_row_heads_both_model_lists_and_empties_the_model() {
    let (mut app, _events) = start("settings-loaded-model");
    let port = serve(200, r#"{"data":[{"id":"first.gguf"}]}"#.to_owned());
    let id = new_chat(&mut app);
    let connection = json!({"address": "127.0.0.1", "port": port, "model": "first.gguf"});
    let patch = settings_patch!(
        connection_provider: Some(Some(llamacpp::KEY)),
        connection_overrides: connection.as_object().unwrap().clone(),
    );
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    ctrl(&mut app, 'p');
    let rows: Vec<String> = dock_rows(&mut app).iter().map(|row| row.trim_end().to_owned()).collect();
    assert_eq!(rows, ["❯ Loaded model", "  first.gguf •"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).status.model, None);
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Loaded model •", "first.gguf"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "first.gguf");
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Loaded model", "first.gguf •"]);
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "None");
}

#[test]
fn a_switch_over_unsaved_changes_asks_in_a_popup() {
    let (mut app, _events) = start("settings-switch");
    app.runtime.save_library_object(Kind::SystemPrompt, None, "Terse", &Map::new()).unwrap();
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    let edit = |app: &mut App, text: &str| {
        write_field(app, "System prompt", 0, text);
        select_row(app, "Preset", 0);
    };
    let selected = value_of(&mut app, "Preset", 0).0;
    edit(&mut app, "Changed.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    assert!(on_rows(&mut app), "the selection again asks nothing");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    let answers = ["Discard and switch", "Save then switch", "Cancel"].map(str::to_owned).to_vec();
    let detail = "Switching to Terse will discard the current changes unless you save them first.";
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(detail.to_owned()), answers));
    assert_eq!(highlighted(&app).as_deref(), Some("Discard and switch"));
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the popup's title is no subtitle");
    assert!(!note_row(&mut app).contains("Switching"), "the note describes the row");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "cancel keeps it");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "esc cancels it");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Terse");
    assert_eq!(settings(&mut app).settings.system_prompt, None, "discard and switch");
    edit(&mut app, "Saved first.");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, selected, "save then switch");
    let cold = json!({"temperature": 0.2}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &cold).unwrap();
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    open_category(&mut app, Category::Samplers);
    set_field(&mut app, "Temperature", 0, "0.3");
    pick(&mut app, "Preset", 0, "Cold");
    assert_eq!(
        asked(&app),
        (
            Some("Unsaved changes".to_owned()),
            Some("Switching to Cold will discard the current changes. No selected item to save into.".to_owned()),
            vec!["Discard and switch".to_owned(), "Cancel".to_owned()]
        ),
        "so no Save then switch"
    );
    press(&mut app, &[KeyCode::Tab]);
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Cold");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.2".to_owned(), false));
}

#[test]
fn with_no_chat_open_the_settings_edit_the_chat_defaults() {
    let (mut app, _events) = start("settings-defaults");
    command(&mut app, "/settings");
    assert!(app.boxes.last().and_then(content::<Settings>).is_some());
    assert_eq!(settings(&mut app).chat_id, None);
    open_category(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    assert_eq!(failure(&mut app), None);
    set_field(&mut app, "Port", 0, "5009");
    assert_eq!(value_of(&mut app, "Port", 0), ("5009".to_owned(), true));
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save as");
    erase(&mut app);
    type_text(&mut app, "Nine");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.notice, Some(Report::Notice("Saved as Nine.".to_owned())));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Nine");
    press(&mut app, &[KeyCode::Esc]);
    let id = new_chat(&mut app);
    command(&mut app, "/settings");
    assert_eq!(settings(&mut app).chat_id, Some(id), "with a chat shown, the chat's own");
}

#[test]
fn the_lore_tab_after_participants_edits_the_lore_book_list_then_the_activation_settings() {
    let (mut app, _events) = start("settings-lore");
    for name in ["World", "Kingdoms"] {
        app.runtime.save_library_object(Kind::LoreBook, None, name, &Map::new()).unwrap();
    }
    open_settings(&mut app, Category::Lore);
    assert_eq!(CATEGORIES[CATEGORIES.len() - 2..], [Category::Participants, Category::Lore], "after Participants");
    let labels: Vec<String> = (board(&mut app).rows.iter())
        .filter(|row| row.entry.is_none() && !row.label.is_empty())
        .map(|row| row.label.clone())
        .collect();
    assert_eq!(labels[..3], ["Lore books", "Activation", "Lore scan depth"], "the list first, the settings under it");
    assert_eq!(labels.len(), 14);
    assert_eq!(settings(&mut app).changes_in(Category::Lore), None, "no preset, so no unsaved changes");
    select_row(&mut app, "Lore books", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    choose(&mut app, "World");
    assert_eq!(app.runtime.config().defaults.lore.books, ["World"], "with no chat open, the defaults' list");
    assert_eq!(
        with_row(&mut app, "Lore scan depth", 0, |row| row.note.clone()).as_deref(),
        Some("min 0 · max 1000 · step 1")
    );
    set_field(&mut app, "Lore scan depth", 0, "5");
    select_row(&mut app, "Scan with names", 0);
    press(&mut app, &[KeyCode::Enter]);
    pick(&mut app, "Lore insertion strategy", 0, "Sorted evenly");
    let lore = app.runtime.config().defaults.lore;
    let read = (lore.lore_scan_depth, lore.lore_include_names, lore.lore_insertion_strategy);
    assert_eq!(read, (5, false, ashyo::config::LoreInsertionStrategy::Evenly));
}

#[test]
fn the_appearance_rows_edit_the_preferences_in_place() {
    let (mut app, _events) = start("settings-appearance");
    reply_chat(&mut app, "Hello.");
    command(&mut app, "/settings");
    press(&mut app, &[KeyCode::Right]);
    let labels: Vec<String> = (board(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert_eq!(
        labels,
        [
            "Theme colors",
            "Chat sort criteria",
            "Sort chats ascending",
            "Lore entry sort criteria",
            "Sort lore entries ascending",
            "Reading format",
            "Show message timestamps",
            "Show message indices",
            "Show message token count",
            "Show message duration",
            "Message timing",
            "Show context marker",
            "Render markdown",
            "Reasoning display",
            "Highlight dialogue",
            "Code block syntax highlighting",
            "Reply alert",
        ]
    );
    assert!(settings(&mut app).changes_in(Category::Appearance).is_none(), "no status row");
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[x]");
    select_row(&mut app, "Show message timestamps", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[ ]", "a boolean flips on enter");
    select_row(&mut app, "Reasoning display", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Always expanded", "Always collapsed", "Only last expanded"]);
    assert_eq!(box_list(&mut app).cursor, 1);
    choose(&mut app, "Only last expanded");
    assert_eq!(value_of(&mut app, "Reasoning display", 0).0, "Only last expanded");
    select_row(&mut app, "Reading format", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Full width", "Narrow (45)", "Classic (66)", "Accessible (80)", "Fast (100)"]);
    choose(&mut app, "Classic (66)");
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 160, 40);
    assert_eq!(column_of(&row(&buffer, row_of(&buffer, "Hello.")), "Hello."), 47, "the transcript re-laid out");
}

#[test]
fn the_test_row_reads_its_endpoint_s_live_status_each_tick() {
    let (mut app, _events) = start("settings-test-row-live");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Disconnected — not yet checked", "no endpoint");
    let port = port::closed_port();
    on_koboldcpp(&mut app, port);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Disconnected — not yet checked", "never contacted");
    let label = format!("127.0.0.1:{port}");
    let _ = app.runtime.claim_endpoint(&format!("http://{label}/"), ashyo::runtime::Gate::Immediate);
    let ticks_to = |app: &mut App, read: &str, why: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while value_of(app, "Connection", 0).0 != read {
            assert!(Instant::now() < deadline, "{why}");
            std::thread::sleep(Duration::from_millis(2));
            app.tick();
        }
    };
    ticks_to(&mut app, "Disconnected — connection refused", "the refusal never arrived");
    assert_eq!(color_of(&mut app, "Connection"), Some(P.error));
    let rows = &board(&mut app).rows;
    assert_eq!(rows.last().unwrap().label, "Connection", "the category ends at the Test row");
    for (status, read, color) in
        [(Status::Probing, "Connecting", P.warning), (Status::Connected, "Connected", P.success)]
    {
        settings(&mut app).transport.endpoints =
            vec![EndpointReport { label: label.clone(), status, cause_message: None }];
        board(&mut app).rebuild();
        assert_eq!(
            (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
            (read.to_owned(), Some(color))
        );
    }
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let refused = ashyo::transport::Error::EndpointRefused { label, message: Some("connection refused".to_owned()) };
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        (format!("Disconnected — {refused}"), Some(P.error)),
        "the failed test's verdict"
    );
}

#[test]
fn the_verdict_waits_out_a_probe_and_yields_only_to_a_settled_change() {
    let (mut app, _events) = start("settings-verdict-settles");
    new_chat(&mut app);
    on_koboldcpp(&mut app, port::closed_port());
    open_settings(&mut app, Category::Connection);
    let label = settings(&mut app).endpoint.clone().expect("an endpoint");
    let report = |label: &str, status| EndpointReport { label: label.to_owned(), status, cause_message: None };
    let observe = |app: &mut App, endpoints: Vec<EndpointReport>| {
        settings(app).observe(TransportStatus { endpoints });
        settings(app).verdict.is_some()
    };
    let own = |status| vec![report(&label, status)];
    observe(&mut app, own(Status::Refused));
    settings(&mut app).judge(Err("connection refused".to_owned()));
    assert_eq!(settings(&mut app).judged, Some(Status::Refused), "the status is recorded beside the verdict");
    assert!(observe(&mut app, own(Status::Probing)), "a probe leaves the verdict");
    assert!(observe(&mut app, own(Status::Refused)), "and so does the refusal it settles back into");
    let elsewhere = vec![report(&label, Status::Refused), report("127.0.0.1:1", Status::Connected)];
    assert!(observe(&mut app, elsewhere), "another endpoint's change leaves it");
    assert!(!observe(&mut app, own(Status::Connected)), "a settled change takes it");
    observe(&mut app, own(Status::Probing));
    settings(&mut app).judge(Err("no answer".to_owned()));
    assert!(observe(&mut app, own(Status::Connected)), "a test judged mid-probe stands wherever the probe settles");
    assert_eq!(settings(&mut app).judged, Some(Status::Connected), "and is judged against that from then on");
    assert!(!observe(&mut app, own(Status::Unverified)), "until it changes");
}

#[test]
fn the_settings_and_library_boxes_lay_out_sections_alike() {
    let (mut app, _events) = start("tabbed-box-sections");
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    command(&mut app, "/library");
    let library = section_columns(&right_rows(&mut app), "Connection preset", "Route");
    assert_eq!(library, (2, 2, 4, true), "the item row and the heading after the chevron, a child two in");
    press(&mut app, &[KeyCode::Esc]);
    open_settings(&mut app, Category::Appearance);
    let mut rows = right_rows(&mut app);
    open_category(&mut app, Category::Connection);
    rows.extend(right_rows(&mut app));
    let settings = section_columns(&rows, "Theme colors", "Route");
    assert_eq!(settings, library, "the settings box laid out as the library: {rows:?}");
    let provider = rows.iter().find(|row| row.contains("Provider")).unwrap();
    assert_eq!(
        (column_of(provider, "∗ "), column_of(provider, "Provider")),
        (settings.1, settings.2),
        "the override marker in an overridden child's two columns: {provider:?}"
    );
}

#[test]
fn the_chosen_tab_keeps_its_band_when_focus_leaves_it() {
    let (mut app, _events) = start("tab-stays-marked");
    command(&mut app, "/settings");
    for (key, on_rows) in [(KeyCode::Right, true), (KeyCode::Left, false)] {
        press(&mut app, &[key]);
        let buffer = draw(&mut app, 120, 30);
        let (_, _, window) = app.box_areas();
        let divider = (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│").unwrap();
        let tab = &buffer[(window.x, window.y)];
        let tab = (tab.symbol(), tab.bg);
        let rows = window.y..window.bottom();
        let marked: Vec<u16> = rows.clone().filter(|&y| buffer[(divider + 1, y)].symbol() == "❯").collect();
        let banded: Vec<u16> = rows.filter(|&y| buffer[(divider + 1, y)].bg == P.selected_bg).collect();
        if on_rows {
            assert_eq!(tab, (" ", P.selected_bg), "the chosen tab keeps its band, not the chevron");
            assert!(marked.len() == 1 && marked == banded, "the rows pane's row has both: {marked:?} {banded:?}");
        } else {
            assert_eq!(tab, ("❯", P.selected_bg), "the chosen tab has both, as before");
            assert!(marked.is_empty() && banded.is_empty(), "the rows pane's row has neither");
        }
    }
}

#[test]
fn each_scheme_paints_its_base_text_and_selection_band() {
    let (mut app, _events) = start("scheme-each");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "The quick brown fox");
    open_chat(&mut app, &id);
    for (scheme, base, text, selection) in SCHEMES {
        app.ui.color_scheme = scheme;
        app.shown.as_mut().expect("a chat is shown").selection = Default::default();
        let buffer = draw(&mut app, 40, 20);
        let y = row_of(&buffer, "The quick");
        let bands = [base, palette(scheme).selected_bg, selection];
        assert!(
            buffer.content.iter().all(|cell| bands.contains(&cell.bg)),
            "{scheme:?}: every cell on the base but the bands"
        );
        assert_eq!(
            (buffer[(0, y)].bg, buffer[(4, y)].fg, buffer[(4, y)].bg),
            (base, text, base),
            "{scheme:?}: the message's text"
        );
        drag(&mut app, (4, y), (12, y));
        let buffer = draw(&mut app, 40, 20);
        assert_eq!(
            (buffer[(8, y)].bg, buffer[(8, y)].fg, buffer[(20, y)].bg),
            (selection, text, base),
            "{scheme:?}: the band, and past it"
        );
    }
}

#[test]
fn each_role_under_blue_graphite_follows_its_rule() {
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let p = palette(ColorScheme::BlueGraphite);
    for (color, expected, rule) in [
        (p.base, 0x0c0e12, "the base"),
        (p.text, 0xd6dbe3, "the text"),
        (p.muted, 0x676a70, "the text 45% into the base"),
        (p.dim, 0x9599a0, "the text 68% into the base"),
        (p.accent, 0x61afef, "the highlight"),
        (p.border, 0x3e4349, "the undertone"),
        (p.border_accent, 0x41729b, "the highlight 62% into the base"),
        (p.success, 0x98c379, "the success"),
        (p.error, 0xe06c75, "the error"),
        (p.selected_bg, 0x23262b, "the undertone 45% into the base"),
        (p.selection, 0x2a465f, "the highlight 35% into the base"),
        (p.user, 0x61afef, "the highlight"),
        (p.assistant, 0x98c379, "the success"),
        (p.warning, 0xe5c07b, "the warning"),
        (p.code_fill, 0x22252a, "the undertone 43% into the base"),
        (p.search, 0x447ba7, "the highlight 70% into black"),
        (p.search_text, 0xd6dbe3, "the text"),
    ] {
        assert_eq!(color, rgb(expected), "{rule}");
    }
}

#[test]
fn the_ashyo_palettes_carry_doom_one_s_colors() {
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let roles = |p: &super::theme::Palette| {
        [
            p.base,
            p.text,
            p.muted,
            p.dim,
            p.accent,
            p.user,
            p.assistant,
            p.success,
            p.error,
            p.warning,
            p.border,
            p.border_accent,
            p.selected_bg,
            p.code_fill,
            p.selection,
            p.search,
            p.search_text,
        ]
    };
    let classes = |p: &super::theme::Palette| {
        let s = p.syntax.as_ref().expect("an Ashyo scheme has its classes");
        [
            s.keyword, s.operator, s.function, s.method, s.builtin, s.kind, s.string, s.number, s.constant, s.variable,
            s.comment, s.doc,
        ]
    };
    for (scheme, palette_colors, class_colors) in [
        (
            ColorScheme::AshyoDark,
            [
                0x0b0e12, 0xbbc2cf, 0x5b6268, 0x838893, 0x51afef, 0x51afef, 0x98be65, 0x98be65, 0xff6c6b, 0xecbe7b,
                0x3f444a, 0x36729b, 0x21242b, 0x21242b, 0x2257a0, 0x397aa7, 0xdfdfdf,
            ],
            [
                0x51afef, 0x51afef, 0xc678dd, 0x46d9ff, 0xc678dd, 0xecbe7b, 0x98be65, 0xda8548, 0xa9a1e1, 0xddaeeb,
                0x5b6268, 0x84898e,
            ],
        ),
        (
            ColorScheme::AshyoLight,
            [
                0xfafafa, 0x383a42, 0x9ca0a4, 0x76777d, 0x4078f2, 0x4078f2, 0x50a14f, 0x50a14f, 0xe45649, 0x986801,
                0xc6c7c7, 0x87a9f5, 0xf0f0f0, 0xf0f0f0, 0xa0bcf8, 0xc2d3f8, 0x383a42,
            ],
            [
                0xe45649, 0x4078f2, 0xa626a4, 0x0184bc, 0xa626a4, 0x986801, 0x50a14f, 0xda8548, 0xb751b6, 0x6a1869,
                0x9ca0a4, 0x85888b,
            ],
        ),
    ] {
        let p = palette(scheme);
        assert_eq!(roles(p), palette_colors.map(rgb), "{scheme:?}'s roles");
        assert_eq!(classes(p), class_colors.map(rgb), "{scheme:?}'s syntax classes");
    }
}

#[test]
fn every_scheme_s_on_accent_reads_on_its_accent() {
    for scheme in [
        ColorScheme::BlueGraphite,
        ColorScheme::BlueMist,
        ColorScheme::RoseGraphite,
        ColorScheme::RoseMist,
        ColorScheme::VioletGraphite,
        ColorScheme::VioletMist,
        ColorScheme::Graphite,
        ColorScheme::Mist,
        ColorScheme::AshyoDark,
        ColorScheme::AshyoLight,
    ] {
        let p = palette(scheme);
        let white = matches!(scheme, ColorScheme::Graphite | ColorScheme::Mist);
        assert_eq!(p.on_accent, if white { Color::Rgb(255, 255, 255) } else { Color::Rgb(0, 0, 0) }, "{scheme:?}");
    }
}

#[test]
fn the_scheme_list_previews_the_highlight_on_the_next_frame() {
    let (mut app, _events) = start("scheme-preview");
    reply_chat(&mut app, "A [link](https://example.com).");
    let link = |app: &App| style_of(app, "link").fg;
    assert_eq!(link(&app), Some(Color::Rgb(0x61, 0xaf, 0xef)));
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Theme colors", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app)[8..], ["Ashyo Dark", "Ashyo Light"], "after the eight");
    assert_eq!(
        board(&mut app).previewed_scheme(),
        Some(ColorScheme::BlueGraphite),
        "the list opens on the scheme in force"
    );
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(board(&mut app).previewed_scheme(), Some(ColorScheme::BlueMist), "the hook follows the highlight");
    assert_eq!(
        footer_rows(&mut app)[1..],
        ["Choose the color scheme.", "↑↓: preview, enter: choose, esc: cancel"],
        "the row's own note, no preview note"
    );
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::BlueMist).base, "the next frame is painted in it");
    let (border, _, _) = app.box_areas();
    assert_eq!(buffer[(border.x, border.y)].fg, palette(ColorScheme::BlueMist).border_accent, "the box too");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    draw(&mut app, 120, 30);
    assert_eq!(link(&app), Some(Color::Rgb(0xda, 0x6b, 0xa6)), "the transcript is rendered again in it");
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(
        (board(&mut app).previewed_scheme(), base_of(&buffer)),
        (None, palette(ColorScheme::BlueGraphite).base),
        "esc puts the scheme back"
    );
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Violet Graphite");
    let buffer = draw(&mut app, 120, 30);
    assert_eq!((board(&mut app).previewed_scheme(), app.ui.color_scheme), (None, ColorScheme::VioletGraphite));
    assert_eq!(value_of(&mut app, "Theme colors", 0).0, "Violet Graphite");
    assert_eq!(buffer[(border.x, border.y)].fg, palette(ColorScheme::VioletGraphite).border_accent, "enter keeps it");
    press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), palette(ColorScheme::VioletGraphite).base, "esc puts back the scheme chosen");
}

#[test]
fn the_scheme_at_start_follows_the_config() {
    let mut config = config();
    config["ui"] = json!({"color_scheme": "rose_mist"});
    let (mut app, _events) = launch_on(runtime_with("scheme-start", config));
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(base_of(&buffer), palette(ColorScheme::RoseMist).base);
    let top = app.layout.composer_top();
    assert_eq!(buffer[(0, top + 1)].fg, Color::Rgb(0xda, 0x6b, 0xa6), "the focused ❯ in its highlight");
}

#[test]
fn the_account_row_manages_the_provider_s_accounts() {
    let (mut app, _events) = start("settings-accounts");
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    select_row(&mut app, "Credential", 0);
    assert_eq!(note_row(&mut app).trim(), NO_ACCOUNT, "inert, saying why");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    app.runtime.add_account(koboldcpp::KEY, "Work").unwrap();
    select_row(&mut app, "Account", 0);
    assert_eq!(acts(&mut app), Vec::<String>::new(), "none to rename or delete");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT], "the provider's accounts, read as the list opens");
    choose(&mut app, ADD_ACCOUNT);
    assert_eq!(asked(&app).0.as_deref(), Some("Account"));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes a field opened from the list");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, ADD_ACCOUNT);
    type_text(&mut app, " Home  Base ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Account", 0), ("Home Base".to_owned(), true), "added, collapsed, and chosen");
    assert_eq!(value_of(&mut app, "API key", 0), ("No key".to_owned(), false));
    select_row(&mut app, "API key", 0);
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "sk");
    app.handle_input(Event::Paste("-x".to_owned()));
    assert!(
        picker_box(&mut app).1.iter().any(|row| row.contains("API key  ••••")),
        "a key masked, and the terminal's paste lands in it"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "API key", 0).0 == "Saved key");
    press(&mut app, &[KeyCode::Enter, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "API key", 0).0, "No key", "a blank removes it");
    select_row(&mut app, "Account", 0);
    assert_eq!(acts(&mut app), ["Rename account", "Delete account", "Reset"]);
    run_act(&mut app, "Rename account");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Home Base".to_owned())));
    erase(&mut app);
    type_text(&mut app, "Office");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Account", 0), ("Office".to_owned(), true));
    run_act(&mut app, "Delete account");
    asks_delete(&mut app, "Delete Office?", Some(ACCOUNT_DELETION));
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT]);
}

#[test]
fn an_account_the_provider_lacks_shows_an_inert_credential_row() {
    let (mut app, _events) = start("settings-unknown-account");
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_preset: Some(Some("Local".to_owned())));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: Map::from_iter([("account".to_owned(), json!("Gone"))]));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    open_settings(&mut app, Category::Connection);
    assert_eq!(
        (value_of(&mut app, "Account", 0).0, value_of(&mut app, "Credential", 0).0),
        ("Gone".to_owned(), "Unknown account".to_owned())
    );
    select_row(&mut app, "Credential", 0);
    assert_eq!(note_row(&mut app).trim(), "KoboldCPP has no account named Gone; choose another or add it.");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
}

#[test]
fn the_login_row_shows_the_login_state_and_its_choices() {
    let (mut app, _events) = start("settings-login-row");
    new_chat(&mut app);
    on_codex(&mut app, 1);
    assert_eq!(
        (value_of(&mut app, "Account", 0).0, value_of(&mut app, "Login", 0).0),
        ("Work".to_owned(), "Not logged in".to_owned())
    );
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_IN_BROWSER, LOG_IN_DEVICE], "the list opens in place");
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
    stage_codex_login(&app.runtime);
    app.refresh();
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT]);
    press(&mut app, &[KeyCode::Esc]);
    let login = Login { request: u64::MAX, provider: codex::KEY, account: "Work".to_owned(), note: None };
    board(&mut app).show_login(Some(&login));
    assert_eq!(
        (value_of(&mut app, "Login", 0).0, color_of(&mut app, "Login")),
        ("Logging in…".to_owned(), Some(P.muted))
    );
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [CANCEL_LOGIN]);
    press(&mut app, &[KeyCode::Esc]);
    assert!((board(&mut app).rows.iter()).all(|row| row.label != "API key"), "a login provider has no key row");
}

#[test]
fn a_device_login_holds_its_notice_until_it_is_cancelled() {
    let (mut app, _events) = start("settings-login-device");
    new_chat(&mut app);
    let issuer = device_issuer();
    on_codex(&mut app, issuer.port);
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    assert!(on_rows(&mut app));
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/usercode");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logging in…", "the input thread waits on nothing");
    let note = |app: &mut App| with_row(app, "Login", 0, |row| row.note.clone());
    assert_eq!(note(&mut app), None);
    issuer.release();
    wait_for_login_note(&mut app);
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(note(&mut app).as_deref(), Some(notice));
    assert_eq!(note_row(&mut app).trim(), notice);
    assert_eq!(issuer.arrived(), "/api/accounts/deviceauth/token");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_for_login_end(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert!(note(&mut app).is_none() && issuer.holding(), "the answer clears the note");
}

#[test]
fn a_pending_login_outlives_its_box_and_shows_on_reopening() {
    let (mut app, _events) = start("settings-login-box-closed");
    new_chat(&mut app);
    let issuer = device_issuer();
    issuer.release();
    on_codex(&mut app, issuer.port);
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    wait_for_login_note(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.boxes.iter().any(|surface| content::<Settings>(surface).is_some()));
    open_settings(&mut app, Category::Connection);
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logging in…");
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(with_row(&mut app, "Login", 0, |row| row.note.clone()).as_deref(), Some(notice));
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [CANCEL_LOGIN], "no second login to start");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(!app.boxes.iter().any(|surface| content::<Settings>(surface).is_some()));
    app.runtime.cancel_request(app.login().unwrap().request);
    wait_until(&mut app, |app| app.login().is_none());
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."), "reported with no box open");
}

#[test]
fn logging_out_reads_logged_out_once_the_revoke_answers() {
    let (mut app, _events) = start("settings-logout");
    new_chat(&mut app);
    let issuer = serve_held(|_| (200, "{}".to_owned()));
    on_codex(&mut app, issuer.port);
    stage_codex_login(&app.runtime);
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_OUT);
    assert_eq!(issuer.arrived(), "/oauth/revoke");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in", "until it answers");
    issuer.release();
    wait_until(&mut app, |app| {
        app.boxes.last().and_then(content::<Settings>).is_some_and(|settings| settings.logging_out.is_none())
    });
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
    assert!(failure(&mut app).is_none() && issuer.holding());
}

#[test]
fn a_login_and_a_logout_under_way_together_each_end_on_their_own() {
    let (mut app, _events) = start("settings-login-beside-logout");
    new_chat(&mut app);
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (port, _) = http::serve(move |path, _| match path {
        "/oauth/revoke" => {
            let _ = released.lock().unwrap().recv_timeout(Duration::from_secs(10));
            (500, String::new())
        }
        "/api/accounts/deviceauth/usercode" => {
            (200, json!({"device_auth_id": "device-1", "user_code": "ABCD-1234", "interval": 1}).to_string())
        }
        _ => (403, String::new()),
    });
    on_codex(&mut app, port);
    app.runtime.add_account(codex::KEY, "Home").unwrap();
    stage_codex_login(&app.runtime);
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_OUT);
    let account = |name: &str| Action::Set(Target::Connection("account"), json!(name));
    app.perform(account("Home"));
    let method = ashyo::auth::Method::Device;
    app.perform(Action::Login { provider: codex::KEY, account: "Home".to_owned(), method });
    wait_for_login_note(&mut app);
    release.send(()).unwrap();
    let regardless = |reported: Option<String>| reported.is_some_and(|text| text.ends_with("logged out regardless."));
    assert!(regardless(failure(&mut app)), "the logout's failure is reported");
    let notice = "Open https://auth.openai.com/codex/device and enter code ABCD-1234";
    assert_eq!(
        (value_of(&mut app, "Login", 0).0, with_row(&mut app, "Login", 0, |row| row.note.clone())),
        ("Logging in…".to_owned(), Some(notice.to_owned())),
        "the logout's answer leaves the login under way"
    );
    stage_codex_login(&app.runtime);
    app.perform(account("Work"));
    assert_eq!(value_of(&mut app, "Login", 0).0, "Logged in");
    app.perform(Action::Logout { provider: codex::KEY, account: "Work".to_owned() });
    app.perform(Action::CancelLogin);
    wait_for_login_end(&mut app);
    release.send(()).unwrap();
    assert!(regardless(failure(&mut app)), "the login's answer leaves the logout under way");
    assert_eq!(value_of(&mut app, "Login", 0).0, "Not logged in");
}

#[test]
fn only_one_login_is_pending_at_a_time() {
    let (mut app, _events) = start("settings-login-one-at-a-time");
    new_chat(&mut app);
    let issuer = device_issuer();
    issuer.release();
    on_codex(&mut app, issuer.port);
    app.runtime.add_account(codex::KEY, "Home").unwrap();
    stage_codex_login(&app.runtime);
    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_IN_DEVICE);
    wait_for_login_note(&mut app);
    let under_way = "A login for Home is under way; it must finish or be cancelled first.";
    pick(&mut app, "Account", 0, "Work");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_OUT], "logging out stays");
    press(&mut app, &[KeyCode::Esc]);
    let generation = app.runtime.credential_generation(codex::KEY, "Work");
    (app.runtime.remove_credential(codex::KEY, "Work", generation)).unwrap();
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty(), "no log-in choice");
    assert_eq!(note_row(&mut app).trim(), under_way);
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(board(&mut app).mode, BoardMode::List(_)), "nothing to choose");
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::Login {
        provider: codex::KEY,
        account: "Work".to_owned(),
        method: ashyo::auth::Method::Device,
    });
    assert_eq!(failure(&mut app).as_deref(), Some(under_way), "a stale list is refused");
    pick(&mut app, "Account", 0, "Home");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, CANCEL_LOGIN);
    wait_for_login_end(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Login cancelled."));
    pick(&mut app, "Account", 0, "Work");
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), [LOG_IN_BROWSER, LOG_IN_DEVICE], "the choices are back");
}

#[test]
fn the_context_rows_are_checkboxes_edited_in_place() {
    let (mut app, _events) = start("context-row-checkboxes");
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Rows ")).unwrap();
    let checkboxes: Vec<&str> =
        drawn[at + 1..at + 7].iter().map(|row| row.trim_start_matches('❯').trim_start()).collect();
    assert_eq!(
        checkboxes,
        ["[x] System prompt", "[x] Lore (early)", "[x] Persona", "[x] Character", "[x] Scenario", "[x] Lore (late)"],
        "one indented checkbox per row:\n{}",
        drawn.join("\n")
    );
    let buffer = draw(&mut app, 120, 30);
    let muted: Vec<bool> = (checkboxes.iter())
        .map(|text| {
            let y = row_of(&buffer, text);
            fg_at(&buffer, column_of(&row(&buffer, y), text), y) == P.muted
        })
        .collect();
    assert_eq!(muted, [false, true, false, false, false, true], "a locked row's checkbox is muted");
    select_row(&mut app, "Rows", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app), "no JSON edit of the rows");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"), "↓ reaches the sub-rows");
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
    press(&mut app, &[KeyCode::Enter]);
    let rows = |app: &mut App| app.runtime.config().context_templates[0].rows.clone();
    assert!(!rows(&mut app)[0].enabled, "enter toggles and saves the row's flag");
    assert_eq!(value_of(&mut app, "Rows", 0).0, "5 of 6 enabled");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, vec!["Move down".to_owned(), "Edit prefix".to_owned()]));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "esc closes the menu");
    run_act(&mut app, "Move down");
    let sections: Vec<&str> = rows(&mut app).iter().map(|row| row.section.label()).collect();
    assert_eq!(sections[..2], ["Lore (early)", "System prompt"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"), "the highlight follows the row");
    let before = rows(&mut app)[1].clone();
    run_act(&mut app, "Edit prefix");
    assert_eq!(written(&mut app).text(), "", "the row's prefix, in the text editor");
    type_text(&mut app, "S:");
    press(&mut app, &[KeyCode::Enter]);
    ctrl(&mut app, 's');
    assert!(on_rows(&mut app));
    let saved = ContextRow { prefix: "S:\n".to_owned(), ..before };
    assert_eq!(rows(&mut app)[1], saved, "the prefix with its newline, and nothing else on the row");
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt · S:\n"));
    run_act(&mut app, "Edit prefix");
    assert_eq!(written(&mut app).text(), "S:\n", "prefilled with the row's prefix");
    press(&mut app, &[KeyCode::Esc, KeyCode::Up]);
    assert_eq!(footer(&mut app), "tab: actions, esc: close");
    press(&mut app, &[KeyCode::Enter]);
    assert!(rows(&mut app)[0].enabled, "a locked row's flag stays");
    assert!(on_rows(&mut app), "enter on a locked row shows nothing");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app).2, ["Move down".to_owned(), "Edit prefix".to_owned()], "tab still offers its actions");
}
