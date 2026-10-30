use ashyo::config::LoreEntrySortBy;
use ashyo::view::{NEW_ENTRY, NEW_EXAMPLE};

use super::*;

fn library_box() -> App {
    let (mut app, _events) = start();
    command(&mut app, "/library");
    app
}

#[test]
fn the_library_shows_the_item_row_and_its_fields_display_text_beside_the_kinds() {
    let mut app = library_box();
    let (title, rows) = picker_box(&mut app);
    let right: Vec<&str> = (rows.iter()).filter_map(|row| row.split('│').nth(1)).collect();
    assert_eq!(title, "Library");
    assert!(right[0].starts_with("  Connection preset ") && right[0].ends_with(" Local"), "{:?}", right[0]);
    assert!(right[3].ends_with(" KoboldCPP"), "the Provider row:\n{}", right.join("\n"));
}

#[test]
fn the_item_pane_marks_its_highlight_in_the_chevrons_blank_over_its_keys() {
    let mut app = library_box();
    press(&mut app, &[KeyCode::Right]);
    assert!(drawn_rows(&mut app)[0].starts_with("❯ Connection preset "));
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
}

#[test]
fn a_connection_preset_has_an_account_row_and_no_key_or_credential_row() {
    let mut app = library_box();
    let labels: Vec<String> = (board(&mut app).rows.iter()).map(|row| row.label.clone()).collect();
    assert!(
        labels.contains(&"Account".to_owned()) && !labels.iter().any(|row| row == "API key" || row == "Credential")
    );
}

#[test]
fn a_fields_note_shows_in_the_description_rows() {
    let mut app = library_box();
    select_row(&mut app, "Port", 0);
    assert!(note_row(&mut app).starts_with("min 1 · max 65535"));
}

#[test]
fn a_letter_on_the_items_rows_asks_nothing_moves_nothing_and_closes_nothing() {
    let mut app = library_box();
    select_row(&mut app, "Port", 0);
    let before = (board(&mut app).category, board(&mut app).cursor);
    for c in "qhjklnirxm".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
        assert!(on_rows(&mut app), "{c} asks nothing");
    }
    assert!(app.boxes.last().and_then(content::<Library>).is_some(), "q closes nothing");
    assert_eq!((board(&mut app).category, board(&mut app).cursor), before, "no letter moves");
}

#[test]
fn down_skips_the_blank_line_to_a_sibling_in_the_item_rows_column() {
    let mut app = library_box();
    highlight_kind(&mut app, Kind::Persona);
    press(&mut app, &[KeyCode::Down]);
    let drawn = drawn_rows(&mut app);
    assert!(drawn[0].starts_with("  Persona ") && drawn[1].is_empty(), "{}", drawn.join("\n"));
    assert!(drawn[2].starts_with("❯ ") && !drawn[2].starts_with("❯  "), "{}", drawn.join("\n"));
}

#[test]
fn a_switchs_description_is_its_note() {
    let mut app = library_box();
    highlight_kind(&mut app, Kind::ContextTemplate);
    let note = with_row(&mut app, "Strip the character's name from replies", 0, |row| row.note.clone());
    assert_eq!(note.as_deref(), Some("Remove a leading “Name:” from the character's replies."));
}

