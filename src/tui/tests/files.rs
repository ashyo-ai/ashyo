use ashyo::runtime::DialogState;

use super::super::board::LOADING;
use super::super::files::{EXPORT_KEYS, FILE_NAME, Files, IMPORT_KEYS, NO_DOTS, NO_SLASH};
use super::*;

fn files(app: &mut App) -> &mut Files {
    match app.boxes.last_mut() {
        Some(Surface::Files(files)) => files,
        _ => panic!("the file dialog is open"),
    }
}

fn listing(app: &mut App) -> Vec<String> {
    settle(app);
    let rows = picker_box(app).1;
    rows.into_iter().take_while(|row| !row.is_empty()).collect()
}

fn cards_in(app: &App, directory: &str) -> PathBuf {
    let cards = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui").join(directory).join("cards");
    fs::create_dir_all(cards.join("sub")).unwrap();
    fs::write(cards.join("Nova.JSON"), r#"{"name": "Nova", "description": "A star."}"#).unwrap();
    fs::write(cards.join("bad.json"), r#"{"description": "No name."}"#).unwrap();
    fs::write(cards.join("sub/deep.png"), "").unwrap();
    app.runtime.save_file_dialog(&DialogState { directory: Some(cards.clone()), hidden: false }).unwrap();
    cards
}

fn import_card(app: &mut App) {
    command(app, "/library");
    highlight_kind(app, Kind::Character);
    run_act(app, "Import");
}

#[test]
fn the_file_dialog_browses_with_its_own_keys_over_the_files_its_caller_takes() {
    let (mut app, _events) = start("file-dialog");
    let cards = cards_in(&app, "file-dialog");
    fs::create_dir_all(cards.join("gone")).unwrap();
    fs::create_dir_all(cards.join("sub/zed")).unwrap();
    for n in 0..30 {
        fs::write(cards.join(format!("sub/zed/{n:02}.png")), "").unwrap();
    }
    fs::write(cards.join(".secret.json"), "").unwrap();
    fs::write(cards.join("notes.txt"), "").unwrap();
    import_card(&mut app);
    assert_eq!(picker_box(&mut app).1[..2], ["", &format!("  {LOADING}")], "the listing waits on its worker");
    press(&mut app, &[KeyCode::Down]);
    let heading = format!("  {}", cards.display());
    assert_eq!(
        listing(&mut app),
        [&heading, "  ../", "❯ gone/", "  sub/", "  Nova.JSON", "  bad.json"],
        "directories, then .json and .png in any case, the first entry below ../ highlighted"
    );
    assert_eq!((box_title(&mut app), footer(&mut app)), ("Import".to_owned(), IMPORT_KEYS.to_owned()));
    fs::remove_dir(cards.join("gone")).unwrap();
    press(&mut app, &[KeyCode::Enter]);
    let gone = format!("Cannot open {}: No such file or directory (os error 2).", cards.join("gone").display());
    assert_eq!(listing(&mut app)[2], "❯ gone/", "the listing as it was");
    assert_eq!(files(&mut app).note.as_deref(), Some(gone.as_str()));
    assert!(note_row(&mut app).starts_with("Cannot open "), "on the note line");
    for c in "jkhl".chars() {
        press(&mut app, &[KeyCode::Char(c)]);
    }
    assert_eq!(listing(&mut app)[2], "❯ gone/", "no letter moves");
    assert_eq!(files(&mut app).note, None, "the next key clears the note");
    press(&mut app, &[KeyCode::Down, KeyCode::Right]);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ zed/", "  deep.png"], "the opened directory's first entry");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listing(&mut app)[2], "❯ 00.png");
    mouse(&mut app, MouseEventKind::ScrollDown, 0, 0);
    assert_eq!(listing(&mut app)[1], "❯ 02.png", "the wheel scrolls and drags the highlight along");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(listing(&mut app)[2], "❯ zed/");
    press(&mut app, &[KeyCode::Backspace]);
    assert_eq!(listing(&mut app)[2], "❯ sub/", "the directory just left");
    alt_h(&mut app);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ sub/", "  .secret.json", "  Nova.JSON", "  bad.json"]);
    assert!(app.runtime.file_dialog().hidden, "the toggle saved");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(listing(&mut app)[1], "❯ ../", "no wrap at the top");
    press(&mut app, &[KeyCode::End]);
    assert_eq!(listing(&mut app)[5], "❯ bad.json");
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    let parent = listing(&mut app);
    assert_eq!(parent[0], format!("  {}", cards.parent().unwrap().display()), "../ opens the parent");
    assert!(parent.contains(&"❯ cards/".to_owned()), "on the directory just left: {parent:?}");
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))), "esc returns to the caller");
    assert_eq!(app.runtime.file_dialog().directory, Some(cards), "browsing moves no start");
}

