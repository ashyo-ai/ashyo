use ashyo::view::ADD_LORE_BOOK;

use super::*;

fn top_k(integer: bool) -> Field {
    Field::new(Target::Sampler("top_k"), Control::Number, json!(40)).integer(integer, None, None, None)
}

#[test]
fn an_integer_field_reads_trimmed_whole_numbers_signed_and_empty_as_unset() {
    let field = top_k(true);
    assert_eq!((field.text(), field.parse(" 12 "), field.parse("")), ("40".to_owned(), Ok(json!(12)), Ok(json!(null))));
    assert!(field.admits('-', 0, ""), "an integer no bound keeps from zero is signed");
    assert_eq!(field.parse("1.5"), Err("\"1.5\" is not a number.".to_owned()));
}

#[test]
fn a_real_field_reads_a_fraction() {
    assert_eq!(top_k(false).parse("1.5"), Ok(json!(1.5)));
}

#[test]
fn a_list_field_is_one_entry_a_line_dropping_the_blank_ones() {
    let list = Field::new(Target::GlobalBans, Control::BannedTokens, json!(["a", "b"]));
    assert_eq!((list.text(), list.parse("a\n\n c \n")), ("a\nb".to_owned(), Ok(json!(["a", "c"]))));
}

#[test]
fn a_cleared_json_field_is_unset() {
    let bias = Field::new(Target::Sampler("logit_bias"), Control::Json, json!({"1": 5}));
    assert_eq!(bias.parse(" \n"), Ok(json!(null)));
}

#[test]
fn a_secret_field_shows_nothing_and_reads_its_text() {
    let secret = Field::new(Target::Connection("api_key"), Control::Secret, json!(null));
    assert_eq!((secret.text(), secret.parse("k")), (String::new(), Ok(json!("k"))));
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
    ] {
        assert_eq!(field.stepped(text, up).as_deref(), stepped, "{text:?}: {why}");
    }
}

fn first_start() -> App {
    launch_on(runtime_with(None)).0
}

#[test]
fn a_first_start_opens_the_connection_defaults_over_the_picker_dimming_the_screen_once() {
    let mut app = first_start();
    assert!(matches!(app.boxes[..], [Surface::Picker(_), Surface::Board(_)]));
    assert_eq!((settings_category(&mut app), settings(&mut app).chat_id.clone()), (Category::Connection, None));
    assert_eq!(base_of(&draw(&mut app, 120, 30)), dim(P.base, P.base));
    assert_eq!(row(&draw(&mut app, 80, 13), 4).trim(), FIRST_RUN, "the hint keeps a one-row box's only row");
}

#[test]
fn a_notice_takes_the_first_start_lines_place_in_the_footer_before_the_rows_note_and_the_content_until_the_next_key() {
    let mut app = first_start();
    app.report(Report::Notice("Imported 1 message.".to_owned()));
    assert_eq!(footer_rows(&mut app)[1..3], ["No saved presets.", "Imported 1 message."], "above the keys");
    assert_eq!(app.aside(), None, "nothing on the notice line under the box");
    assert_eq!(row(&draw(&mut app, 80, 16), 6).trim(), "Imported 1 message.", "the note's row");
    assert_eq!(row(&draw(&mut app, 80, 14), 4).trim(), "Imported 1 message.", "the blank row and content give way");
    press(&mut app, &[KeyCode::F(5)]);
    assert_eq!(footer_rows(&mut app)[1..3], ["No saved presets.", FIRST_RUN]);
}

#[test]
fn esc_closes_the_first_starts_settings_onto_the_picker() {
    let mut app = first_start();
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]));
    assert_hides(&mut app, FIRST_RUN);
}

fn settings_box() -> (App, String) {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    command(&mut app, "/settings");
    (app, id)
}

#[test]
fn the_settings_box_lists_the_categories_beside_the_rows_named_left_valued_right() {
    let (mut app, _) = settings_box();
    let (title, rows) = picker_box(&mut app);
    assert_eq!(title, SETTINGS);
    assert!(rows[0].starts_with("»General       │ ") && rows[1].starts_with(" Appearance    │"), "{rows:?}");
    let idle = right_pane(&rows[0]).unwrap().trim_end();
    assert!(idle.starts_with(" Close idle chats after ") && idle.ends_with(" 4"), "no fill off focus: {idle:?}");
}

#[test]
fn a_narrow_settings_box_puts_its_divider_at_half_the_content() {
    let (mut app, _) = settings_box();
    let buffer = draw(&mut app, 36, 30);
    let (_, _, window) = app.box_areas();
    assert_eq!((window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│"), Some(window.x + 10));
}

#[test]
fn the_highlighted_rows_note_sits_between_the_rule_and_the_keys() {
    let (mut app, _) = settings_box();
    let note = [
        "Close a parked chat once it has been idle this many hours, freeing its memory. 0",
        "keeps every chat open.",
        "← →: switch pane, esc: close",
    ];
    assert_eq!(footer_rows(&mut app)[1..], note);
}

#[test]
fn the_samplers_category_is_inert_and_stepped_over_without_a_protocol() {
    let (mut app, _) = settings_box();
    let buffer = draw(&mut app, 120, 30);
    let (_, _, window) = app.box_areas();
    assert_eq!(fg_at(&buffer, window.x + 1, window.y + 3), P.muted);
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(settings_category(&mut app), Category::Prompt);
}

fn connection_rows() -> App {
    let (mut app, _) = settings_box();
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    app
}

#[test]
fn a_categorys_rows_open_with_its_status_a_blank_line_and_its_heading() {
    let mut app = connection_rows();
    let (_, rows) = picker_box(&mut app);
    assert!(
        rows[0].contains("│  No unsaved changes.") && rows[1].ends_with('│') && rows[2].contains("│  Preset"),
        "{rows:?}"
    );
    assert!(rows[3].contains("  Preset") && rows[3].ends_with("None"));
}

#[test]
fn right_moves_the_highlight_to_the_rows_and_the_lists_grow_into_a_missing_note() {
    let (mut app, _) = settings_box();
    draw(&mut app, 120, 30);
    let lists = app.box_content().height;
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Right]);
    let rows = picker_box(&mut app).1;
    assert!(rows[2].starts_with(" Connection    │") && rows[3].contains("│ »  Preset"), "{rows:?}");
    assert_eq!(footer_rows(&mut app)[1..], ["enter: change, tab: actions, esc: close"]);
    assert_eq!(app.box_content().height, lists + 2);
}