fn two_connections() -> App {
    let (mut app, _events) = start();
    let values = json!({"provider": "openrouter", "protocol": "chat_completions"});
    (app.runtime).save_library_object(Kind::Connection, None, "Router", values.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    press(&mut app, &[KeyCode::Right, KeyCode::Enter]);
    app
}

#[test]
fn the_item_rows_list_opens_on_the_item_shown() {
    let mut app = two_connections();
    assert_eq!((list_labels(&mut app), box_list(&mut app).cursor), (vec!["Local".to_owned(), "Router".to_owned()], 0));
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
}

#[test]
fn esc_on_the_item_rows_list_chooses_nothing() {
    let mut app = two_connections();
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(on_rows(&mut app) && shown(&mut app) == "Local");
}

#[test]
fn a_chosen_item_is_shown_with_its_fields() {
    let mut app = two_connections();
    choose(&mut app, "Router");
    assert!(on_rows(&mut app) && shown(&mut app) == "Router");
    assert!((board(&mut app).rows.iter()).any(|row| row.label == "Model"));
}

#[test]
fn each_kind_keeps_the_item_it_shows() {
    let mut app = two_connections();
    choose(&mut app, "Router");
    press(&mut app, &[KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right]);
    assert_eq!(shown(&mut app), "Router");
}

#[test]
fn a_connection_preset_s_model_provider_and_account_rows_list_in_place() {
    let (mut app, _events) = start();
    app.list_models = listing(models());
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
fn a_refusal_shown_inside_a_box_is_logged_at_info() {
    let (mut app, _events) = start();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Persona);
    run_act(&mut app, "New");
    let mark = logfile::mark();
    submit(&mut app, "Ada");
    let refusal = refused(&mut app).expect("the name is taken");
    let (infos, errors) = (logfile::infos_since(mark, &refusal), logfile::errors_since(mark, &refusal));
    assert!(!infos.is_empty() && errors.is_empty(), "logged at info, never as an error");
}

fn personas() -> App {
    let mut app = library_box();
    highlight_kind(&mut app, Kind::Persona);
    app
}

fn bob() -> App {
    let mut app = personas();
    run_act(&mut app, "New");
    submit(&mut app, "Bob");
    app
}

#[test]
fn a_kinds_actions_are_new_import_export_rename_and_delete() {
    assert_eq!(acts(&mut personas()), ["New", "Import", "Export", "Rename", "Delete"]);
}

#[test]
fn new_opens_an_empty_field_named_for_the_kind() {
    let mut app = personas();
    run_act(&mut app, "New");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("New persona".to_owned()), Some(String::new())));
    assert_eq!(footer(&mut app), "enter: save, esc: back");
}

#[test]
fn a_taken_name_is_refused_and_the_field_stays_open() {
    let mut app = personas();
    run_act(&mut app, "New");
    submit(&mut app, "Ada");
    assert!(refused(&mut app).is_some());
    assert_eq!(field_text(&app).as_deref(), Some("Ada"));
}

#[test]
fn a_new_item_is_shown() {
    let mut app = bob();
    assert!(failure(&mut app).is_none() && on_rows(&mut app) && shown(&mut app) == "Bob");
}

#[test]
fn rename_opens_a_field_holding_the_name_and_shows_the_item_renamed() {
    let mut app = bob();
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Bob".to_owned())));
    erase(&mut app);
    submit(&mut app, "Robert");
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Robert");
}

#[test]
fn an_empty_name_field_is_refused() {
    let mut app = bob();
    set_field(&mut app, "Name", 0, " ");
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED));
}

#[test]
fn delete_asks_in_a_popup_naming_the_item_and_deletes_it() {
    let mut app = bob();
    select_row(&mut app, "Persona", 0);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ITEM, Some("Bob"));
    assert_ne!(note_row(&mut app), "Bob", "the line lives in the popup");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(failure(&mut app).is_none() && shown(&mut app) != "Bob", "the first item shown");
}

fn empty_kind() -> App {
    let mut app = library_box();
    highlight_kind(&mut app, Kind::ChatCompletions);
    app
}

#[test]
fn an_empty_kind_reads_two_lines_over_its_new_item_whose_actions_are_new_and_import() {
    let mut app = empty_kind();
    let (_, rows) = picker_box(&mut app);
    let right: Vec<&str> = (rows.iter().take(4)).map(|row| row.split('│').nth(1).unwrap().trim_end()).collect();
    let (heading, empty) = ("  No sampler presets (chat)", format!("  {EMPTY}"));
    assert_eq!(right, [heading, &empty, "", &format!("❯ {NEW_ITEM}")]);
    assert_eq!(acts(&mut app), ["New", "Import"]);
}

#[test]
fn enter_on_an_empty_kind_runs_its_only_action_and_esc_closes_the_field() {
    let mut app = empty_kind();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).0.as_deref(), Some("New sampler preset"));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app), "no menu behind it");
}

#[test]
fn an_empty_kinds_new_item_shows_on_the_item_row() {
    let mut app = empty_kind();
    press(&mut app, &[KeyCode::Enter]);
    submit(&mut app, "Warm");
    assert!(failure(&mut app).is_none() && shown(&mut app) == "Warm");
    assert_eq!(board(&mut app).current().unwrap().label, "Sampler preset");
    assert_hides(&mut app, EMPTY);
}

