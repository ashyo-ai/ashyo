use std::io;
use std::path::Path;

use ashyo::transcript::Format;

use super::super::board::LOADING;
use super::super::files::{EXPORT_KEYS, FILE_NAME, Files, IMPORT_KEYS, NO_DOTS, NO_SLASH};
use super::super::picker::EXPORT_AS;
use super::*;

type Written = Arc<Mutex<Vec<(PathBuf, String)>>>;

fn dialog(folder: &str) -> PathBuf {
    staging::fixtures().join("dialog").join(folder)
}

fn recording(app: &mut App) -> Written {
    let written = Written::default();
    let writes = Arc::clone(&written);
    app.write = Arc::new(move |path: &Path, text: &str| {
        writes.lock().unwrap().push((path.to_owned(), text.to_owned()));
        Ok(())
    });
    written
}

fn at_home(folder: &str) -> (App, Written) {
    unsafe { std::env::set_var("HOME", dialog(folder)) };
    let (mut app, _events) = start();
    let written = recording(&mut app);
    (app, written)
}

fn refusing(app: &mut App, file: &'static str) {
    app.write = Arc::new(
        move |path: &Path, _: &str| {
            if path.ends_with(file) { Err(io::Error::other("Read-only.")) } else { Ok(()) }
        },
    );
}

fn remembered(app: &App, written: &Written) -> Option<Value> {
    let file = app.data.join("file-dialog.json");
    let written = written.lock().unwrap();
    written.iter().rev().find(|(path, _)| *path == file).map(|(_, text)| serde_json::from_str(text).unwrap())
}

fn folder(path: &str) -> Value {
    json!({"directory": dialog(path), "hidden": false})
}

fn exported(app: &App, written: &Written) -> Vec<(PathBuf, String)> {
    let file = app.data.join("file-dialog.json");
    written.lock().unwrap().iter().filter(|(path, _)| *path != file).cloned().collect()
}

fn files(app: &mut App) -> &mut Files {
    match app.boxes.last_mut() {
        Some(Surface::Files(files)) => files,
        _ => panic!("the file dialog is open"),
    }
}

fn listing(app: &mut App) -> Vec<String> {
    settle(app);
    let rows = box_at(app, 240, 30).1;
    rows.into_iter().take_while(|row| !row.is_empty()).collect()
}

fn cwd(app: &mut App) -> PathBuf {
    settle(app);
    files(app).explorer.as_ref().expect("a listing").cwd().clone()
}

fn import_character(app: &mut App) {
    command(app, "/library");
    highlight_kind(app, Kind::Character);
    run_act(app, "Import");
}

fn imports() -> (App, Written) {
    let (mut app, written) = at_home("imports");
    import_character(&mut app);
    settle(&mut app);
    (app, written)
}

fn in_zed() -> (App, Written) {
    let (mut app, written) = imports();
    press(&mut app, &[KeyCode::Right]);
    settle(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    (app, written)
}

#[test]
fn the_file_dialog_waits_on_its_worker_for_the_listing() {
    let (mut app, _) = at_home("imports");
    import_character(&mut app);
    assert_eq!(picker_box(&mut app).1[..2], ["", &format!(" {LOADING}")]);
}

#[test]
fn the_import_dialog_lists_folders_then_json_files_in_any_case_from_the_first_entry_under_its_keys() {
    let (mut app, _) = imports();
    let listed = [" ../", "»sub/", " Nova.JSON", " bad.json", " gone.json", " warm.json"];
    assert_eq!(listing(&mut app)[1..], listed);
    assert_eq!(cwd(&mut app), dialog("imports"));
    assert_eq!((box_title(&mut app), footer(&mut app)), ("Import".to_owned(), IMPORT_KEYS.to_owned()));
}

#[test]
fn a_click_on_a_file_highlights_it_and_one_on_the_folders_path_does_nothing() {
    let (mut app, _) = imports();
    listing(&mut app);
    let window = app.box_content();
    click(&mut app, window.x + 2, window.y + 3);
    click(&mut app, window.x + 2, window.y);
    assert_eq!(listing(&mut app)[3], "»Nova.JSON");
}

#[test]
fn a_folder_that_cannot_be_listed_is_named_on_the_note_line_and_logged() {
    let (mut app, _) = at_home("absent");
    let mark = logfile::mark();
    import_character(&mut app);
    settle(&mut app);
    let note = format!("Cannot open {}: No such file or directory (os error 2).", dialog("absent").display());
    assert_eq!(files(&mut app).note.as_deref(), Some(note.as_str()));
    assert!(note_row(&mut app).starts_with("Cannot open"), "on the note line");
    assert_eq!(logfile::errors_since(mark, &note).len(), 1, "and logged");
}

#[test]
fn the_next_key_clears_the_file_dialogs_note() {
    let (mut app, _) = at_home("absent");
    import_character(&mut app);
    settle(&mut app);
    press(&mut app, &[KeyCode::Down]);
    assert_eq!(files(&mut app).note, None);
}

#[test]
fn no_letter_moves_the_file_dialogs_highlight() {
    let (mut app, _) = imports();
    for c in "jkhl".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
    }
    assert_eq!(listing(&mut app)[2], "»sub/");
}