#[test]
fn the_rows_highlight_steps_over_headings_and_stops_at_the_last_row() {
    let mut app = connection_rows();
    press(&mut app, &[KeyCode::Right, KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(board(&mut app).current().unwrap().label, "Connection", "headings are stepped over");
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(board(&mut app).current().unwrap().label, "Connection", "the last row stops");
}

#[test]
fn a_click_on_a_settings_row_highlights_it_and_gives_its_pane_the_keys() {
    let mut app = connection_rows();
    let (rows, window) = (picker_box(&mut app).1, app.box_content());
    let y = window.y + rows.iter().position(|row| row.contains("Provider ")).unwrap() as u16;
    click(&mut app, window.right() - 2, y);
    assert_eq!((board(&mut app).on_rows, board(&mut app).current().unwrap().label.as_str()), (true, "Provider"));
}

#[test]
fn a_click_on_a_category_highlights_it_and_one_on_a_heading_or_an_unavailable_category_does_nothing() {
    let mut app = connection_rows();
    press(&mut app, &[KeyCode::Right]);
    let (rows, window) = (picker_box(&mut app).1, app.box_content());
    let at = |text: &str| window.y + rows.iter().position(|row| row.contains(text)).unwrap() as u16;
    click(&mut app, window.right() - 2, at("│  Route"));
    click(&mut app, window.x + 2, at("Samplers"));
    let current = (settings_category(&mut app), board(&mut app).on_rows, board(&mut app).cursor);
    assert_eq!(current, (Category::Connection, true, 1), "the heading and Samplers take no click");
    click(&mut app, window.x + 2, at("Prompt"));
    assert_eq!((settings_category(&mut app), board(&mut app).on_rows), (Category::Prompt, false));
}

#[test]
fn a_click_on_a_row_of_an_open_choice_list_highlights_it() {
    let mut app = connection_rows();
    open_row(&mut app, "Provider");
    let (labels, rows, window) = (list_labels(&mut app), picker_box(&mut app).1, app.box_content());
    let y = window.y + rows.iter().position(|row| row.contains(&format!(" {}", labels[2]))).unwrap() as u16;
    click(&mut app, window.right() - 2, y);
    assert_eq!(box_list(&mut app).cursor, 2);
}

#[test]
fn a_click_on_a_row_does_nothing_while_an_inline_field_is_open() {
    let (mut app, _) = settings_box();
    press(&mut app, &[KeyCode::Right, KeyCode::Enter]);
    let window = (draw(&mut app, 120, 30), app.box_content()).1;
    click(&mut app, window.right() - 2, window.y + 1);
    assert!(matches!(board_mode(&mut app), BoardMode::Edit(_)) && board(&mut app).cursor == 0);
}

fn overflowing() -> (App, Rect) {
    let mut app = connection_rows();
    press(&mut app, &[KeyCode::Right]);
    pick(&mut app, "Preset", 0, "Local · KoboldCPP · Text Completions");
    draw(&mut app, 80, 24);
    let (_, _, window) = app.box_areas();
    (app, window)
}

#[test]
fn a_page_of_overflowing_rows_leaves_the_highlight() {
    let (mut app, _) = overflowing();
    assert!(board(&mut app).rows.len() + 2 > usize::from(app.box_content().height), "the rows overflow");
    let cursor = board(&mut app).cursor;
    press(&mut app, &[KeyCode::PageDown]);
    draw(&mut app, 80, 24);
    assert!(board(&mut app).cursor == cursor && board(&mut app).offset > 0);
    press(&mut app, &[KeyCode::PageUp]);
    draw(&mut app, 80, 24);
    assert_eq!(board(&mut app).offset, 0);
}

#[test]
fn the_wheel_scrolls_the_rows_under_it_and_not_the_categories_that_fit() {
    let (mut app, window) = overflowing();
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 20, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!(board(&mut app).offset, 3);
    mouse(&mut app, MouseEventKind::ScrollDown, window.x + 1, window.y + 1);
    draw(&mut app, 80, 24);
    assert_eq!((board(&mut app).offset, board(&mut app).category_offset), (3, 0));
}

fn up_after(lead: impl Fn(Rect) -> Event) -> [Vec<String>; 2] {
    let inputs = |window: Rect| {
        let up = turn(MouseEventKind::ScrollUp, window.x + 20, window.y + 1);
        [vec![lead(window); usize::from(window.height)], vec![up]].concat()
    };
    apart_and_within_a_frame(|| overflowing().0, (80, 24), inputs)
}

#[test]
fn a_wheel_turn_in_the_frame_of_the_downs_before_it_scrolls_from_where_they_left_the_rows() {
    let [apart, within] = up_after(|_| Event::Key(key(KeyCode::Down)));
    assert_eq!(within, apart);
}

#[test]
fn a_wheel_turn_back_up_in_the_frame_of_turns_past_the_end_starts_from_the_end() {
    let [apart, within] = up_after(|window| turn(MouseEventKind::ScrollDown, window.x + 20, window.y + 1));
    assert_eq!(within, apart);
}

#[test]
fn the_highlight_leaves_a_category_no_longer_offered() {
    let (mut app, id) = settings_box();
    pick_preset(&mut app);
    open_category(&mut app, Category::Samplers);
    app.runtime.update_chat_settings(&id, &settings_patch!(connection_preset: Patch::Clear)).unwrap();
    app.refresh();
    assert_eq!(settings_category(&mut app), Category::Connection);
}

fn pick_preset(app: &mut App) {
    open_category(app, Category::Connection);
    pick(app, "Preset", 0, "Local · KoboldCPP · Text Completions");
}

const INHERITED_PORT: &str = "5001";

fn assert_refused_in_footer(app: &mut App, reason: &str) {
    assert_eq!(refused(app).as_deref(), Some(reason), "no notice");
    let (buffer, content, window) = (draw(app, 120, 30), app.box_content(), app.box_areas().2);
    let mut rows = content.bottom()..window.bottom();
    let note = rows.find(|&y| cells(&buffer, y, window.x, window.right()).trim_end() == reason);
    let note = note.unwrap_or_else(|| panic!("{reason:?} not in the footer's note rows"));
    assert_eq!((fg_at(&buffer, window.x, note), matches!(board_mode(app), BoardMode::Edit(_))), (P.error, true));
}

fn connection_settings() -> App {
    let (mut app, _events) = start();
    new_chat(&mut app);
    open_settings(&mut app, Category::Connection);
    app
}

fn local() -> App {
    let mut app = connection_settings();
    pick_preset(&mut app);
    app
}

#[test]
fn the_connection_preset_lists_its_options_in_place_on_the_current_one() {
    let mut app = connection_settings();
    assert_eq!(value_of(&mut app, "Provider", 0).0, "No provider selected");
    open_row(&mut app, "Preset");
    let listed = (list_labels(&mut app), box_list(&mut app).cursor);
    assert_eq!(listed, (vec!["None".to_owned(), "Local · KoboldCPP · Text Completions".to_owned()], 0));
}

#[test]
fn the_rows_read_the_chosen_preset() {
    let mut app = local();
    assert!(failure(&mut app).is_none() && on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Port", 0), (INHERITED_PORT.to_owned(), false));
}

#[test]
fn a_number_rows_editor_shows_its_bounds_and_keys() {
    let mut app = local();
    open_row(&mut app, "Port");
    assert_eq!(footer_rows(&mut app)[1..], ["min 1 · max 65535 · step 1", "enter: save, esc: cancel"]);
}

#[test]
fn a_value_out_of_range_is_refused_in_the_footer_until_esc() {
    let mut app = local();
    open_row(&mut app, "Port");
    replace(&mut app, "70000");
    press(&mut app, &[KeyCode::Enter]);
    let range = "Port must be between 1 and 65535.";
    assert_refused_in_footer(&mut app, range);
    type_text(&mut app, "1");
    assert_eq!(note_row(&mut app), range, "typing keeps it");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(note_row(&mut app), "min 1 · max 65535 · step 1");
}

fn port_set() -> App {
    let mut app = local();
    set_field(&mut app, "Port", 0, "5003");
    app
}

#[test]
fn an_overridden_value_is_marked_in_the_warning_role_counting_one_unsaved_change() {
    let mut app = port_set();
    assert_eq!(value_of(&mut app, "Port", 0), ("5003".to_owned(), true));
    press(&mut app, &[KeyCode::Up]);
    let buffer = draw(&mut app, 120, 30);
    let y = row_of(&buffer, "∗ Port");
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, y), "∗ Port"), y), P.warning, "off the highlight");
    assert_shows(&mut app, "1 unsaved change.");
}

#[test]
fn an_override_mark_sits_in_its_childs_two_columns() {
    let mut app = port_set();
    let right = right_rows(&mut app);
    let columns = section_columns(&right, "Endpoint");
    let port = right.iter().find(|row| row.contains("∗ Port")).unwrap();
    assert_eq!((column_of(port, "∗ "), column_of(port, "Port")), columns, "{port:?}");
}

#[test]
fn an_overridden_row_notes_what_it_inherits_and_offers_a_reset_keeping_the_note_under_its_menu() {
    let mut app = port_set();
    assert_shows(&mut app, &format!("Inherits: {INHERITED_PORT}"));
    assert_eq!(acts(&mut app), ["Reset"]);
    press(&mut app, &[KeyCode::Tab]);
    let kept = [
        format!("Inherits: {INHERITED_PORT} · min 1 · max 65535 · step 1"),
        "↑↓: move, enter: choose, esc: back".to_owned(),
    ];
    assert_eq!(footer_rows(&mut app)[1..], kept);
}

#[test]
fn reset_puts_back_the_inherited_value_and_closes_the_menu() {
    let mut app = port_set();
    run_act(&mut app, "Reset");
    assert!(on_rows(&mut app));
    assert_shows(&mut app, "No unsaved changes.");
    assert_eq!(value_of(&mut app, "Port", 0), (INHERITED_PORT.to_owned(), false));
}

fn local_samplers() -> App {
    let mut app = local();
    open_category(&mut app, Category::Samplers);
    app
}

#[test]
fn the_samplers_preset_names_its_protocol() {
    assert_shows(&mut local_samplers(), "Preset (Text Completions)");
}