fn aria() -> App {
    let mut app = library_box();
    highlight_kind(&mut app, Kind::Character);
    board(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    press(&mut app, &[KeyCode::Right]);
    app
}

fn greetings() -> App {
    let mut app = aria();
    select_row(&mut app, "Greetings", 0);
    press(&mut app, &[KeyCode::Down]);
    app
}

fn checked(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter().map(|&(checkbox, text)| (checkbox.to_owned(), text.to_owned())).collect()
}

#[test]
fn a_characters_greetings_are_drawn_as_checkboxes_over_a_blank_one() {
    let mut app = aria();
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Greetings ")).unwrap();
    assert_eq!(drawn[at + 1..at + 4], ["    [x] Hi.", "    [x] Hello.", "    [ ]"], "{}", drawn.join("\n"));
}

#[test]
fn enter_flips_a_greetings_checkbox() {
    let mut app = greetings();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(sub_rows(&mut app, "Greetings"), checked(&[("[ ]", "Hi."), ("[x]", "Hello."), ("[ ]", "")]));
}

#[test]
fn a_greetings_text_is_edited_in_the_text_editor() {
    let mut app = greetings();
    run_act(&mut app, "Edit text");
    replace(&mut app, "Howdy.");
    ctrl(&mut app, 's');
    assert!(on_rows(&mut app));
    assert_eq!(sub_rows(&mut app, "Greetings")[0], ("[x]".to_owned(), "Howdy.".to_owned()));
}

#[test]
fn a_greetings_delete_asks_and_keep_keeps_it() {
    let mut app = greetings();
    run_act(&mut app, "Delete");
    asks_delete(&mut app, DELETE_ENTRY, Some("Hi."));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(sub_rows(&mut app, "Greetings").len(), 3);
}

#[test]
fn a_greetings_delete_deletes_it() {
    let mut app = greetings();
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(sub_rows(&mut app, "Greetings"), checked(&[("[x]", "Hello."), ("[ ]", "")]));
}

#[test]
fn the_blank_greeting_row_is_a_sub_row_with_no_actions() {
    let mut app = greetings();
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some(""));
    assert_eq!(footer(&mut app), "enter: change, esc: close");
}

#[test]
fn the_blank_greeting_row_adds_an_enabled_greeting_with_its_text_open() {
    let mut app = greetings();
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(written(&mut app).text(), "");
    app.handle_input(Event::Paste("Wel".to_owned()));
    type_text(&mut app, "come.");
    ctrl(&mut app, 's');
    let added = checked(&[("[x]", "Hi."), ("[x]", "Hello."), ("[x]", "Welcome."), ("[ ]", "")]);
    assert_eq!(sub_rows(&mut app, "Greetings"), added);
}

fn examples() -> App {
    let (mut app, _events) = start();
    let examples = json!({"example_messages": ["A: One.\nB: Two."]});
    app.runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", examples.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::Character);
    board(&mut app).show(Kind::Character, "Aria".to_owned());
    app.refresh();
    app
}

fn example_texts(app: &mut App) -> Vec<String> {
    sub_rows(app, "Example messages").into_iter().map(|(_, text)| text).collect()
}

#[test]
fn a_characters_examples_are_drawn_whole_over_a_muted_add_row() {
    let mut app = examples();
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Example messages ")).unwrap();
    assert_eq!(drawn[at + 1..at + 3], ["    A: One. B: Two.", &format!("    {NEW_EXAMPLE}")], "{}", drawn.join("\n"));
    let buffer = draw(&mut app, 120, 30);
    let y = row_of(&buffer, NEW_EXAMPLE);
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), NEW_EXAMPLE), y), P.muted);
}

#[test]
fn the_example_lists_own_row_opens_nothing_and_its_entries_take_actions() {
    let mut app = examples();
    open_row(&mut app, "Example messages");
    assert!(on_rows(&mut app));
    assert_eq!(footer(&mut app), "← →: switch pane, esc: close");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
}

#[test]
fn an_example_is_edited_whole_in_the_text_editor() {
    let mut app = examples();
    select_row(&mut app, "Example messages", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!((box_title(&mut app), written(&mut app).text()), ("Example 1".to_owned(), "A: One.\nB: Two."));
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "C: Three.");
    ctrl(&mut app, 's');
    assert_eq!(example_texts(&mut app), ["A: One.\nB: Two.\nC: Three.", NEW_EXAMPLE]);
}