#[test]
fn right_or_enter_opens_a_folder_on_its_first_entry() {
    let (mut app, _) = imports();
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(listing(&mut app)[1..], [" ../", "»zed/", " deep.json"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listing(&mut app)[2], "»00.json");
}

#[test]
fn the_wheel_scrolls_the_file_listing_and_drags_the_highlight_along() {
    let (mut app, _) = in_zed();
    box_at(&mut app, 240, 18);
    let window = app.box_content();
    mouse(&mut app, MouseEventKind::ScrollDown, window.x, window.y);
    assert_eq!(box_at(&mut app, 240, 18).1[1], "»02.json");
}

#[test]
fn backspace_opens_the_parent_on_the_folder_just_left() {
    let (mut app, _) = in_zed();
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(listing(&mut app)[2], "»zed/");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(listing(&mut app)[2], "»sub/");
}

#[test]
fn alt_h_shows_the_hidden_files_and_remembers_the_choice() {
    let (mut app, written) = imports();
    alt(&mut app, 'h');
    let listed = [" ../", "»sub/", " .secret.json", " Nova.JSON", " bad.json", " gone.json", " warm.json"];
    assert_eq!(listing(&mut app)[1..], listed);
    assert_eq!(remembered(&app, &written), Some(json!({"directory": null, "hidden": true})));
}

#[test]
fn up_stops_at_the_top_and_end_goes_to_the_last_entry() {
    let (mut app, _) = imports();
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(listing(&mut app)[1], "»../");
    press(&mut app, &[KeyCode::End]);
    assert_eq!(listing(&mut app)[6], "»warm.json");
}

#[test]
fn the_parent_entry_opens_the_parent_on_the_folder_just_left() {
    let (mut app, _) = imports();
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    let parent = listing(&mut app);
    assert_eq!(cwd(&mut app), staging::fixtures().join("dialog"));
    assert!(parent.contains(&"»imports/".to_owned()), "{parent:?}");
}

#[test]
fn esc_returns_from_the_file_dialog_to_its_caller() {
    let (mut app, _) = imports();
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.last().and_then(content::<Library>).is_some());
}

#[test]
fn browsing_remembers_no_folder() {
    let (mut app, written) = in_zed();
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    settle(&mut app);
    assert_eq!(remembered(&app, &written), None);
}

fn pick_at(app: &mut App, at: usize) {
    press(app, &[KeyCode::Home]);
    for _ in 0..at {
        press(app, &[KeyCode::Down]);
    }
    press(app, &[KeyCode::Enter]);
    settle(app);
}

#[test]
fn a_refused_pick_keeps_the_dialog_open_on_its_note_logged_at_info() {
    let (mut app, _) = imports();
    let mark = logfile::mark();
    pick_at(&mut app, 3);
    let refusal = "Not a valid item file.";
    assert_eq!(listing(&mut app)[4], "»bad.json", "the dialog stays open");
    assert_eq!(note_row(&mut app), refusal);
    let (infos, errors) = (logfile::infos_since(mark, refusal), logfile::errors_since(mark, refusal));
    assert!(!infos.is_empty() && errors.is_empty(), "logged at info, never as an error");
}