#[test]
fn a_value_the_runtime_refuses_stays_in_its_field() {
    let mut app = local_samplers();
    set_field(&mut app, "Top P", 0, "9");
    assert!(refused(&mut app).is_some());
    let BoardMode::Edit(editor) = &board(&mut app).mode else { panic!("the refused value stays in the field") };
    assert_eq!(editor.text(), "9");
}

#[test]
fn a_value_that_is_no_number_is_refused_in_the_footer() {
    let mut app = local_samplers();
    set_field(&mut app, "Temperature", 0, "1..2");
    assert_refused_in_footer(&mut app, "\"1..2\" is not a number.");
}

fn warm_temperature() -> App {
    let mut app = local_samplers();
    set_field(&mut app, "Temperature", 0, "0.7");
    app
}

#[test]
fn a_sampler_override_notes_its_default() {
    let mut app = warm_temperature();
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), true));
    assert_shows(&mut app, "Default: 1.0");
}

#[test]
fn an_unselected_preset_offers_no_save_rename_or_delete() {
    let mut app = warm_temperature();
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Reset all", "Neutralize"]);
}

fn saving_as() -> App {
    let mut app = warm_temperature();
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save as");
    app
}

#[test]
fn save_as_opens_a_name_field_with_its_keys_that_tab_types_nothing_into() {
    let mut app = saving_as();
    let field = (asked(&app), field_text(&app), box_title(&mut app));
    assert_eq!(
        field,
        ((Some("Save as".to_owned()), None, Vec::new()), Some("Untitled".to_owned()), SETTINGS.to_owned())
    );
    assert_eq!(footer(&mut app), "enter: save, esc: back");
    backs_to_menu(&mut app, "Save as");
    chord(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(field_text(&app).as_deref(), Some("Untitled"));
}

#[test]
fn a_blank_preset_name_is_refused_under_its_field_which_stays_open() {
    let mut app = saving_as();
    erase(&mut app);
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_eq!((refused(&mut app).as_deref(), field_text(&app).as_deref()), (Some(NAME_REQUIRED), Some(" ")));
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, NAME_REQUIRED);
    assert!(row(&buffer, at - 2).ends_with("  Save as"), "under the field:\n{}", rows(&buffer).join("\n"));
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, at), NAME_REQUIRED), at), P.error);
}

fn warm() -> App {
    let mut app = saving_as();
    erase(&mut app);
    submit(&mut app, "Warm");
    app
}

#[test]
fn a_saved_preset_is_selected_holding_the_override() {
    let mut app = warm();
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warm");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.7".to_owned(), false));
}

#[test]
fn a_selected_preset_with_changes_offers_save_and_reset_beside_rename_and_delete() {
    let mut app = warm();
    set_field(&mut app, "Temperature", 0, "1.2");
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete", "Reset all", "Neutralize"]);
}

#[test]
fn a_switch_over_changes_offers_saving_them_first() {
    let mut app = warm();
    set_field(&mut app, "Temperature", 0, "1.2");
    select_row(&mut app, "Preset", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "None");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(highlighted(&app).as_deref(), Some("Save then switch"));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No unsaved changes.");
}

#[test]
fn rename_opens_a_field_holding_the_presets_name_and_renames_it() {
    let mut app = warm();
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Rename");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Warm".to_owned())));
    erase(&mut app);
    submit(&mut app, "Warmer");
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Warmer");
}

#[test]
fn a_presets_delete_asks_and_keep_keeps_it() {
    let mut app = warm();
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete preset?", None);
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back");
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == "Warm");
}

#[test]
fn a_presets_delete_deletes_it() {
    let mut app = warm();
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "None");
    assert_shows(&mut app, "No saved presets.");
}

#[test]
fn a_boolean_row_flips_on_enter() {
    let mut app = local();
    let before = value_of(&mut app, "Auto-update on connect", 0).0;
    open_row(&mut app, "Auto-update on connect");
    assert_ne!(value_of(&mut app, "Auto-update on connect", 0).0, before);
}

#[test]
fn a_text_row_edits_in_its_row_and_esc_puts_the_value_back() {
    let mut app = local();
    open_row(&mut app, "Address");
    assert_eq!(footer(&mut app), "enter: save, esc: cancel");
    replace(&mut app, "127.0.0.2");
    assert!(picker_box(&mut app).1.iter().any(|row| row.contains("│    Address  127.0.0.2")));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Address", 0).0 == "127.0.0.1");
}

#[test]
fn a_text_row_saves_its_value() {
    let mut app = local();
    set_field(&mut app, "Address", 0, "127.0.0.2");
    assert_eq!(value_of(&mut app, "Address", 0), ("127.0.0.2".to_owned(), true));
}

#[test]
fn an_enum_row_lists_its_options_on_enter() {
    let mut app = local();
    open_row(&mut app, "Protocol");
    assert_eq!(list_labels(&mut app), ["Text Completions"]);
}

fn banned(app: &mut App) -> String {
    value_of(app, "Banned tokens/strings", 0).0
}

#[test]
fn a_list_row_takes_one_entry_a_line_and_a_pasted_break_of_any_kind() {
    let mut app = local_samplers();
    assert_eq!(value_of(&mut app, "Global bans", 0).0, "None");
    open_row(&mut app, "Banned tokens/strings");
    type_text(&mut app, "one");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    submit(&mut app, "two");
    assert_eq!(banned(&mut app), "one, two");
    press(&mut app, &[KeyCode::Enter]);
    ctrl(&mut app, 'a');
    app.handle_input(Event::Paste("three\rfour\r\nfive".to_owned()));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(banned(&mut app), "three, four, five");
}

#[test]
fn a_json_row_refuses_invalid_json_and_saves_valid_json() {
    let mut app = local_samplers();
    set_field(&mut app, "Logit bias", 0, "{\"1\":");
    let refusal = refused(&mut app).unwrap();
    assert!(refusal.starts_with("Invalid JSON: "), "{refusal}");
    replace(&mut app, "{\"1\": -1}");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(failure(&mut app), None);
}

fn on_openrouter_samplers() -> App {
    let mut app = local();
    pick(&mut app, "Provider", 0, "OpenRouter");
    app
}

#[test]
fn the_providers_protocol_follows_it() {
    assert_eq!(value_of(&mut on_openrouter_samplers(), "Protocol", 0).0, "Chat Completions");
}

#[test]
fn a_nullable_samplers_options_put_unset_first_and_open_on_its_value() {
    let mut app = on_openrouter_samplers();
    open_category(&mut app, Category::Samplers);
    open_row(&mut app, "Reasoning effort");
    assert_eq!(list_labels(&mut app), ["Unset", "none", "minimal", "low", "medium", "high", "xhigh"]);
    choose(&mut app, "high");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "high");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(box_list(&mut app).cursor, 5);
    choose(&mut app, "Unset");
    assert_eq!(value_of(&mut app, "Reasoning effort", 0).0, "Unset");
}

#[test]
fn each_sampler_group_is_its_heading_over_its_fields() {
    let mut app = local_samplers();
    let (_, rows) = picker_box(&mut app);
    let rows: Vec<&str> = rows.iter().map(|row| row.split('│').nth(1).unwrap_or_default().trim()).collect();
    let at = rows.iter().position(|row| *row == "Output").unwrap_or_else(|| panic!("no heading: {rows:?}"));
    let labels: Vec<&str> = rows[at + 1..at + 3].iter().map(|row| row.split("  ").next().unwrap()).collect();
    assert_eq!(labels, ["Max length", "Seed"], "{rows:?}");
    assert_eq!(rows[at + 4], "Sampling", "{rows:?}");
    assert!(rows[at + 5].starts_with("Temperature"), "{rows:?}");
}

fn edited(app: &mut App) -> String {
    match board_mode(app) {
        BoardMode::Edit(editor) => editor.text().to_owned(),
        _ => panic!("no field is edited"),
    }
}

fn paste_seven(app: &mut App) {
    app.handle_input(Event::Paste("7".to_owned()));
}

#[test]
fn an_unsigned_number_field_takes_no_letter_fraction_sign_or_paste() {
    let mut app = local();
    open_row(&mut app, "Port");
    let port = edited(&mut app);
    type_text(&mut app, "a.x-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-");
    paste_seven(&mut app);
    assert_eq!(edited(&mut app), port);
}