#[test]
fn the_add_row_adds_a_blank_example_with_its_text_open() {
    let mut app = examples();
    select_row(&mut app, "Example messages", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    assert_eq!((box_title(&mut app), written(&mut app).text()), ("Example 2".to_owned(), ""));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(example_texts(&mut app), ["A: One.\nB: Two.", "", NEW_EXAMPLE]);
}

fn world_entries() -> App {
    let (mut app, _events) = start();
    let entries = json!({"entries": [{"comment": "The mill", "keys": ["mill"]}]});
    app.runtime.save_library_object(Kind::LoreBook, None, "World", entries.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::LoreBook);
    select_row(&mut app, "Entries", 0);
    app
}

#[test]
fn enter_flips_a_lore_entrys_checkbox() {
    let mut app = world_entries();
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(sub_rows(&mut app, "Entries")[0], ("[ ]".to_owned(), "The mill".to_owned()));
}

#[test]
fn the_add_row_opens_a_new_entrys_board_on_its_first_field() {
    let mut app = world_entries();
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(board(&mut app).rows[0].label, "Entry 2");
    assert_eq!(board(&mut app).current().unwrap().label, "Comment");
    assert_eq!(footer(&mut app), "enter: change, esc: back");
}

fn dragons() -> App {
    let mut app = world_entries();
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    set_field(&mut app, "Comment", 0, "Dragons");
    set_field(&mut app, "Keys", 0, "dragon, wyrm");
    set_field(&mut app, "Insertion order", 0, "7");
    open_row(&mut app, "Constant");
    pick(&mut app, "Position", 0, "After character");
    write_field(&mut app, "Content", 0, "Dragons nest on the ridge.");
    app
}

fn values(app: &mut App, labels: &[&str]) -> Vec<String> {
    labels.iter().map(|label| value_of(app, label, 0).0).collect()
}

#[test]
fn a_lore_entrys_board_edits_its_fields() {
    let mut app = dragons();
    let labels = ["Comment", "Keys", "Insertion order", "Constant", "Position", "Content"];
    let edited = ["Dragons", "dragon, wyrm", "7", "[x]", "After character", "Dragons nest on the ridge."];
    assert_eq!(values(&mut app, &labels), edited);
}

#[test]
fn esc_goes_back_from_an_entrys_board_to_its_row_in_the_book() {
    let mut app = dragons();
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("Dragons"));
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
}

#[test]
fn a_moved_entry_keeps_its_board() {
    let mut app = dragons();
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Move up");
    assert_eq!(sub_rows(&mut app, "Entries")[0].1, "Dragons");
    run_act(&mut app, "Edit");
    assert_eq!(value_of(&mut app, "Comment", 0).0, "Dragons");
}

fn save_books(app: &App, books: &Value) {
    for (name, entries) in books.as_object().unwrap() {
        let values = json!({"entries": entries});
        app.runtime.save_library_object(Kind::LoreBook, None, name, values.as_object().unwrap()).unwrap();
    }
}

fn entry_index(app: &mut App) -> Option<usize> {
    board(app).current().and_then(|row| row.entry.as_ref()?.index)
}

fn open_book(app: &mut App, name: &str) {
    command(app, "/library");
    highlight_kind(app, Kind::LoreBook);
    board(app).show(Kind::LoreBook, name.to_owned());
    app.refresh();
    select_row(app, "Entries", 0);
}

fn listed_entries(app: &mut App) -> Vec<String> {
    (board(app).rows.iter()).filter_map(|row| Some(row.entry.as_ref()?.text.clone())).collect()
}

fn filter_text(app: &mut App) -> String {
    library(app).filter().map(|filter| filter.text().to_owned()).unwrap_or_default()
}

fn three_books() -> App {
    let (mut app, _events) = start();
    save_books(
        &app,
        &json!({"World": [{"comment": "Mill", "keys": ["mill"], "insertion_order": 3}, {"comment": "Road"}],
               "Kingdoms": [], "Realm": []}),
    );
    open_book(&mut app, "World");
    press(&mut app, &[KeyCode::Down]);
    app
}

#[test]
fn a_duplicate_lands_below_its_entry_with_every_field_and_the_cursor_on_it() {
    let mut app = three_books();
    run_act(&mut app, "Duplicate");
    assert_eq!(
        (listed_entries(&mut app), entry_index(&mut app)),
        (vec!["Mill".to_owned(), "Mill".to_owned(), "Road".to_owned(), NEW_ENTRY.to_owned()], Some(1))
    );
    run_act(&mut app, "Edit");
    assert_eq!(values(&mut app, &["Keys", "Insertion order"]), ["mill", "3"]);
}

