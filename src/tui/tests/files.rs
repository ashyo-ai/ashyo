use ashyo::runtime::DialogState;
use ashyo::transcript::{self, Format, Include};

use super::super::board::LOADING;
use super::super::files::{EXPORT_KEYS, FILE_NAME, Files, IMPORT_KEYS, NO_DOTS, NO_SLASH};
use super::super::picker::{CONTINUE, EXPORT_AS, INCLUDE};
use super::*;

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
    assert!(note_row(&mut app).starts_with("Cannot open"), "on the note line");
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
    assert!(app.boxes.last().and_then(content::<Library>).is_some(), "esc returns to the caller");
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
    fs::remove_file(cards.join("bad.json")).unwrap();
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let gone = format!("No file at {}.", cards.join("bad.json").display());
    assert_eq!((files(&mut app).note.clone(), errors_naming(&gone)), (Some(gone), 0), "a file gone since its listing");
    let saved = app.runtime.file_dialog();
    assert_eq!(saved.directory.as_ref(), Some(&cards), "a refused pick moves the start");
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    settle(&mut app);
    assert!(on_rows(&mut app) && shown(&mut app) == "Nova", "the dialog closed on the imported card");
    fs::write(cards.join("Eldoria.json"), json!({"entries": {"0": {"key": ["fog"], "vectorized": true}}}).to_string())
        .unwrap();
    run_act(&mut app, "Import");
    settle(&mut app);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    settle(&mut app);
    let kind = library_kind(&mut app);
    assert_eq!((kind, shown(&mut app)), (Kind::LoreBook, "Eldoria".to_owned()), "a World Info file, named after it");
    let notice = "Imported lore book Eldoria. Dropped vectorized matching on 1 entry.";
    assert_eq!(app.notice.take(), Some(Report::Notice(notice.to_owned())));
    let preset = json!({"version": 0, "kind": "chat_completions_sampler_preset", "name": "Warm", "temperature": 1.5});
    fs::write(cards.join("warm.json"), preset.to_string()).unwrap();
    run_act(&mut app, "Import");
    settle(&mut app);
    let remembered = cards.with_file_name("file-dialog.json");
    fs::remove_file(&remembered).unwrap();
    fs::create_dir(&remembered).unwrap();
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    assert!(failure(&mut app).is_some(), "a start that cannot be remembered is reported");
    fs::remove_dir(&remembered).unwrap();
    let kind = library_kind(&mut app);
    assert_eq!((kind, shown(&mut app)), (Kind::ChatCompletions, "Warm".to_owned()), "and the pick still lands");
    assert!(on_rows(&mut app));
    fs::remove_dir_all(&cards).unwrap();
    run_act(&mut app, "Import");
    let home = super::super::files::home();
    assert_eq!(listing(&mut app)[0], format!("  {}", home.display()), "home when the start cannot be listed");
}