#[test]
fn a_text_field_takes_a_terminal_paste_and_ctrl_v() {
    let mut app = local();
    open_row(&mut app, "Address");
    paste_seven(&mut app);
    assert_eq!(edited(&mut app), "127.0.0.17");
    app.read_clipboard = Box::new(|| Ok("8".to_owned()));
    ctrl(&mut app, 'v');
    assert_eq!(edited(&mut app), "127.0.0.178");
}

#[test]
fn an_integer_sampler_field_keeps_only_its_digits() {
    let mut app = local_samplers();
    open_row(&mut app, "Max length");
    replace(&mut app, "300.5-");
    paste_seven(&mut app);
    assert_eq!(edited(&mut app), "3005");
}

#[test]
fn a_signed_field_takes_one_leading_sign_and_no_digit_before_it() {
    let mut app = local_samplers();
    open_row(&mut app, "Seed");
    clear(&mut app);
    type_text(&mut app, "--1-");
    press(&mut app, &[KeyCode::Home]);
    type_text(&mut app, "-2");
    assert_eq!(edited(&mut app), "-1");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Seed", 0).0, "-1");
}

#[test]
fn a_float_field_takes_an_integer_and_no_paste() {
    let mut app = local_samplers();
    open_row(&mut app, "Temperature");
    clear(&mut app);
    paste_seven(&mut app);
    submit(&mut app, "2");
    assert_eq!(value_of(&mut app, "Temperature", 0).0, "2.0");
}

#[test]
fn up_and_down_step_the_edited_number() {
    let mut app = local();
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
    open_row(&mut app, "Port");
    replace(&mut app, "40");
    assert_eq!([KeyCode::Up, KeyCode::Down].map(|code| step(&mut app, code)), ["41", "40"]);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(value_of(&mut app, "Port", 0), saved, "esc puts the saved value back");
}

fn participants() -> App {
    let (mut app, _events) = start();
    chat_with_greetings(&mut app);
    open_settings(&mut app, Category::Participants);
    app
}

fn described() -> App {
    let mut app = participants();
    write_field(&mut app, "Description", 1, "Her, today.");
    app
}

#[test]
fn a_participant_override_marks_its_row_and_notes_the_presets_value() {
    let mut app = described();
    assert_eq!(value_of(&mut app, "Preset", 1).0, "Aria");
    assert_eq!(value_of(&mut app, "Description", 1), ("Her, today.".to_owned(), true));
    assert_shows(&mut app, "Preset: Her.");
    assert_shows(&mut app, "1 unsaved change.");
}

#[test]
fn a_changed_character_offers_saving_and_its_delete_names_what_its_chats_switch_to() {
    let mut app = described();
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save", "Save as", "Rename", "Delete"]);
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete Aria?", Some("Chats using this character will switch to Assistant."));
}

#[test]
fn the_default_persona_unchanged_offers_only_save_as_and_rename() {
    let mut app = participants();
    select_row(&mut app, "Preset", 0);
    assert_eq!(acts(&mut app), ["Save as", "Rename"]);
}

fn prompt() -> App {
    let (mut app, _events) = start();
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    app
}

#[test]
fn the_prompt_category_shows_the_context_template_and_not_the_instruct_one() {
    let mut app = prompt();
    assert_shows(&mut app, "Context template");
    assert_hides(&mut app, "Instruct template");
}

fn system_note(app: &mut App) -> Option<String> {
    with_row(app, "System prompt", 0, |row| row.note.clone())
}

#[test]
fn a_system_prompt_override_notes_its_preset() {
    let mut app = prompt();
    write_field(&mut app, "System prompt", 0, "Be terse.");
    assert_shows(&mut app, "1 unsaved change.");
    assert_eq!(system_note(&mut app).as_deref(), Some("Preset: None"));
}

#[test]
fn a_reset_system_prompt_drops_its_text_and_its_note() {
    let mut app = prompt();
    write_field(&mut app, "System prompt", 0, "Be terse.");
    run_act(&mut app, "Reset");
    assert_hides(&mut app, "Be terse.");
    assert_eq!(system_note(&mut app), None);
}

#[test]
fn a_template_is_never_saved_in_place_and_its_field_edits_the_library_item() {
    let mut app = prompt();
    select_row(&mut app, "Preset", 1);
    assert_eq!(acts(&mut app), ["Save as", "Rename", "Delete"]);
    open_row(&mut app, "Trim spaces");
    assert_eq!(failure(&mut app), None);
}

fn routed() -> (App, mpsc::Sender<StreamEvent>) {
    let (mut app, events) = start();
    let warm = json!({"temperature": 0.5}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::ChatCompletions, None, "Warm", &warm).unwrap();
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Patch::Set(openrouter::KEY));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    (app, events)
}

fn routed_samplers() -> App {
    let (mut app, _) = routed();
    open_settings(&mut app, Category::Samplers);
    select_row(&mut app, "Preset", 0);
    app
}

#[test]
fn an_unchanged_sampler_preset_offers_save_as_and_neutralize() {
    assert_eq!(acts(&mut routed_samplers()), ["Save as", "Neutralize"]);
}

fn warm_samplers() -> App {
    let mut app = routed_samplers();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Warm");
    app
}

#[test]
fn a_chosen_sampler_preset_reads_its_values() {
    assert_eq!(value_of(&mut warm_samplers(), "Temperature", 0), ("0.5".to_owned(), false));
}

#[test]
fn reset_all_drops_every_sampler_override() {
    let mut app = warm_samplers();
    set_field(&mut app, "Temperature", 0, "0.9");
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Reset all");
    assert!(!value_of(&mut app, "Temperature", 0).1);
    assert_shows(&mut app, "No unsaved changes.");
}

fn neutralized() -> (App, usize) {
    let mut app = warm_samplers();
    run_act(&mut app, "Neutralize");
    let changes = settings(&mut app).changes_in(Category::Samplers).unwrap();
    (app, changes)
}

#[test]
fn neutralize_sets_every_sampler_to_its_default() {
    let (mut app, changes) = neutralized();
    assert!(changes > 0);
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), true));
}

#[test]
fn the_unsaved_count_is_drawn_in_the_warning_role() {
    let (mut app, changes) = neutralized();
    set_field(&mut app, "Top P", 0, "0.5");
    let status = format!("{} unsaved changes.", changes + 1);
    let buffer = draw(&mut app, 120, 40);
    let (_, _, window) = app.box_areas();
    let x = (window.x..window.right()).find(|&x| cells(&buffer, window.y, x, window.right()).starts_with(&status));
    let x = x.unwrap_or_else(|| panic!("{status:?} not on the status row"));
    assert_eq!(fg_at(&buffer, x, window.y), P.warning);
}

#[test]
fn save_flashes_and_saves_the_changes_into_the_preset() {
    let (mut app, _) = neutralized();
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save");
    assert_eq!((app.flashed(), &app.notice), (Some("saved preset"), &None));
    assert_eq!(value_of(&mut app, "Temperature", 0), ("1.0".to_owned(), false));
}

fn tested() -> (App, mpsc::Sender<StreamEvent>) {
    let (mut app, events) = routed();
    open_settings(&mut app, Category::Connection);
    (app, events)
}

fn reading(app: &mut App) -> (String, Option<Color>) {
    (value_of(app, "Connection", 0).0, color_of(app, "Connection"))
}

fn resting() -> (String, Option<Color>) {
    ("Not tested".to_owned(), Some(P.muted))
}

#[test]
fn the_connection_category_ends_at_a_resting_test_row_with_no_actions() {
    let (mut app, _events) = tested();
    assert_eq!(board(&mut app).rows.last().unwrap().label, "Connection");
    assert_eq!(reading(&mut app), resting());
    select_row(&mut app, "Connection", 0);
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Tab]);
    assert!(on_rows(&mut app), "tab offers nothing");
}

#[test]
fn a_failed_test_reads_in_the_error_role_with_no_notice() {
    let (mut app, _events) = tested();
    open_row(&mut app, "Connection");
    assert_eq!(failure(&mut app), None);
    assert_eq!(reading(&mut app), (format!("Disconnected — {}", Error::ApiKeyRequired), Some(P.error)));
}

#[test]
fn a_passed_test_reads_in_the_success_role() {
    let (mut app, _events) = tested();
    settings(&mut app).judge(Ok(()));
    board(&mut app).rebuild();
    assert_eq!(reading(&mut app), ("Connected".to_owned(), Some(P.success)));
}