#[test]
fn copy_to_book_lists_the_other_books() {
    let mut app = three_books();
    run_act(&mut app, "Copy to book");
    assert_eq!(list_labels(&mut app), ["Kingdoms", "Realm"]);
    assert_eq!(footer(&mut app), "enter: choose, esc: back");
}

#[test]
fn typing_narrows_the_other_books_and_says_when_none_matches() {
    let mut app = three_books();
    run_act(&mut app, "Copy to book");
    type_text(&mut app, "rE");
    let narrowed = (list_labels(&mut app), footer(&mut app));
    assert_eq!(narrowed, (vec!["Realm".to_owned()], "enter: choose, esc: clear".into()));
    type_text(&mut app, "x");
    assert_shows(&mut app, "No matches for \"rEx\".");
}

#[test]
fn esc_clears_the_books_typed_text_first_then_backs_to_the_menu() {
    let mut app = three_books();
    run_act(&mut app, "Copy to book");
    type_text(&mut app, "rE");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(list_labels(&mut app), ["Kingdoms", "Realm"]);
    backs_to_menu(&mut app, "Copy to book");
}

#[test]
fn a_copy_to_another_book_says_so_and_keeps_the_entry() {
    let mut app = three_books();
    run_act(&mut app, "Copy to book");
    choose(&mut app, "Kingdoms");
    assert_eq!(take_report(&mut app), Some(Report::Notice("Copied “Mill” to Kingdoms.".to_owned())));
    assert_eq!((listed_entries(&mut app).len(), entry_index(&mut app), on_rows(&mut app)), (3, Some(0), true));
    pick(&mut app, "Lore book", 0, "Kingdoms");
    select_row(&mut app, "Entries", 0);
    assert_eq!(listed_entries(&mut app), ["Mill", NEW_ENTRY]);
}

#[test]
fn a_move_to_another_book_says_so_and_leaves_the_cursor_in_its_place() {
    let mut app = three_books();
    run_act(&mut app, "Move to book");
    choose(&mut app, "Realm");
    assert_eq!(take_report(&mut app), Some(Report::Notice("Moved “Mill” to Realm.".to_owned())));
    let left = (listed_entries(&mut app), entry_text(&mut app));
    assert_eq!(left, (vec!["Road".to_owned(), NEW_ENTRY.to_owned()], Some("Road".to_owned())));
}

#[test]
fn a_move_to_a_book_gone_meanwhile_is_refused_on_the_note_line() {
    let mut app = three_books();
    run_act(&mut app, "Move to book");
    app.runtime.delete_preset(Kind::LoreBook, "Realm").unwrap();
    choose(&mut app, "Realm");
    assert_eq!(refused(&mut app).as_deref(), Some("No lore book is named \"Realm\"."));
    assert_eq!(listed_entries(&mut app).len(), 3);
}

fn filtering() -> App {
    let (mut app, _events) = start();
    save_books(
        &app,
        &json!({"World": [{"comment": "Mill", "content": "Flour."}, {"keys": ["road"], "secondary_keys": ["Bridge"]},
                         {"comment": "Inn", "content": "The old MILL road."}],
               "Kingdoms": []}),
    );
    open_book(&mut app, "World");
    app
}

fn filtered(word: &str) -> App {
    let mut app = filtering();
    type_text(&mut app, word);
    app
}

#[test]
fn an_empty_filter_draws_no_line() {
    assert!(!drawn_rows(&mut filtering())[0].contains('🔍'));
}

#[test]
fn typing_on_a_books_entries_filters_them_by_comment_or_content_in_any_case_under_a_filter_line() {
    let mut app = filtered("mill");
    assert_eq!(listed_entries(&mut app), ["Mill", "Inn", NEW_ENTRY]);
    assert!(drawn_rows(&mut app)[0].contains("🔍 mill"));
    assert_eq!(value_of(&mut app, "Entries", 0).0, "3 of 3 enabled", "the whole book counted");
    assert_eq!(footer(&mut app), "← →: switch pane, esc: clear");
}

#[test]
fn a_filtered_entry_offers_no_moves() {
    let mut app = filtered("mill");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(acts(&mut app), ["Edit", "Duplicate", "Move to book", "Copy to book", "Delete"]);
}