#[test]
fn a_file_gone_since_its_listing_is_named_on_the_note_line_unlogged() {
    let (mut app, _) = imports();
    let mark = logfile::mark();
    pick_at(&mut app, 4);
    let gone = format!("No file at {}.", dialog("imports").join("gone.json").display());
    assert_eq!(files(&mut app).note.as_deref(), Some(gone.as_str()));
    assert_eq!(logfile::errors_since(mark, &gone).len(), 0);
}

#[test]
fn a_pick_remembers_its_folder_even_when_refused() {
    let (mut app, written) = imports();
    pick_at(&mut app, 3);
    assert_eq!(remembered(&app, &written), Some(folder("imports")));
}

#[test]
fn a_picked_item_closes_the_dialog_onto_the_imported_item() {
    let (mut app, _) = imports();
    pick_at(&mut app, 2);
    assert!(on_rows(&mut app) && shown(&mut app) == "Nova");
}

#[test]
fn a_folder_that_cannot_be_remembered_is_reported_and_the_pick_still_lands() {
    let (mut app, _) = at_home("imports");
    refusing(&mut app, "file-dialog.json");
    import_character(&mut app);
    settle(&mut app);
    pick_at(&mut app, 5);
    assert!(failure(&mut app).is_some(), "reported");
    assert_eq!((library_kind(&mut app), shown(&mut app)), (Kind::ChatCompletions, "Warm".to_owned()));
}

#[test]
fn the_file_dialog_opens_at_home_when_its_remembered_folder_cannot_be_listed() {
    let (mut app, _) = at_home("imports");
    app.data = dialog("remembered");
    import_character(&mut app);
    assert_eq!(cwd(&mut app), dialog("imports"));
}

fn export_ada(app: &mut App) {
    command(app, "/library");
    highlight_kind(app, Kind::Persona);
    board(app).show(Kind::Persona, "Ada".to_owned());
    app.refresh();
    run_act(app, "Export");
    settle(app);
}

fn exports() -> (App, Written) {
    let (mut app, written) = at_home("exports");
    export_ada(&mut app);
    (app, written)
}

#[test]
fn an_export_lists_folders_and_json_files_under_its_title_and_keys() {
    let (mut app, _) = exports();
    assert_eq!(listing(&mut app)[1..], [" ../", "»old/", " data.json"]);
    assert_eq!((box_title(&mut app), files(&mut app).footer().keys), ("Export".to_owned(), EXPORT_KEYS.to_owned()));
}

#[test]
fn ctrl_s_asks_for_a_file_name_suggesting_the_items() {
    let (mut app, _) = exports();
    ctrl(&mut app, 's');
    assert_eq!((asked(&app).0, field_text(&app)), (Some(FILE_NAME.to_owned()), Some("Ada.json".to_owned())));
    assert_eq!(footer(&mut app), "enter: save, esc: back");
    assert!(draw(&mut app, 120, 30).content.iter().any(|cell| cell.bg == P.raised), "on the raised color");
}

#[test]
fn an_empty_name_a_slash_or_dots_is_refused_as_a_file_name_and_logged_at_info() {
    let (mut app, _) = exports();
    ctrl(&mut app, 's');
    erase(&mut app);
    let mark = logfile::mark();
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED));
    submit(&mut app, "a/b");
    assert_eq!(refused(&mut app).as_deref(), Some(NO_SLASH));
    replace(&mut app, "..");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NO_DOTS));
    let logged = |refusal: &str| !logfile::infos_since(mark, refusal).is_empty();
    assert!([NAME_REQUIRED, NO_SLASH, NO_DOTS].into_iter().all(logged));
}

fn save_ada(app: &mut App) {
    ctrl(app, 's');
    press(app, &[KeyCode::Enter, KeyCode::Esc, KeyCode::Esc]);
}