#[test]
fn a_card_carrying_regex_scripts_asks_whether_to_keep_them_and_esc_returns_to_the_listing() {
    let (mut app, _events) = start("file-scripts");
    let cards = cards_in(&app, "file-scripts");
    let scripts =
        json!([{"scriptName": "Hide", "findRegex": "x", "placement": [2]}, {"findRegex": "y", "placement": [1]}]);
    fs::write(cards.join("Nova.JSON"), json!({"name": "Nova", "extensions": {"regex_scripts": scripts}}).to_string())
        .unwrap();
    import_card(&mut app);
    let detail = "This card carries 2 regex scripts: Hide and Nova regex 1.".to_owned();
    let asking = (Some("Regex scripts".to_owned()), Some(detail), vec!["Leave out".to_owned(), "Keep".to_owned()]);
    let listed = |app: &App, name| app.runtime.config().current_fields(Kind::Character, Some(name)).unwrap();
    for (choice, name, rules) in
        [(None, "Nova", json!([])), (Some(KeyCode::Down), "Nova (2)", json!(["Hide", "Nova regex 1"]))]
    {
        settle(&mut app);
        press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
        settle(&mut app);
        assert_eq!((asked(&app), highlighted(&app).as_deref()), (asking.clone(), Some("Leave out")));
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(listing(&mut app)[3], "❯ Nova.JSON", "esc returns to the listing");
        assert!(popup(&app).is_none() && !app.runtime.config().item_exists(Kind::Character, name), "nothing imported");
        press(&mut app, &[KeyCode::Enter]);
        settle(&mut app);
        press(&mut app, &choice.into_iter().chain([KeyCode::Enter]).collect::<Vec<_>>());
        assert_eq!((shown(&mut app), &listed(&app, name)["regex_scripts"]), (name.to_owned(), &rules));
        run_act(&mut app, "Import");
    }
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
    board(app).show(Kind::Persona, "Ada".to_owned());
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
    press(&mut app, &[KeyCode::Enter, KeyCode::Esc, KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Files(_))), "the dialog stays while the export writes");
    settle(&mut app);
    let file = exports.join("old/Ada.json");
    assert!(app.boxes.last().and_then(content::<Library>).is_some(), "the dialog closed");
    assert_eq!(app.notice, Some(Report::Notice(format!("Exported to {}.", file.display()))));
    let exported = |app: &App| app.runtime.config().export_item(Kind::Persona, "Ada").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), exported(&app));
    assert_eq!(app.runtime.file_dialog().directory, Some(exports.join("old")), "the save moved the start");
    write_field(&mut app, "Description", 0, "Changed.");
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
    assert!(app.boxes.last().and_then(content::<Library>).is_some());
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

fn named(items: &[&str]) -> Vec<String> {
    items.iter().map(|&item| item.to_owned()).collect()
}