#[test]
fn left_and_right_switch_panes_keeping_the_filter() {
    let mut app = filtered("mill");
    press(&mut app, &[KeyCode::Left, KeyCode::Right]);
    assert_eq!((filter_text(&mut app), on_rows(&mut app)), ("mill".to_owned(), true));
}

fn bridged() -> App {
    let mut app = filtered("mill");
    press(&mut app, &[KeyCode::Down]);
    press(&mut app, &[KeyCode::Backspace; 4]);
    type_text(&mut app, "BRIDGE");
    app
}

#[test]
fn a_filter_matches_a_secondary_key_with_the_highlight_on_the_first_entry_left() {
    let mut app = bridged();
    assert_eq!(listed_entries(&mut app), ["road", NEW_ENTRY]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("road"));
}

#[test]
fn an_entrys_board_goes_back_to_the_filtered_list() {
    let mut app = bridged();
    run_act(&mut app, "Edit");
    press(&mut app, &[KeyCode::Esc]);
    let back = (listed_entries(&mut app), entry_text(&mut app));
    assert_eq!(back, (vec!["road".into(), NEW_ENTRY.into()], Some("road".into())));
}

#[test]
fn typing_off_the_entries_rows_filters_nothing() {
    let mut app = filtered("BRIDGE");
    select_row(&mut app, "Lore book", 0);
    type_text(&mut app, "x");
    assert_eq!(filter_text(&mut app), "BRIDGE");
}

#[test]
fn esc_clears_the_filter_first_and_leaves_the_library_open() {
    let mut app = filtered("BRIDGE");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((filter_text(&mut app), listed_entries(&mut app).len()), (String::new(), 4));
    assert!(app.boxes.last().and_then(content::<Library>).is_some());
}

fn matching_nothing() -> App {
    let mut app = filtered("zzz");
    assert_eq!(listed_entries(&mut app), [NEW_ENTRY], "the new entry row stays");
    app
}

#[test]
fn a_rename_keeps_the_filter() {
    let mut app = matching_nothing();
    select_row(&mut app, "Lore book", 0);
    run_act(&mut app, "Rename");
    erase(&mut app);
    submit(&mut app, "Realm");
    assert_eq!((shown(&mut app), filter_text(&mut app)), ("Realm".to_owned(), "zzz".to_owned()));
}

#[test]
fn another_tab_clears_the_filter() {
    let mut app = matching_nothing();
    highlight_kind(&mut app, Kind::Character);
    highlight_kind(&mut app, Kind::LoreBook);
    assert_eq!(filter_text(&mut app), "");
}

#[test]
fn another_book_clears_the_filter() {
    let mut app = matching_nothing();
    pick(&mut app, "Lore book", 0, "Kingdoms");
    assert_eq!(filter_text(&mut app), "");
}

#[test]
fn another_box_clears_the_filter() {
    let mut app = matching_nothing();
    select_row(&mut app, "Lore book", 0);
    run_act(&mut app, "Import");
    assert!(matches!(app.boxes.last(), Some(Surface::Files(_))));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((filter_text(&mut app), listed_entries(&mut app).len()), (String::new(), 4));
}

#[test]
fn a_filtered_page_is_the_rows_under_the_filter_line() {
    let (mut app, _events) = start();
    let long: Vec<Value> = (0..40).map(|at| json!({"comment": format!("Entry {at}")})).collect();
    save_books(&app, &json!({"Long": long}));
    open_book(&mut app, "Long");
    type_text(&mut app, "entry");
    draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::PageDown]);
    let rows = usize::from(app.box_content().0.height) - 1;
    assert_eq!(board(&mut app).offset, rows);
}

fn sorted_world() -> App {
    let (mut app, _events) = start();
    let entry = |comment: &str, order: i64| json!({"comment": comment, "insertion_order": order});
    save_books(&app, &json!({"World": [entry("beta", 101), entry("Alpha", 100), entry("gamma", 105)]}));
    command(&mut app, "/library");
    app
}