#[test]
fn an_export_keeps_the_dialog_while_it_writes_and_then_closes_on_a_notice() {
    let (mut app, _) = exports();
    save_ada(&mut app);
    assert!(matches!(app.boxes.last(), Some(Surface::Files(_))), "the dialog stays while the export writes");
    settle(&mut app);
    assert!(app.boxes.last().and_then(content::<Library>).is_some(), "the dialog closed");
    let notice = format!("Exported to {}.", dialog("exports").join("Ada.json").display());
    assert_eq!(app.notice, Some(Report::Notice(notice)));
}

#[test]
fn an_export_writes_where_the_dialog_points_and_remembers_the_folder() {
    let (mut app, written) = exports();
    save_ada(&mut app);
    settle(&mut app);
    let ada = app.runtime.config().export_item(Kind::Persona, "Ada").unwrap();
    assert_eq!(exported(&app, &written), [(dialog("exports").join("Ada.json"), ada)]);
    assert_eq!(remembered(&app, &written), Some(folder("exports")));
}

fn naming_existing(app: &mut App) {
    press(app, &[KeyCode::Right]);
    settle(app);
    press(app, &[KeyCode::Down, KeyCode::Enter]);
}

#[test]
fn enter_on_a_file_names_it_and_an_existing_name_asks_before_replacing() {
    let (mut app, _) = exports();
    naming_existing(&mut app);
    assert_eq!(field_text(&app).as_deref(), Some("Ada.json"), "enter names the file picked");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let replacing = (Some("Replace Ada.json?".to_owned()), None, vec!["Keep".to_owned(), "Replace".to_owned()]);
    assert_eq!((asked(&app), highlighted(&app).as_deref()), (replacing, Some("Keep")));
}

#[test]
fn keep_goes_back_to_the_name_and_writes_nothing() {
    let (mut app, written) = exports();
    naming_existing(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(field_text(&app).as_deref(), Some("Ada.json"));
    assert_eq!(exported(&app, &written), []);
}

#[test]
fn replace_writes_over_the_existing_file() {
    let (mut app, written) = exports();
    naming_existing(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    settle(&mut app);
    assert!(app.boxes.last().and_then(content::<Library>).is_some());
    let ada = app.runtime.config().export_item(Kind::Persona, "Ada").unwrap();
    assert_eq!(exported(&app, &written), [(dialog("exports").join("old").join("Ada.json"), ada)]);
}

#[test]
fn a_failed_export_is_named_on_the_note_line_and_logged() {
    let (mut app, _) = at_home("exports");
    refusing(&mut app, "Ada.json");
    export_ada(&mut app);
    let mark = logfile::mark();
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let failed = format!("Cannot write {}: Read-only..", dialog("exports").join("Ada.json").display());
    assert_eq!(files(&mut app).note.as_deref(), Some(failed.as_str()), "the name as typed");
    assert!(popup(&app).is_none() && note_row(&mut app).starts_with("Cannot write"), "on the note line");
    assert_eq!(logfile::errors_since(mark, &failed).len(), 1, "and logged");
    assert_eq!(box_title(&mut app), "Export");
}

fn tea_party(app: &mut App) -> String {
    let id = app.runtime.create_chat();
    add_model_turn(app, &id, "Tea?", "They like tea.");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    app.runtime.flush();
    ctrl(app, 's');
    run_act(app, EXPORT);
    id
}

#[test]
fn a_chat_export_asks_for_its_format() {
    let (mut app, _) = at_home("exports");
    tea_party(&mut app);
    let formats = ["Markdown", "ShareGPT"].map(str::to_owned).to_vec();
    assert_eq!(asked(&app), (Some(EXPORT_AS.to_owned()), None, formats));
    backs_to_menu(&mut app, EXPORT);
}

fn sharegpt(app: &mut App) -> String {
    let id = tea_party(app);
    press(app, &[KeyCode::Up, KeyCode::Enter]);
    settle(app);
    id
}

#[test]
fn a_chat_export_lists_its_formats_extension_alone() {
    let (mut app, _) = at_home("exports");
    sharegpt(&mut app);
    assert_eq!(box_title(&mut app), "Export");
    assert_eq!(listing(&mut app)[1..], [" ../", "»old/", " data.json"]);
}

#[test]
fn a_chat_export_suggests_the_chats_label_and_writes_where_the_dialog_points() {
    let (mut app, written) = at_home("exports");
    let id = sharegpt(&mut app);
    ctrl(&mut app, 's');
    assert_eq!(field_text(&app).as_deref(), Some("Tea party.json"));
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(picker)) if picker.mode == Mode::Rows));
    let shared = app.runtime.export_transcript(&id, "Tea party", Format::ShareGpt).unwrap();
    assert_eq!(exported(&app, &written), [(dialog("exports").join("Tea party.json"), shared)]);
}