#[test]
fn a_change_puts_the_test_back_at_rest() {
    let (mut app, _events) = tested();
    settings(&mut app).judge(Ok(()));
    app.perform(Action::Set(Target::Connection("model"), json!("test/other")));
    assert_eq!(reading(&mut app), resting());
}

#[test]
fn a_change_drops_the_test_in_flight_and_its_answer_sets_nothing() {
    let (mut app, events) = tested();
    open_row(&mut app, "Connection");
    let stale = settings(&mut app).testing.expect("a test in flight");
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connecting");
    app.perform(Action::Set(Target::Connection("model"), json!("test/third")));
    assert!(with_row(&mut app, "Connection", 0, |row| row.runs.is_some()));
    events.send(StreamEvent::Answered { request: stale, answer: Answer::ConnectionTested }).unwrap();
    app.drain_events();
    assert_eq!((settings(&mut app).verdict.clone(), failure(&mut app)), (None, None));
}

fn learning() -> App {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let (mut app, _events) = start();
    let answering = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&answering);
    routes().route(KOBOLDCPP, move |path, _| {
        if path.ends_with("true_max_context_length") {
            if switch.load(SeqCst) { (200, r#"{"value":13312}"#.to_owned()) } else { (500, String::new()) }
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    new_chat(&mut app);
    connect(&mut app);
    app.perform(Action::Set(Target::Connection("context_size_auto_update"), json!(false)));
    app.runtime.wait_idle();
    answering.store(true, SeqCst);
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Connection");
    app.runtime.wait_idle();
    app.refresh();
    app
}

#[test]
fn a_test_learns_the_context_size_and_a_re_read_before_its_answer_keeps_the_test() {
    let mut app = learning();
    assert_eq!(value_of(&mut app, "Context size", 0).0, "13312");
    assert!(settings(&mut app).testing.is_some());
}

#[test]
fn a_test_learning_the_context_size_keeps_its_verdict_past_every_later_re_read() {
    let mut app = learning();
    settle(&mut app);
    assert_eq!(
        (value_of(&mut app, "Connection", 0), settings(&mut app).verdict.clone()),
        (("Connected".to_owned(), false), Some(Ok(())))
    );
    quiet(&mut app);
    app.tick();
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");
}

fn model_rows() -> App {
    let (mut app, _events) = start();
    app.list_models = listing(models());
    app.list_model_providers = Arc::new(|_, _| Ok(listed_providers()));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    app
}

fn model_list() -> App {
    let mut app = model_rows();
    open_row(&mut app, "Model");
    settle(&mut app);
    app
}

#[test]
fn the_model_row_lists_the_models_in_place_on_the_chats() {
    let mut app = model_list();
    let listed = (list_labels(&mut app), box_list(&mut app).cursor);
    assert_eq!(listed, (vec!["Model One".to_owned(), "Auto Router".to_owned(), "Model Three •".to_owned()], 2));
    let rows = picker_box(&mut app).1;
    assert!(
        rows.iter().any(|row| row.contains("Model One  test/model-1") && row.contains("262144 context")),
        "{}",
        rows.join("\n")
    );
    assert_eq!(footer(&mut app), "enter: set, esc: back");
}

#[test]
fn typing_narrows_the_model_list_under_a_search_atop_the_rows_pane() {
    let mut app = model_list();
    type_text(&mut app, "AUTO");
    assert_eq!(
        (list_labels(&mut app), footer(&mut app)),
        (vec!["Auto Router".to_owned()], "enter: set, esc: clear".to_owned())
    );
    assert_eq!(search_row(&mut app, 120), "🔍 AUTO|");
    let shown = picker_box(&mut app).1;
    assert!(
        shown[0].starts_with(" General       │ 🔍 AUTO") && shown[1].contains("│ »Auto Router"),
        "{}",
        shown.join("\n")
    );
}

#[test]
fn a_model_search_matching_nothing_says_so_and_enter_sets_nothing() {
    let mut app = model_list();
    type_text(&mut app, "AUTOx");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "No matches for \"AUTOx\".");
    assert_eq!(footer(&mut app), "esc: clear");
}

#[test]
fn enter_on_a_listed_model_sets_the_chats_model() {
    let mut app = model_list();
    submit(&mut app, "AUTO");
    assert_eq!(value_of(&mut app, "Model", 0).0, "openrouter/auto");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("openrouter/auto"));
}

#[test]
fn esc_clears_the_model_search_first_and_its_row_goes() {
    let mut app = model_list();
    type_text(&mut app, "one");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(list_labels(&mut app).len(), 3);
    let rows = picker_box(&mut app).1;
    assert!(rows[0].contains("Model One") && !rows[0].contains('🔍'), "{rows:?}");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
}

#[test]
fn an_empty_model_list_says_so() {
    let mut app = model_rows();
    app.list_models = listing(Vec::new());
    open_row(&mut app, "Model");
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "No models.");
}

#[test]
fn a_failed_model_listing_is_reported() {
    let mut app = model_rows();
    app.list_models = failed_listing();
    open_row(&mut app, "Model");
    assert_refused(&mut app, "a failed listing is reported");
    assert!(on_rows(&mut app));
}

fn providers() -> App {
    let mut app = model_rows();
    select_row(&mut app, "Model providers", 0);
    app
}

#[test]
fn the_model_providers_row_lists_every_provider_to_add_with_no_actions() {
    let mut app = providers();
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
    assert!(acts(&mut app).is_empty());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);
    assert_eq!(footer(&mut app), "enter: add, esc: back");
}

fn two_providers() -> App {
    let mut app = providers();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Chutes · chutes");
    press(&mut app, &[KeyCode::Enter]);
    app
}

#[test]
fn a_listed_provider_is_not_offered_again() {
    let mut app = two_providers();
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "nameless"]);
}

#[test]
fn listed_providers_read_in_order_each_with_its_remove_action() {
    let mut app = two_providers();
    choose(&mut app, "nameless");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "chutes, nameless");
    assert_eq!(acts(&mut app), ["Reset", "Remove chutes", "Remove nameless"]);
    run_act(&mut app, "Remove chutes");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "nameless");
}

#[test]
fn with_every_provider_listed_nothing_is_left_to_add_and_reset_clears_them() {
    let mut app = two_providers();
    choose(&mut app, "nameless");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "AtlasCloud · atlas-cloud");
    press(&mut app, &[KeyCode::Enter]);
    assert!(list_labels(&mut app).is_empty());
    assert_shows(&mut app, "Nothing left to add.");
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Reset");
    assert_eq!(value_of(&mut app, "Model providers", 0).0, "Any provider");
}

fn compatible() -> App {
    let (mut app, _events) = start();
    let (chat, reasoner) = ("deepseek-chat", "deepseek-reasoner");
    app.list_models = listing(vec![model(chat, chat, None), model(reasoner, reasoner, Some(65536))]);
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_provider: Patch::Set(openai_compatible::KEY));
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    open_settings(&mut app, Category::Connection);
    app
}