fn on_alpha() -> App {
    let mut app = sorted_world();
    highlight_kind(&mut app, Kind::LoreBook);
    select_row(&mut app, "Entries", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    app
}

#[test]
fn the_librarys_title_names_a_books_entry_order() {
    let mut app = sorted_world();
    assert_eq!(box_title(&mut app), "Library");
    highlight_kind(&mut app, Kind::LoreBook);
    assert_eq!(box_title(&mut app), "Library — Book order ↑");
}

#[test]
fn ctrl_o_and_ctrl_t_sort_no_entries() {
    let mut app = on_alpha();
    for key in ['o', 't'] {
        ctrl(&mut app, key);
    }
    assert_eq!(box_title(&mut app), "Library — Book order ↑");
}

#[test]
fn alt_s_sorts_the_entries_by_comment_ignoring_case_keeping_the_highlight() {
    let mut app = on_alpha();
    alt(&mut app, 's');
    assert_eq!(box_title(&mut app), "Library — Comment ↑");
    assert_eq!(listed_entries(&mut app), ["Alpha", "beta", "gamma", NEW_ENTRY]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("Alpha"));
}

fn by_insertion_descending() -> App {
    let mut app = on_alpha();
    alt(&mut app, 's');
    alt(&mut app, 's');
    alt(&mut app, '>');
    app
}

#[test]
fn alt_gt_sets_descending_rather_than_flipping_and_is_saved() {
    let mut app = by_insertion_descending();
    alt(&mut app, '>');
    assert_eq!(box_title(&mut app), "Library — Insertion order ↓");
    assert_eq!((app.ui.lore_entry_sort_by, app.ui.lore_entry_sort_ascending), (LoreEntrySortBy::InsertionOrder, false));
}

#[test]
fn a_sort_in_view_leaves_the_books_own_order() {
    let mut app = by_insertion_descending();
    alt(&mut app, 's');
    alt(&mut app, '<');
    assert_eq!(box_title(&mut app), "Library — Book order ↑");
    assert_eq!(listed_entries(&mut app), ["beta", "Alpha", "gamma", NEW_ENTRY]);
}

#[test]
fn a_duplicate_in_a_sorted_view_lands_by_its_entry_with_the_cursor_on_it() {
    let mut app = by_insertion_descending();
    press(&mut app, &[KeyCode::Up]);
    run_act(&mut app, "Duplicate");
    assert_eq!(listed_entries(&mut app), ["gamma", "beta", "beta", "Alpha", NEW_ENTRY]);
    assert_eq!(entry_index(&mut app), Some(1));
}

#[test]
fn an_entrys_board_shows_no_order() {
    let mut app = on_alpha();
    run_act(&mut app, "Edit");
    assert_eq!(box_title(&mut app), "Library");
}

fn mill_entry() -> App {
    let (mut app, _events) = start();
    let entries = json!({"entries": [{"keys": ["mill"]}]});
    app.runtime.save_library_object(Kind::LoreBook, None, "World", entries.as_object().unwrap()).unwrap();
    command(&mut app, "/library");
    highlight_kind(&mut app, Kind::LoreBook);
    select_row(&mut app, "Entries", 0);
    press(&mut app, &[KeyCode::Down]);
    run_act(&mut app, "Edit");
    app
}

#[test]
fn an_entrys_whole_words_row_lists_default_yes_and_no() {
    let mut app = mill_entry();
    open_row(&mut app, "Match whole words");
    assert_eq!(list_labels(&mut app), ["Default", "Yes", "No"]);
}

#[test]
fn an_entrys_scan_depth_notes_its_bounds() {
    let mut app = mill_entry();
    let note = with_row(&mut app, "Scan depth", 0, |row| row.note.clone());
    assert_eq!(note.as_deref(), Some("min 0 · max 1000 · step 1"));
}

#[test]
fn an_entrys_character_filter_offers_every_character() {
    let mut app = mill_entry();
    select_row(&mut app, "Characters", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Aria", "Assistant"]);
}

#[test]
fn an_entrys_matching_rows_show_what_was_picked_checked_and_listed() {
    let mut app = mill_entry();
    open_row(&mut app, "Selective");
    pick(&mut app, "Secondary logic", 0, "Not all secondary keys");
    pick(&mut app, "Match whole words", 0, "No");
    set_field(&mut app, "Scan depth", 0, "4");
    select_row(&mut app, "Characters", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    choose(&mut app, "Aria");
    open_row(&mut app, "Exclude listed characters");
    select_row(&mut app, "Generation types", 0);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
    let labels = [
        "Selective",
        "Secondary logic",
        "Match whole words",
        "Scan depth",
        "Exclude listed characters",
        "Generation types",
    ];
    let shown = ["[x]", "Not all secondary keys", "No", "4", "[x]", "Send, Swipe"];
    assert_eq!(values(&mut app, &labels), shown);
    assert_eq!(sub_rows(&mut app, "Characters")[0].1, "Aria");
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