fn transcripts_picker() -> App {
    unsafe { std::env::set_var("HOME", dialog("transcripts")) };
    let (mut app, _events) = launch();
    recording(&mut app);
    app
}

fn transcripts() -> App {
    let mut app = transcripts_picker();
    alt(&mut app, 'i');
    settle(&mut app);
    app
}

fn imported(app: &mut App, at: usize) -> Option<Report> {
    pick_at(app, at);
    app.notice.take()
}

#[test]
fn alt_i_lists_the_transcripts_under_import() {
    let mut app = transcripts();
    let listed = [" ../", "»bad.json", " one.json", " tea.jsonl", " two.json", " zed.json"];
    assert_eq!(listing(&mut app)[1..], listed);
    assert_eq!((box_title(&mut app), footer(&mut app)), ("Import".to_owned(), IMPORT_KEYS.to_owned()));
}

#[test]
fn a_file_that_is_no_transcript_keeps_the_dialog_open_on_its_note() {
    let mut app = transcripts();
    pick_at(&mut app, 1);
    assert_eq!(files(&mut app).note.as_deref(), Some("Not a transcript Ashyo can read."));
}

#[test]
fn an_imported_transcript_is_noticed_and_its_new_chat_highlighted() {
    let mut app = transcripts();
    assert_eq!(imported(&mut app, 3), Some(Report::Notice("Imported 2 messages.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "tea");
}

#[test]
fn several_imported_chats_highlight_the_first() {
    let mut app = transcripts();
    assert_eq!(imported(&mut app, 4), Some(Report::Notice("Imported 2 chats.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "two 1");
}

#[test]
fn an_import_lands_past_a_search_and_opens_nothing() {
    let mut app = transcripts_picker();
    type_text(&mut app, "tea");
    alt(&mut app, 'i');
    settle(&mut app);
    assert_eq!(imported(&mut app, 2), Some(Report::Notice("Imported 1 message.".to_owned())));
    assert!(picker(&mut app).search.is_empty() && picker(&mut app).chosen().unwrap().label == "one", "past a search");
    assert!(app.chat().is_none(), "nothing opens");
}

#[test]
fn the_dialog_waits_out_an_imports_writing_and_then_lands_on_it() {
    let mut app = transcripts();
    press(&mut app, &[KeyCode::End, KeyCode::Enter, KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Files(_))), "the dialog waits out the import's writing");
    settle(&mut app);
    assert_eq!(app.notice.take(), Some(Report::Notice("Imported 1 message.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "zed");
}

#[test]
fn an_import_or_an_export_is_refused_while_a_reply_streams() {
    let (mut app, _) = at_home("transcripts");
    saved_chat(&app, "Tea party");
    new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    ctrl(&mut app, 's');
    let refused = |app: &mut App, act: &str| {
        assert_eq!(failure(app).as_deref(), Some("Streaming in progress."), "{act} while a reply streams");
        assert!(matches!(app.boxes.last(), Some(Surface::Picker(picker)) if picker.mode == Mode::Rows));
    };
    alt(&mut app, 'i');
    refused(&mut app, "an import");
    press(&mut app, &[KeyCode::Down]);
    run_act(&mut app, EXPORT);
    refused(&mut app, "an export");
}