#[test]
fn a_compatible_model_list_offers_each_id_once_and_a_typed_id_not_listed() {
    let mut app = compatible();
    open_row(&mut app, "Model");
    assert_eq!(list_labels(&mut app), ["deepseek-chat", "deepseek-reasoner"]);
    type_text(&mut app, "deepseek-chat");
    assert_eq!(list_labels(&mut app), ["deepseek-chat"], "a listed ID offers no typed row");
    type_text(&mut app, "-v2");
    assert_eq!(list_labels(&mut app), ["Use deepseek-chat-v2"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "deepseek-chat-v2");
}

#[test]
fn a_compatible_model_list_opens_on_a_failed_listing_noting_and_logging_it() {
    let mut app = compatible();
    app.list_models = failed_listing();
    let mark = logfile::mark();
    open_row(&mut app, "Model");
    type_text(&mut app, "local");
    assert_eq!(list_labels(&mut app), ["Use local"]);
    let rows = picker_box(&mut app).1;
    let at = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap_or_else(|| panic!("no {text:?}"));
    assert_eq!(at("│ »Use local"), at("│  Model listing failed.") + 1, "the failure noted above it");
    assert_eq!(logfile::errors_since(mark, "Model listing failed.").len(), 1);
}

fn llamacpp() -> App {
    let (mut app, _events) = start();
    app.list_models = listing(vec![model("", "Loaded model", None), model("first.gguf", "first.gguf", None)]);
    let id = new_chat(&mut app);
    let patch = settings_patch!(
        connection_provider: Patch::Set(llamacpp::KEY),
        connection_overrides: Map::from_iter([("model".to_owned(), json!("first.gguf"))]),
    );
    app.runtime.update_chat_settings(&id, &patch).unwrap();
    app.refresh();
    app
}

#[test]
fn a_loaded_model_row_heads_the_model_dialog_and_empties_the_model() {
    let mut app = llamacpp();
    alt(&mut app, 'm');
    assert_eq!(dialog_rows(&mut app), [" Loaded model", "»first.gguf •"]);
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    assert_eq!(shown_chat(&app).status.model, None);
}

#[test]
fn a_loaded_model_row_heads_the_settings_model_list_and_empties_the_model() {
    let mut app = llamacpp();
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Model");
    assert_eq!(list_labels(&mut app), ["Loaded model", "first.gguf •"]);
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Model", 0).0, "None");
    open_row(&mut app, "Model");
    assert_eq!(list_labels(&mut app), ["Loaded model •", "first.gguf"]);
}

fn changed_prompt() -> (App, String) {
    let (mut app, _events) = start();
    app.runtime.save_library_object(Kind::SystemPrompt, None, "Terse", &Map::new()).unwrap();
    new_chat(&mut app);
    open_settings(&mut app, Category::Prompt);
    let selected = value_of(&mut app, "Preset", 0).0;
    write_field(&mut app, "System prompt", 0, "Changed.");
    select_row(&mut app, "Preset", 0);
    (app, selected)
}

fn switching_to_terse() -> (App, String) {
    let (mut app, selected) = changed_prompt();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    (app, selected)
}

#[test]
fn choosing_the_selected_preset_again_asks_nothing() {
    let (mut app, selected) = changed_prompt();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, &selected);
    assert!(on_rows(&mut app));
}

#[test]
fn a_switch_over_unsaved_changes_asks_in_a_popup_on_discard() {
    let (app, _) = switching_to_terse();
    let answers = ["Discard and switch", "Save then switch", "Cancel"].map(str::to_owned).to_vec();
    let detail = "Switching to Terse will discard the current changes unless you save them first.";
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(detail.to_owned()), answers));
    assert_eq!(highlighted(&app).as_deref(), Some("Discard and switch"));
}

#[test]
fn cancel_or_esc_keeps_the_preset_over_unsaved_changes() {
    let (mut app, selected) = switching_to_terse();
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "cancel");
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, "Terse");
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app) && value_of(&mut app, "Preset", 0).0 == selected, "esc");
}

#[test]
fn discard_and_switch_drops_the_changes() {
    let (mut app, _) = switching_to_terse();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        (value_of(&mut app, "Preset", 0).0, settings(&mut app).view.system_prompt.clone()),
        ("Terse".to_owned(), None)
    );
}

fn cooling() -> App {
    let mut app = local_samplers();
    let cold = json!({"temperature": 0.2}).as_object().unwrap().clone();
    app.runtime.save_library_object(Kind::TextCompletions, None, "Cold", &cold).unwrap();
    set_field(&mut app, "Temperature", 0, "0.3");
    pick(&mut app, "Preset", 0, "Cold");
    app
}

#[test]
fn with_no_preset_selected_a_switch_offers_no_save_then_switch() {
    let app = cooling();
    let detail = "Switching to Cold will discard the current changes. No selected item to save into.";
    let answers = vec!["Discard and switch".to_owned(), "Cancel".to_owned()];
    assert_eq!(asked(&app), (Some("Unsaved changes".to_owned()), Some(detail.to_owned()), answers));
}

#[test]
fn discard_and_switch_reads_the_new_presets_values() {
    let mut app = cooling();
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Cold");
    assert_eq!(value_of(&mut app, "Temperature", 0), ("0.2".to_owned(), false));
}

#[test]
fn with_no_chat_open_the_settings_edit_the_chat_defaults() {
    let (mut app, _events) = start();
    command(&mut app, "/settings");
    assert_eq!(settings(&mut app).chat_id, None);
    pick_preset(&mut app);
    set_field(&mut app, "Port", 0, "5009");
    assert_eq!((failure(&mut app), value_of(&mut app, "Port", 0)), (None, ("5009".to_owned(), true)));
    select_row(&mut app, "Preset", 0);
    run_act(&mut app, "Save as");
    erase(&mut app);
    submit(&mut app, "Nine");
    assert_eq!(value_of(&mut app, "Preset", 0).0, "Nine");
}

#[test]
fn with_a_chat_shown_the_settings_edit_the_chats_own() {
    let (mut app, id) = settings_box();
    assert_eq!(settings(&mut app).chat_id, Some(id));
}

fn lore_books() -> App {
    let (mut app, _events) = start();
    open_settings(&mut app, Category::Lore);
    select_row(&mut app, "Lore books", 0);
    press(&mut app, &[KeyCode::Down]);
    app
}

fn books(app: &mut App) -> Vec<String> {
    sub_rows(app, "Lore books").into_iter().map(|(_, text)| text).filter(|text| text != ADD_LORE_BOOK).collect()
}

#[test]
fn with_no_book_in_the_library_the_add_row_offers_nothing() {
    let mut app = lore_books();
    assert_eq!(entry_text(&mut app).as_deref(), Some(ADD_LORE_BOOK));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!((footer(&mut app), list_labels(&mut app).is_empty()), ("enter: add, esc: back".to_owned(), true));
    assert_shows(&mut app, NOTHING_TO_ADD);
}

fn world_added() -> App {
    let mut app = lore_books();
    for name in ["World", "Kingdoms"] {
        app.runtime.save_library_object(Kind::LoreBook, None, name, &Map::new()).unwrap();
    }
    app.refresh();
    press(&mut app, &[KeyCode::Enter]);
    app
}