#[test]
fn a_picked_card_closes_the_dialog_into_the_library_and_a_refused_one_keeps_it_open() {
    let (mut app, _events) = start("file-pick");
    let cards = cards_in(&app, "file-pick");
    app.runtime.save_file_dialog(&DialogState { directory: Some(cards.join("sub")), hidden: false }).unwrap();
    errors_naming("");
    import_card(&mut app);
    settle(&mut app);
    press(&mut app, &[KeyCode::Left]);
    settle(&mut app);
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    let refusal = "The character card has no name.";
    assert_eq!(listing(&mut app)[4], "❯ bad.json", "the dialog stays open");
    assert_eq!((note_row(&mut app), errors_naming(refusal)), (refusal.to_owned(), 0), "the refusal, not logged");
    let saved = app.runtime.file_dialog();
    assert_eq!(saved.directory.as_ref(), Some(&cards), "a refused pick moves the start");
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    settle(&mut app);
    assert!(on_rows(&mut app) && shown(&mut app) == "Nova", "the dialog closed on the imported card");
    let preset = json!({"version": 0, "kind": "chat_completions_sampler_preset", "name": "Warm", "temperature": 1.5});
    fs::write(cards.join("warm.json"), preset.to_string()).unwrap();
    run_act(&mut app, "Import");
    settle(&mut app);
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    settle(&mut app);
    let library = library(&mut app);
    let kind = library.content.kinds[library.category].key;
    assert_eq!((kind, shown(&mut app)), (Kind::ChatCompletions, "Warm".to_owned()), "its kind, the item shown");
    assert!(on_rows(&mut app));
    fs::remove_dir_all(&cards).unwrap();
    run_act(&mut app, "Import");
    let home = super::super::files::home();
    assert_eq!(listing(&mut app)[0], format!("  {}", home.display()), "home when the start cannot be listed");
}

fn exports_in(app: &App, directory: &str) -> PathBuf {
    let exports = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui").join(directory).join("exports");
    fs::create_dir_all(exports.join("old")).unwrap();
    fs::write(exports.join("notes.txt"), "").unwrap();
    fs::write(exports.join("card.png"), "").unwrap();
    app.runtime.save_file_dialog(&DialogState { directory: Some(exports.clone()), hidden: false }).unwrap();
    exports
}

fn export_ada(app: &mut App) {
    command(app, "/library");
    highlight_kind(app, Kind::Persona);
    library(app).show(Kind::Persona, "Ada".to_owned());
    app.refresh();
    run_act(app, "Export");
    settle(app);
}

#[test]
fn an_export_names_its_file_in_a_popup_and_asks_before_replacing_one() {
    let (mut app, _events) = start("file-export");
    let exports = exports_in(&app, "file-export");
    export_ada(&mut app);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ old/"], "directories and .json files alone");
    assert_eq!((box_title(&mut app), files(&mut app).footer().keys), ("Export".to_owned(), EXPORT_KEYS.to_owned()));
    press(&mut app, &[KeyCode::Right]);
    settle(&mut app);
    ctrl(&mut app, 's');
    assert_eq!((asked(&app).0, field_text(&app)), (Some(FILE_NAME.to_owned()), Some("Ada.json".to_owned())));
    assert_eq!(footer(&mut app), "enter: save, esc: back");
    erase(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NAME_REQUIRED));
    type_text(&mut app, "a/b");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NO_SLASH));
    replace(&mut app, "..");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some(NO_DOTS));
    replace(&mut app, "Ada.json");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let file = exports.join("old/Ada.json");
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))), "the dialog closed");
    assert_eq!(app.notice, Some(Report::Notice(format!("Exported to {}.", file.display()))));
    let exported = |app: &App| app.runtime.config().export_item(Kind::Persona, "Ada").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), exported(&app));
    assert_eq!(app.runtime.file_dialog().directory, Some(exports.join("old")), "the save moved the start");
    set_field(&mut app, "Description", 0, "Changed.");
    let before = fs::read_to_string(&file).unwrap();
    select_row(&mut app, "Persona", 0);
    run_act(&mut app, "Export");
    settle(&mut app);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ Ada.json"]);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(field_text(&app).as_deref(), Some("Ada.json"), "enter names the file picked");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let replacing = (Some("Replace Ada.json?".to_owned()), None, vec!["Keep".to_owned(), "Replace".to_owned()]);
    assert_eq!((asked(&app), highlighted(&app).as_deref()), (replacing, Some("Keep")));
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(field_text(&app).as_deref(), Some("Ada.json"), "keep goes back to the name");
    assert_eq!(fs::read_to_string(&file).unwrap(), before, "kept");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    settle(&mut app);
    assert!(matches!(app.boxes.last(), Some(Surface::Library(_))));
    assert_eq!(fs::read_to_string(&file).unwrap(), exported(&app), "replaced");
    run_act(&mut app, "Export");
    settle(&mut app);
    fs::create_dir(exports.join("old/ Dir")).unwrap();
    ctrl(&mut app, 's');
    replace(&mut app, " Dir");
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let directory = format!("Cannot write {}: Is a directory (os error 21).", exports.join("old/ Dir").display());
    assert_eq!(files(&mut app).note.as_deref(), Some(directory.as_str()), "the name as typed, no file to replace");
    assert!(popup(&app).is_none(), "the popup closed");
    assert!(note_row(&mut app).starts_with("Cannot write"), "on the note line");
    assert_eq!(box_title(&mut app), "Export");
}