#[test]
fn a_chat_exports_from_the_picker_in_the_format_and_parts_chosen() {
    let (mut app, _events) = start("transcript-export");
    let exports = exports_in(&app, "transcript-export");
    fs::write(exports.join("chat.jsonl"), "").unwrap();
    fs::write(exports.join("data.json"), "").unwrap();
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Tea?", "They like tea.");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    app.runtime.flush();
    ctrl(&mut app, 's');
    run_act(&mut app, EXPORT);
    let formats = named(&["Plain text", "Markdown", "ShareGPT", "SillyTavern JSONL"]);
    assert_eq!(asked(&app), (Some(EXPORT_AS.to_owned()), None, formats));
    backs_to_menu(&mut app, EXPORT);
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    let parts = ["Disabled messages", "Reasoning", "Metadata", "Swipes", "Diagnostics"];
    let mut rows: Vec<String> = parts.iter().map(|part| format!("[ ] {part}")).collect();
    rows.push(CONTINUE.to_owned());
    assert_eq!(asked(&app), (Some(INCLUDE.to_owned()), None, rows.clone()), "every part, all off at first");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    rows[1] = "[x] Reasoning".to_owned();
    assert_eq!(
        (popup(&app).unwrap().items.clone(), highlighted(&app)),
        (rows.clone(), Some(rows[1].clone())),
        "enter toggles"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        (popup(&app).unwrap().title.clone(), highlighted(&app)),
        (Some(EXPORT_AS.to_owned()), Some("SillyTavern JSONL".to_owned()))
    );
    press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(box_title(&mut app), "Export");
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ old/", "  chat.jsonl"], "the format's extension alone");
    let ui = app.runtime.config().ui;
    let kept = (ui.export_disabled_messages, ui.export_reasoning, ui.export_metadata, ui.export_swipes);
    assert_eq!((kept, ui.export_diagnostics), ((false, true, false, false), false), "the choice kept");
    ctrl(&mut app, 's');
    assert_eq!(field_text(&app).as_deref(), Some("Tea party.jsonl"));
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    let file = exports.join("Tea party.jsonl");
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(picker)) if picker.mode == Mode::Rows));
    let chat = app.runtime.open_chat(&id).unwrap();
    let written =
        transcript::export(&chat, "Tea party", Format::SillyTavern, Include::from_ui(&app.runtime.config().ui));
    assert!(written.contains("They like tea."));
    assert_eq!(fs::read_to_string(&file).unwrap(), written);
    run_act(&mut app, EXPORT);
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    assert_eq!(popup(&app).unwrap().items, rows, "the next export starts from the last choice");
    press(&mut app, &[KeyCode::Esc, KeyCode::Up, KeyCode::Enter]);
    let only = named(&["[ ] Disabled messages", CONTINUE]);
    assert_eq!(popup(&app).unwrap().items, only, "ShareGPT offers disabled messages alone");
    press(&mut app, &[KeyCode::Esc, KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ old/", "  notes.txt"], "plain text skips the parts");
}

#[test]
fn a_transcript_imports_from_any_picker_list_into_a_highlighted_new_chat() {
    let (mut app, _events) = launch("transcript-import");
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/tui/transcript-import/transcripts");
    fs::create_dir_all(&dir).unwrap();
    let conversation = |values: &[&str]| {
        let entries: Vec<Value> = values.iter().map(|value| json!({"from": "human", "value": value})).collect();
        json!({"conversations": entries})
    };
    fs::write(dir.join("bad.json"), "{}").unwrap();
    fs::write(dir.join("notes.txt"), "").unwrap();
    fs::write(dir.join("one.json"), conversation(&["Hi."]).to_string()).unwrap();
    let tea =
        [json!({"chat_metadata": {}}), json!({"name": "Mike", "is_user": true, "mes": "Tea?"}), json!({"mes": "Yes."})];
    fs::write(dir.join("tea.jsonl"), tea.map(|line| line.to_string()).join("\n")).unwrap();
    fs::write(dir.join("two.json"), json!([conversation(&["A."]), conversation(&["B."])]).to_string()).unwrap();
    app.runtime.save_file_dialog(&DialogState { directory: Some(dir.clone()), hidden: false }).unwrap();
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, named(&[IMPORT])), "an empty list offers an import");
    assert!(picker_box(&mut app).1.iter().any(|row| row.contains("❯ Import…")), "drawn over the empty list");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(listing(&mut app)[1..], ["  ../", "❯ bad.json", "  one.json", "  tea.jsonl", "  two.json"]);
    assert_eq!((box_title(&mut app), footer(&mut app)), ("Import".to_owned(), IMPORT_KEYS.to_owned()));
    press(&mut app, &[KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(files(&mut app).note.as_deref(), Some("Not a transcript Ashyo can read."), "the dialog stays open");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(app.notice.take(), Some(Report::Notice("Imported 2 messages.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "tea", "the new chat highlighted");
    run_act(&mut app, IMPORT);
    settle(&mut app);
    press(&mut app, &[KeyCode::End, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(app.notice.take(), Some(Report::Notice("Imported 2 chats.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "two 1", "the first of several highlighted");
    type_text(&mut app, "tea");
    run_act(&mut app, IMPORT);
    settle(&mut app);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    settle(&mut app);
    assert_eq!(app.notice.take(), Some(Report::Notice("Imported 1 message.".to_owned())));
    assert!(picker(&mut app).search.is_empty() && picker(&mut app).chosen().unwrap().label == "one", "past a search");
    assert!(app.chat().is_none(), "nothing opens");
    fs::write(dir.join("zed.json"), conversation(&["Late."]).to_string()).unwrap();
    run_act(&mut app, IMPORT);
    settle(&mut app);
    press(&mut app, &[KeyCode::End, KeyCode::Enter, KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Files(_))), "the dialog waits out the import's writing");
    settle(&mut app);
    assert_eq!(app.notice.take(), Some(Report::Notice("Imported 1 message.".to_owned())));
    assert_eq!(picker(&mut app).chosen().unwrap().label, "zed", "and then lands on the import");
    press(&mut app, &[KeyCode::Esc]);
    new_chat(&mut app);
    set_live(&mut app, Generate::Send("Hi.".to_owned()));
    ctrl(&mut app, 's');
    for act in [IMPORT, EXPORT] {
        run_act(&mut app, act);
        assert_eq!(failure(&mut app).as_deref(), Some("Streaming in progress."), "{act} while a reply streams");
        assert!(matches!(app.boxes.last(), Some(Surface::Picker(picker)) if picker.mode == Mode::Rows));
        press(&mut app, &[KeyCode::Down]);
    }
}