#[test]
fn the_add_row_lists_the_librarys_books_and_adds_the_one_chosen() {
    let mut app = world_added();
    assert_eq!(list_labels(&mut app), ["Kingdoms", "World"]);
    choose(&mut app, "World");
    assert_eq!(books(&mut app), ["World"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("World"), "on the book added");
}

fn both_added() -> App {
    let mut app = world_added();
    choose(&mut app, "World");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    app
}

#[test]
fn a_listed_book_is_not_offered_again() {
    let mut app = both_added();
    assert_eq!(list_labels(&mut app), ["Kingdoms"]);
    choose(&mut app, "Kingdoms");
    assert_eq!(
        (books(&mut app), value_of(&mut app, "Lore books", 0).0),
        (vec!["World".to_owned(), "Kingdoms".to_owned()], "2 books".to_owned())
    );
}

#[test]
fn enter_on_a_book_opens_its_actions_and_a_move_keeps_the_highlight_on_it() {
    let mut app = both_added();
    choose(&mut app, "Kingdoms");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(asked(&app).2, ["Move up", "Remove"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        (books(&mut app), entry_text(&mut app)),
        (vec!["Kingdoms".to_owned(), "World".to_owned()], Some("Kingdoms".to_owned()))
    );
}

#[test]
fn a_book_is_removed_without_a_question() {
    let mut app = both_added();
    choose(&mut app, "Kingdoms");
    run_act(&mut app, "Remove");
    assert_eq!(books(&mut app), ["World"]);
}

#[test]
fn the_lore_tab_lists_the_books_over_the_activation_settings() {
    let (mut app, _events) = start();
    open_settings(&mut app, Category::Lore);
    let labels: Vec<String> = (board(&mut app).rows.iter())
        .filter(|row| row.entry.is_none() && !row.label.is_empty())
        .map(|row| row.label.clone())
        .collect();
    assert_eq!(labels[..3], ["Lore books", "Activation", "Lore scan depth"], "the list first, the settings under it");
    assert_eq!(settings(&mut app).changes_in(Category::Lore), None, "no preset, so no unsaved changes");
    assert_eq!(
        with_row(&mut app, "Lore scan depth", 0, |row| row.note.clone()).as_deref(),
        Some("min 0 · max 1000 · step 1")
    );
    set_field(&mut app, "Lore scan depth", 0, "5");
    open_row(&mut app, "Scan with names");
    let set = (value_of(&mut app, "Lore scan depth", 0).0, value_of(&mut app, "Scan with names", 0).0);
    assert_eq!(set, ("5".to_owned(), "[ ]".to_owned()));
}

fn appearance() -> App {
    let (mut app, _events) = start();
    reply_chat(&mut app, "Hello.");
    open_settings(&mut app, Category::Appearance);
    app
}

#[test]
fn the_appearance_rows_have_no_status_row_and_a_boolean_flips_on_enter() {
    let mut app = appearance();
    assert!(settings(&mut app).changes_in(Category::Appearance).is_none());
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[x]");
    open_row(&mut app, "Show message timestamps");
    assert_eq!(value_of(&mut app, "Show message timestamps", 0).0, "[ ]");
}

#[test]
fn one_blank_column_parts_the_settings_divider_from_each_panes_fill() {
    let (mut app, _) = settings_box();
    let filled = |app: &mut App| {
        let (buffer, window) = (draw(app, 120, 30), app.box_content());
        let divider = (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│").unwrap();
        let fill = |x: u16| (window.y..window.bottom()).any(|y| buffer[(x, y)].bg == P.accent);
        [divider - 2, divider - 1, divider + 1, divider + 2].map(fill)
    };
    assert_eq!(filled(&mut app), [true, false, false, false], "the categories' fill");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(filled(&mut app), [false, false, false, true], "the rows' fill");
}

#[test]
fn the_pane_with_the_keys_fills_its_chosen_row_and_the_other_draws_its_chosen_row_in_the_accent() {
    let (mut app, _) = settings_box();
    let (filled, lit) = ((P.accent, P.on_accent), (P.shadow, P.accent));
    for (key, looks) in [(KeyCode::Right, [lit, filled]), (KeyCode::Left, [filled, lit])] {
        press(&mut app, &[key]);
        let buffer = draw(&mut app, 120, 30);
        let (window, y) = (app.box_areas().2, row_of(&buffer, "Close idle chats after"));
        let divider = (window.x..window.right()).find(|&x| buffer[(x, window.y)].symbol() == "│").unwrap();
        let look = |x: u16, y: u16| (buffer[(x, y)].bg, buffer[(x, y)].fg);
        assert_eq!([look(window.x + 1, window.y), look(divider + 3, y)], looks, "{key:?}");
    }
}

#[test]
fn each_scheme_paints_its_base_text_shadow_and_selection_band_and_raises_a_step_past_its_shadow() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("The quick brown fox")]);
    let rgb = Color::from_u32;
    let (dark, light) = (rgb(0x0c_0e_12), rgb(0xd6_db_e3));
    for (scheme, base, text, selection, [shadow, raised]) in [
        (ColorScheme::Graphite, dark, light, rgb(0x2a_2c_2f), [0x1a_1a_1a, 0x29_29_29].map(rgb)),
        (ColorScheme::Mist, light, dark, rgb(0xad_b1_b7), [0xcb_d0_d8, 0xc0_c5_cd].map(rgb)),
        (ColorScheme::AshyoDark, rgb(0x0b_0e_12), rgb(0xbb_c2_cf), rgb(0x22_57_a0), [0x1a_1a_1a, 0x29_29_29].map(rgb)),
        (ColorScheme::AshyoLight, rgb(0xfa_fa_fa), rgb(0x38_3a_42), rgb(0xa0_bc_f8), [0xee_ee_ee, 0xe2_e2_e2].map(rgb)),
    ] {
        app.ui.color_scheme = scheme;
        let buffer = draw(&mut app, 40, 20);
        let y = row_of(&buffer, "The quick");
        let bands = [base, selection, shadow];
        assert!(buffer.content.iter().all(|cell| bands.contains(&cell.bg)), "{scheme:?}: every cell on base but bands");
        let composer = buffer[(2, app.layout.text_top())].bg;
        assert_eq!(
            (buffer[(0, y)].bg, buffer[(4, y)].fg, buffer[(4, y)].bg, composer, palette(scheme).raised),
            (base, text, base, shadow, raised),
            "{scheme:?}: the message's text, the composer on the shadow, and the raised step past it"
        );
        hold(&mut app, (4, y), (12, y));
        let buffer = draw(&mut app, 40, 20);
        assert_eq!(
            (buffer[(8, y)].bg, buffer[(8, y)].fg, buffer[(20, y)].bg),
            (selection, text, base),
            "{scheme:?}: the band, and past it"
        );
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 12, y);
    }
}

#[test]
fn each_role_under_blue_graphite_follows_its_rule() {
    let p = palette(ColorScheme::BlueGraphite);
    for (color, expected, rule) in [
        (p.muted, 0x67_6a_70, "the text 45% into the base"),
        (p.dim, 0x95_99_a0, "the text 68% into the base"),
        (p.selection, 0x2a_46_5f, "the highlight 35% into the base"),
        (p.code_fill, 0x22_25_2a, "the undertone 43% into the base"),
        (p.search, 0x44_7b_a7, "the highlight 70% into black"),
        (dim(Color::Reset, p.base), 0x05_06_07, "the default color dimmed under a box as the base"),
    ] {
        assert_eq!(color, Color::from_u32(expected), "{rule}");
    }
}

#[test]
fn the_ashyo_palettes_mix_their_dim_from_doom_one_s_colors() {
    let rgb = Color::from_u32;
    for (scheme, dim) in [(ColorScheme::AshyoDark, 0x83_88_93), (ColorScheme::AshyoLight, 0x76_77_7d)] {
        let p = palette(scheme);
        assert_eq!(
            (p.dim, p.action),
            (rgb(dim), Some(rgb(dim))),
            "{scheme:?}: the text 68% into the base, and actions in the dim"
        );
    }
}

#[test]
fn every_scheme_s_on_accent_reads_on_its_accent() {
    for scheme in [
        ColorScheme::BlueGraphite,
        ColorScheme::RoseGraphite,
        ColorScheme::VioletGraphite,
        ColorScheme::Graphite,
        ColorScheme::AshyoDark,
        ColorScheme::AshyoLight,
    ] {
        let p = palette(scheme);
        let white = matches!(scheme, ColorScheme::Graphite | ColorScheme::Mist);
        assert_eq!(p.on_accent, if white { Color::Rgb(255, 255, 255) } else { Color::Rgb(0, 0, 0) }, "{scheme:?}");
    }
}

fn schemes() -> App {
    let (mut app, _events) = start();
    reply_chat(&mut app, "A [link](https://example.com).");
    open_settings(&mut app, Category::Appearance);
    open_row(&mut app, "Theme colors");
    app
}

fn link(app: &App) -> Option<Color> {
    style_of(app, "link").fg
}

#[test]
fn the_scheme_list_opens_on_the_scheme_in_force_with_the_ashyo_schemes_last() {
    let mut app = schemes();
    assert_eq!(list_labels(&mut app)[8..], ["Ashyo Dark", "Ashyo Light"]);
    assert_eq!(
        (board(&mut app).previewed_scheme(), link(&app)),
        (Some(ColorScheme::BlueGraphite), Some(Color::Rgb(0x61, 0xaf, 0xef)))
    );
}

#[test]
fn the_scheme_list_previews_the_highlight_on_the_next_frame_under_the_rows_own_note() {
    let mut app = schemes();
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(board(&mut app).previewed_scheme(), Some(ColorScheme::BlueMist));
    assert_eq!(footer_rows(&mut app)[1..], ["Choose the color scheme.", "↑↓: preview, enter: choose, esc: cancel"]);
    let (buffer, mist) = (draw(&mut app, 120, 30), palette(ColorScheme::BlueMist));
    let area = app.box_areas().0;
    assert_eq!((base_of(&buffer), buffer[(area.x, area.y)].bg), (dim(mist.base, P.base), mist.shadow), "dimmed under");
}

#[test]
fn a_previewed_scheme_renders_the_transcript_again() {
    let mut app = schemes();
    draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    draw(&mut app, 120, 30);
    assert_eq!(link(&app), Some(Color::Rgb(0xda, 0x6b, 0xa6)));
}

#[test]
fn esc_puts_the_scheme_back() {
    let mut app = schemes();
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    let painted = (board(&mut app).previewed_scheme(), base_of(&draw(&mut app, 120, 30)));
    assert_eq!(painted, (None, dim(palette(ColorScheme::BlueGraphite).base, P.base)));
}

