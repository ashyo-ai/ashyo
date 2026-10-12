use ashyo::runtime::DialogState;

use super::super::board::LOADING;
use super::super::files::{Files, KEYS};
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
    run_act(app, "Import card");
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
    assert_eq!((box_title(&mut app), footer(&mut app)), ("Import card".to_owned(), KEYS.to_owned()));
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
    fs::remove_dir_all(&cards).unwrap();
    run_act(&mut app, "Import card");
    let home = super::super::files::home();
    assert_eq!(listing(&mut app)[0], format!("  {}", home.display()), "home when the start cannot be listed");
}