fn violet() -> App {
    let mut app = schemes();
    choose(&mut app, "Violet Graphite");
    app
}

#[test]
fn enter_keeps_the_scheme_chosen() {
    let mut app = violet();
    draw(&mut app, 120, 30);
    assert_eq!((board(&mut app).previewed_scheme(), app.ui.color_scheme), (None, ColorScheme::VioletGraphite));
    assert_eq!(value_of(&mut app, "Theme colors", 0).0, "Violet Graphite");
    assert_eq!(link(&app), Some(palette(ColorScheme::VioletGraphite).accent));
}

#[test]
fn esc_puts_back_the_scheme_chosen() {
    let mut app = violet();
    press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Esc]);
    let buffer = draw(&mut app, 120, 30);
    assert_eq!(base_of(&buffer), dim(palette(ColorScheme::VioletGraphite).base, P.base));
}

#[test]
fn the_scheme_at_start_follows_the_config() {
    let mut config = config();
    config["ui"] = json!({"color_scheme": "rose_mist"});
    let (mut app, _events) = launch_on(runtime_with(config));
    press(&mut app, &[KeyCode::Esc]);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(base_of(&buffer), palette(ColorScheme::RoseMist).base);
}

#[test]
fn without_an_account_the_credential_row_is_inert_saying_why() {
    let mut app = local();
    assert_eq!(value_of(&mut app, "Account", 0), ("None".to_owned(), false));
    select_row(&mut app, "Credential", 0);
    assert_eq!(note_row(&mut app).trim(), NO_ACCOUNT);
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app));
}

fn accounts() -> App {
    let mut app = local();
    app.runtime.add_account(koboldcpp::KEY, "Work").unwrap();
    select_row(&mut app, "Account", 0);
    app
}

#[test]
fn the_account_row_lists_the_providers_accounts_with_none_to_rename_or_delete() {
    let mut app = accounts();
    assert_eq!(acts(&mut app), Vec::<String>::new());
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT]);
}

#[test]
fn esc_closes_the_new_account_field_opened_from_the_list() {
    let mut app = accounts();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, ADD_ACCOUNT);
    assert_eq!(asked(&app).0.as_deref(), Some("Account"));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
}

fn home_base() -> App {
    let mut app = accounts();
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, ADD_ACCOUNT);
    submit(&mut app, " Home  Base ");
    app
}

#[test]
fn a_new_account_is_added_collapsed_and_chosen_with_no_key() {
    let mut app = home_base();
    assert!(on_rows(&mut app));
    assert_eq!(value_of(&mut app, "Account", 0), ("Home Base".to_owned(), true));
    assert_eq!(value_of(&mut app, "API key", 0), ("No key".to_owned(), false));
}

#[test]
fn an_api_key_is_masked_takes_a_paste_and_a_blank_removes_it() {
    let mut app = home_base();
    open_row(&mut app, "API key");
    type_text(&mut app, "sk");
    app.handle_input(Event::Paste("-x".to_owned()));
    assert!(picker_box(&mut app).1.iter().any(|row| row.contains("API key  ••••")));
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && value_of(&mut app, "API key", 0).0 == "Saved key");
    press(&mut app, &[KeyCode::Enter, KeyCode::Enter]);
    assert_eq!(value_of(&mut app, "API key", 0).0, "No key");
}

#[test]
fn a_chosen_account_is_renamed_from_its_row() {
    let mut app = home_base();
    select_row(&mut app, "Account", 0);
    assert_eq!(acts(&mut app), ["Rename account", "Delete account", "Reset"]);
    run_act(&mut app, "Rename account");
    assert_eq!((asked(&app).0, field_text(&app)), (Some("Rename".to_owned()), Some("Home Base".to_owned())));
    erase(&mut app);
    submit(&mut app, "Office");
    assert_eq!(value_of(&mut app, "Account", 0), ("Office".to_owned(), true));
}

#[test]
fn a_deleted_account_asks_first_and_leaves_none_chosen() {
    let mut app = home_base();
    select_row(&mut app, "Account", 0);
    run_act(&mut app, "Delete account");
    asks_delete(&mut app, "Delete Home Base?", Some(ACCOUNT_DELETION));
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!((failure(&mut app), value_of(&mut app, "Account", 0)), (None, ("None".to_owned(), false)));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(list_labels(&mut app), ["Work", "None", ADD_ACCOUNT]);
}

#[test]
fn an_account_the_provider_lacks_shows_an_inert_credential_row() {
    let (mut app, _events) = start();
    let id = new_chat(&mut app);
    let patch = settings_patch!(connection_preset: Patch::Set("Local".to_owned()));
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
fn a_locked_context_rows_checkbox_is_muted() {
    let mut app = prompt();
    let drawn = drawn_rows(&mut app);
    let at = drawn.iter().position(|row| row.contains("Rows ")).unwrap();
    let checkboxes: Vec<&str> =
        drawn[at + 1..at + 6].iter().map(|row| row.trim_start_matches('»').trim_start()).collect();
    let buffer = draw(&mut app, 120, 30);
    let muted: Vec<bool> = (checkboxes.iter())
        .map(|text| {
            let y = row_of(&buffer, text);
            fg_at(&buffer, column_of(&row(&buffer, y), text), y) == P.muted
        })
        .collect();
    assert_eq!(muted, [false, true, false, false, true]);
}

fn context_rows() -> App {
    let mut app = prompt();
    open_row(&mut app, "Rows");
    app
}

#[test]
fn the_context_rows_open_no_json_edit_and_down_reaches_their_sub_rows() {
    let mut app = context_rows();
    assert!(on_rows(&mut app));
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"));
    assert_eq!(footer(&mut app), "enter: change, tab: actions, esc: close");
}

fn sections(app: &mut App) -> Vec<(String, String)> {
    sub_rows(app, "Rows")
}

#[test]
fn enter_toggles_a_context_rows_checkbox() {
    let mut app = context_rows();
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(sections(&mut app)[0], ("[ ]".to_owned(), "System prompt".to_owned()));
    assert_eq!(value_of(&mut app, "Rows", 0).0, "4 of 5 enabled");
}

#[test]
fn tab_offers_a_context_rows_actions_and_esc_closes_them() {
    let mut app = context_rows();
    press(&mut app, &[KeyCode::Down, KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, vec!["Move down".to_owned(), "Edit prefix".to_owned()]));
    press(&mut app, &[KeyCode::Esc]);
    assert!(on_rows(&mut app));
}

fn moved_down() -> App {
    let mut app = context_rows();
    press(&mut app, &[KeyCode::Down]);
    run_act(&mut app, "Move down");
    app
}

#[test]
fn a_moved_context_row_keeps_the_highlight() {
    let mut app = moved_down();
    let texts: Vec<String> = sections(&mut app).into_iter().map(|(_, text)| text).take(2).collect();
    assert_eq!(texts, ["Lore (early)", "System prompt"]);
    assert_eq!(entry_text(&mut app).as_deref(), Some("System prompt"));
}

#[test]
fn a_context_rows_prefix_editor_opens_on_its_empty_prefix() {
    let mut app = moved_down();
    run_act(&mut app, "Edit prefix");
    assert_eq!(written(&mut app).text(), "");
}

fn prefixed() -> App {
    let mut app = moved_down();
    run_act(&mut app, "Edit prefix");
    submit(&mut app, "S:");
    ctrl(&mut app, 's');
    app
}

#[test]
fn a_context_rows_prefix_is_saved_with_its_newline_and_nothing_else() {
    let mut app = prefixed();
    assert!(on_rows(&mut app));
    assert_eq!(sections(&mut app)[1], ("[x]".to_owned(), "System prompt · S:\n".to_owned()));
}

#[test]
fn a_context_rows_prefix_editor_is_prefilled() {
    let mut app = prefixed();
    run_act(&mut app, "Edit prefix");
    assert_eq!(written(&mut app).text(), "S:\n");
}

#[test]
fn enter_on_a_locked_context_row_leaves_its_checkbox_but_tab_offers_its_actions() {
    let mut app = moved_down();
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(footer(&mut app), "tab: actions, esc: close");
    press(&mut app, &[KeyCode::Enter]);
    assert!(on_rows(&mut app) && sections(&mut app)[0].0 == "[x]");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app).2, ["Move down".to_owned(), "Edit prefix".to_owned()]);
}
