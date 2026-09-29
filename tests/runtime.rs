use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::chat::{
    self, Bundle, Chat, HumanMessage, Message, Meta, ModelMessage, ParticipantSelection,
    Participants, Prompt, Role, SamplerSelection, Samplers, Selection, SettingsPatch, State,
    TemplateSelection, Timestamp, Turn,
};
use ashyo::config::{ColorScheme, Config, Kind, ProviderKey};
use ashyo::context::{ItemIndex, RequestType, Snapshot, Store, index_context_item_log};
use ashyo::prompt::Inputs;
use ashyo::runtime::{Answer, Direction, Error, Paths, Runtime, StreamEvent};
use ashyo::view::GreetingChange;
use serde_json::{Map, Value, json};

#[path = "support/log.rs"]
mod logs;

/// Fresh paths under a scratch root that does not exist yet.
fn scratch(name: &str) -> Paths {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("runtime")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    }
}

fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

fn selection() -> Selection {
    Selection {
        preset: None,
        overrides: Map::new(),
    }
}

fn sampler_selection() -> SamplerSelection {
    SamplerSelection {
        preset: None,
        overrides: Map::new(),
        hidden_groups: Vec::new(),
    }
}

fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection {
        preset: name.to_owned(),
        overrides: Map::new(),
    }
}

fn bundle(id: &str, name: Option<&str>) -> Bundle {
    Bundle {
        meta: Meta {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            time_created: ts("2026-08-02T10:00:00.000000Z"),
            time_modified: None,
            time_saved: None,
            duration: 0,
            turn_count: 0,
            last_message_excerpt: String::new(),
            persona: "Ada".to_owned(),
            personas: Vec::new(),
            character: "Aria".to_owned(),
            characters: Vec::new(),
        },
        state: State {
            connection: selection(),
            samplers: Samplers {
                chat_completions: sampler_selection(),
                text_completions: sampler_selection(),
            },
            prompt: Prompt {
                system_prompt: selection(),
                context_template: TemplateSelection { preset: None },
                instruct_template: TemplateSelection { preset: None },
            },
            participants: Participants {
                persona: participant("Ada"),
                character: participant("Aria"),
            },
            leaf: None,
        },
        turns: Vec::new(),
    }
}

fn bundle_with_times(id: &str, time_modified: Option<&str>, time_saved: Option<&str>) -> Bundle {
    let mut bundle = bundle(id, None);
    bundle.meta.time_modified = time_modified.map(ts);
    bundle.meta.time_saved = time_saved.map(ts);
    bundle
}

/// `bundle` selecting the shipped persona and character, so opening it changes nothing.
fn openable(mut bundle: Bundle) -> Bundle {
    bundle.state.participants = Participants {
        persona: participant("User"),
        character: participant("Assistant"),
    };
    bundle.meta.persona = "User".to_owned();
    bundle.meta.character = "Assistant".to_owned();
    bundle
}

fn write(paths: &Paths, bundle: &Bundle) {
    bundle
        .write(&paths.chats_dir.join(&bundle.meta.id))
        .unwrap();
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

#[test]
fn prepare_creates_the_directories_and_loads_defaults() {
    let paths = scratch("prepare");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    assert!(paths.config_file.parent().unwrap().is_dir());
    assert!(paths.chats_dir.parent().unwrap().is_dir());
    assert!(paths.chats_dir.is_dir());
    assert!(!paths.config_file.exists());
    assert_eq!(runtime.config(), Config::default());
    assert!(runtime.catalog().is_empty());
}

#[test]
fn prepare_fails_on_an_invalid_config() {
    let paths = scratch("invalid-config");
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, "{").unwrap();
    assert!(Runtime::prepare(paths).is_err());
}

#[test]
fn the_catalog_holds_every_chat_and_skips_the_rest() {
    let paths = scratch("catalog");
    write(&paths, &bundle("a", Some("Tea")));
    write(&paths, &bundle("b", None));
    let no_meta = paths.chats_dir.join("no-meta");
    fs::create_dir_all(&no_meta).unwrap();
    fs::write(no_meta.join("state.json"), "{}").unwrap();
    write(&paths, &bundle("not-json", None));
    fs::write(paths.chats_dir.join("not-json").join("meta.json"), "{").unwrap();
    write(&paths, &bundle("bad-shape", None));
    fs::write(
        paths.chats_dir.join("bad-shape").join("meta.json"),
        r#"{"kind":"meta"}"#,
    )
    .unwrap();
    fs::write(paths.chats_dir.join("meta.json"), "{}").unwrap();

    let mark = logs::mark();
    let catalog = Runtime::prepare(paths.clone()).unwrap().catalog();
    for id in ["not-json", "bad-shape"] {
        let skipped = format!("Skipped chat {id}: metadata file has invalid JSON.");
        assert_eq!(
            logs::reports_since(mark, &skipped),
            [format!("WARN ashyo::runtime::catalog {skipped}")]
        );
    }
    let mut ids: Vec<&str> = catalog.keys().map(String::as_str).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["a", "b"]);
    let entry = &catalog["b"];
    assert_eq!(entry.meta, bundle("b", None).meta);
    assert_eq!(entry.path, paths.chats_dir.join("b"));
}

#[test]
fn display_name_is_the_name_or_else_persona_and_character() {
    let paths = scratch("display-name");
    write(&paths, &bundle("named", Some("Tea")));
    write(&paths, &bundle("unnamed", None));
    let catalog = Runtime::prepare(paths).unwrap().catalog();
    assert_eq!(catalog["named"].display_name, "Tea");
    assert_eq!(catalog["unnamed"].display_name, " / Aria");
}

#[test]
fn file_size_counts_every_file_recursively() {
    let paths = scratch("file-size");
    write(&paths, &bundle("a", None));
    let dir = paths.chats_dir.join("a");
    let nested = dir.join("context").join("blobs");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("blob"), "0123456789").unwrap();
    let expected = ["meta.json", "state.json", "messages.jsonl"]
        .iter()
        .map(|name| file_len(&dir.join(name)))
        .sum::<u64>()
        + 10;
    let catalog = Runtime::prepare(paths).unwrap().catalog();
    assert_eq!(catalog["a"].file_size, expected);
}

#[test]
fn the_snapshot_task_saves_only_modified_chats() {
    let paths = scratch("snapshot");
    let modified = openable(bundle_with_times(
        "modified",
        Some("2026-08-02T10:05:00.000000Z"),
        Some("2026-08-02T10:04:00.000000Z"),
    ));
    let unmodified = openable(bundle_with_times(
        "unmodified",
        Some("2026-08-02T10:05:00.000000Z"),
        Some("2026-08-02T10:05:00.000000Z"),
    ));
    write(&paths, &modified);
    write(&paths, &unmodified);
    let unmodified_meta = fs::read_to_string(paths.chats_dir.join("unmodified/meta.json")).unwrap();

    let runtime = Arc::new(Runtime::prepare(paths.clone()).unwrap());
    runtime.open_chat("modified").unwrap();
    runtime.open_chat("unmodified").unwrap();
    let before = runtime.catalog();
    let never_saved = runtime.create_chat(None);
    runtime
        .with_chat(&never_saved, Chat::mark_modified)
        .unwrap();
    let untouched = runtime.create_chat(None);
    let looping = thread::spawn({
        let runtime = Arc::clone(&runtime);
        move || runtime.run()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !runtime.catalog().contains_key(&never_saved)
        || runtime.catalog()["modified"].meta.time_saved == modified.meta.time_saved
    {
        assert!(Instant::now() < deadline, "the snapshot task never ran");
        thread::sleep(Duration::from_millis(10));
    }
    runtime.stop();
    looping.join().unwrap();

    let catalog = runtime.catalog();
    for id in ["modified", never_saved.as_str()] {
        let chat = runtime.open_chat(id).unwrap();
        let saved = Bundle::read(&paths.chats_dir.join(id)).unwrap();
        assert!(saved.meta.time_saved.unwrap() > chat.time_modified.unwrap());
        assert_eq!(saved, chat.to_bundle());
        assert_eq!(catalog[id].meta, saved.meta);
    }
    assert_eq!(
        fs::read_to_string(paths.chats_dir.join("unmodified/meta.json")).unwrap(),
        unmodified_meta
    );
    assert_eq!(catalog["unmodified"], before["unmodified"]);
    assert!(!paths.chats_dir.join(&untouched).exists());
    assert!(!catalog.contains_key(&untouched));
}

#[test]
fn the_loop_exits_promptly_after_stop() {
    let paths = scratch("stop");
    let runtime = Arc::new(Runtime::prepare(paths).unwrap());
    let looping = thread::spawn({
        let runtime = Arc::clone(&runtime);
        move || runtime.run()
    });
    thread::sleep(Duration::from_millis(250));
    let stopped_at = Instant::now();
    assert!(runtime.stop());
    looping.join().unwrap();
    assert!(stopped_at.elapsed() < Duration::from_secs(1));
    assert!(!runtime.stop());
}

#[test]
fn a_runtime_stopped_before_running_does_not_loop() {
    let runtime = Runtime::prepare(scratch("stop-first")).unwrap();
    assert!(runtime.stop());
    runtime.run();
    assert!(!runtime.stop());
}

fn message(id: &str) -> Message {
    Message::Human(HumanMessage {
        id: id.to_owned(),
        role: Role::User,
        participant: "User".to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: format!("{id} says hi"),
        content_tokens: None,
        content_hash: None,
    })
}

fn turn(id: &str, messages: &[&str]) -> Turn {
    Turn {
        id: id.to_owned(),
        parent: None,
        label: None,
        enabled: true,
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        active_message: Some(0),
        alternates: messages.iter().map(|id| message(id)).collect(),
    }
}

fn saved(paths: &Paths, id: &str) -> Bundle {
    Bundle::read(&paths.chats_dir.join(id)).unwrap()
}

#[test]
fn the_chat_lifecycle_creates_saves_reopens_and_deletes() {
    let paths = scratch("lifecycle");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_chat(Some("Tea".to_owned()));
    let created = runtime.open_chat(&id).unwrap();
    assert_eq!(created.name.as_deref(), Some("Tea"));
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(runtime.catalog().is_empty());

    runtime
        .with_chat(&id, |chat| {
            let message = HumanMessage::new(chat, "Hello.".to_owned());
            let turn = Turn::new(Message::Human(message));
            let turn_id = turn.id.clone();
            chat.register_turn(turn);
            let reply = ModelMessage::new(chat);
            chat.append_message(&turn_id, Message::Model(reply))
                .unwrap();
        })
        .unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(matches!(
        runtime.with_chat(&id, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    let bundle = saved(&paths, &id);
    assert!(bundle.meta.time_saved.is_some());
    assert_eq!(bundle.meta.turn_count, 1);
    assert_eq!(bundle.meta.personas, ["User"]);
    assert_eq!(bundle.meta.characters, ["Assistant"]);
    assert_eq!(runtime.catalog()[&id].meta, bundle.meta);

    let reopened = runtime.open_chat(&id).unwrap();
    assert_eq!(reopened.to_bundle(), bundle);
    assert_eq!(runtime.open_chat(&id).unwrap(), reopened);

    runtime.delete_chat(&id).unwrap();
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(runtime.catalog().is_empty());
    assert!(matches!(
        runtime.with_chat(&id, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    for error in [
        runtime.delete_chat(&id).unwrap_err(),
        runtime.open_chat(&id).unwrap_err(),
    ] {
        assert!(matches!(error, Error::ChatNotFound));
        assert_eq!(error.to_string(), "Chat not found.");
    }
}

#[test]
fn deleting_an_unsaved_chat_is_not_found() {
    let runtime = Runtime::prepare(scratch("delete-unsaved")).unwrap();
    let id = runtime.create_chat(None);
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatNotFound)));
    assert!(runtime.open_chat(&id).is_ok());
}

#[test]
fn closing_a_chat_that_is_not_open_does_nothing() {
    let paths = scratch("close-unopened");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    runtime.close_chat("nothing").unwrap();
    assert!(fs::read_dir(&paths.chats_dir).unwrap().next().is_none());
}

#[test]
fn opening_normalizes_the_chat_against_the_config() {
    let paths = scratch("open-normalizes");
    write(&paths, &bundle("a", None));
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let chat = runtime.open_chat("a").unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert_eq!(chat.state.participants.character.preset, "Assistant");
    assert_eq!(saved(&paths, "a").state, chat.state);
    assert_eq!(saved(&paths, "a").meta, bundle("a", None).meta);
}

#[test]
fn opening_an_open_chat_normalizes_it_and_writes_its_state() {
    let paths = scratch("reopen-normalizes");
    write(&paths, &openable(bundle("a", None)));
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    runtime.open_chat("a").unwrap();
    runtime
        .with_chat("a", |chat| {
            chat.state.participants.persona.preset = "Nobody".to_owned();
            chat.state.prompt.system_prompt.preset = Some("Missing".to_owned());
        })
        .unwrap();
    let chat = runtime.open_chat("a").unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert_eq!(
        chat.state.prompt.system_prompt.preset.as_deref(),
        Some("Default")
    );
    assert_eq!(saved(&paths, "a").state, chat.state);

    let id = runtime.create_chat(None);
    runtime.open_chat(&id).unwrap();
    assert!(!paths.chats_dir.join(&id).exists());
    runtime
        .with_chat(&id, |chat| {
            chat.state.participants.character.preset = "Nobody".to_owned();
        })
        .unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.state.participants.character.preset, "Assistant");
    let state = fs::read_to_string(paths.chats_dir.join(&id).join("state.json")).unwrap();
    assert_eq!(chat::parse_state(&state).unwrap(), chat.state);
    assert!(!runtime.catalog().contains_key(&id));
}

#[test]
fn opening_the_open_temporary_chat_normalizes_it_in_memory_only() {
    let paths = scratch("reopen-temporary");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_temporary_chat(None);
    runtime
        .with_chat(&id, |chat| {
            chat.state.participants.persona.preset = "Nobody".to_owned();
        })
        .unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(fs::read_dir(&paths.chats_dir).unwrap().next().is_none());
}

#[test]
fn operations_that_save_write_the_chat() {
    let paths = scratch("saving-operations");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            for (turn_id, messages) in [("a", &["a1", "a2"][..]), ("b", &["b1"]), ("c", &["c1"])] {
                chat.register_turn(turn(turn_id, messages));
            }
        })
        .unwrap();
    let turn_ids =
        |bundle: Bundle| -> Vec<String> { bundle.turns.into_iter().map(|turn| turn.id).collect() };

    assert_eq!(runtime.rename_chat(&id, " Tea  time ").unwrap(), "Tea time");
    assert_eq!(saved(&paths, &id).meta.name.as_deref(), Some("Tea time"));
    assert_eq!(runtime.catalog()[&id].display_name, "Tea time");
    assert!(matches!(
        runtime.rename_chat(&id, " "),
        Err(Error::Chat(chat::Error::NameRequired))
    ));

    let moved = runtime.move_turn(&id, "a", 2).unwrap();
    assert_eq!(moved, runtime.turn_view(&id, "a").unwrap());
    assert_eq!((moved.id.as_str(), moved.index), ("a", 2));
    assert_eq!(turn_ids(saved(&paths, &id)), ["b", "c", "a"]);
    let error = runtime.move_turn(&id, "a", 3).unwrap_err();
    assert_eq!(error.to_string(), "Invalid turn index.");

    let kept = runtime.delete_message(&id, "a2").unwrap();
    assert_eq!((kept.id.as_str(), kept.deleted), ("a", false));
    let turn = kept.turn.unwrap();
    assert_eq!(turn, runtime.turn_view(&id, "a").unwrap());
    assert_eq!((turn.index, turn.message_count), (2, 1));
    assert_eq!(saved(&paths, &id).turns[2].alternates.len(), 1);
    let gone = runtime.delete_message(&id, "a1").unwrap();
    assert_eq!(
        (gone.id.as_str(), gone.deleted, gone.turn),
        ("a", true, None)
    );
    assert_eq!(turn_ids(saved(&paths, &id)), ["b", "c"]);
    assert!(matches!(
        runtime.delete_message(&id, "a1"),
        Err(Error::Chat(chat::Error::MessageNotFound))
    ));

    assert_eq!(runtime.unregister_turn(&id, "b").unwrap().id, "b");
    assert_eq!(turn_ids(saved(&paths, &id)), ["c"]);

    let before = runtime.catalog()[&id].clone();
    assert!(runtime.unregister_turns(&id, &["zz"]).unwrap().is_empty());
    assert_eq!(runtime.catalog()[&id], before);
    assert_eq!(runtime.unregister_turns(&id, &["c", "zz"]).unwrap(), ["c"]);
    assert_eq!(saved(&paths, &id).meta.turn_count, 0);

    let error = runtime.rename_chat("zz", "Tea").unwrap_err();
    assert!(matches!(error, Error::ChatNotLoaded));
    assert_eq!(error.to_string(), "Chat not loaded.");
}

/// An open chat holding the turns a → b → c, the leaf c, each turn one message `<id>1`.
fn chat_of_three(runtime: &Runtime) -> String {
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            for turn_id in ["a", "b", "c"] {
                chat.register_turn(turn(turn_id, &[&format!("{turn_id}1")]));
            }
        })
        .unwrap();
    id
}

fn transcript_ids(runtime: &Runtime, id: &str) -> Vec<String> {
    let view = runtime.chat_view(id).unwrap();
    view.turns.into_iter().map(|turn| turn.id).collect()
}

#[test]
fn switching_the_leaf_saves_only_where_the_conversation_is() {
    let paths = scratch("switch-leaf");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = chat_of_three(&runtime);
    let modified = runtime.open_chat(&id).unwrap().time_modified;
    runtime.switch_leaf(&id, Some("a")).unwrap();
    assert_eq!(transcript_ids(&runtime, &id), ["a"]);
    let bundle = saved(&paths, &id);
    assert_eq!(bundle.state.leaf.as_deref(), Some("a"));
    assert_eq!(bundle.turns.len(), 3, "the branch left is kept");
    assert_eq!(bundle.meta.time_modified, modified, "nothing but the leaf");
    let entry = &runtime.catalog()[&id];
    assert_eq!(entry.meta.turn_count, 1, "the catalog counts the path");
    assert_eq!(entry.meta.last_message_excerpt, "a1 says hi");

    runtime.switch_leaf(&id, None).unwrap();
    assert!(transcript_ids(&runtime, &id).is_empty());
    assert_eq!(saved(&paths, &id).state.leaf, None);
    assert_eq!(runtime.catalog()[&id].meta.turn_count, 0);
    assert_eq!(runtime.catalog()[&id].meta.last_message_excerpt, "");

    runtime.switch_leaf(&id, Some("c")).unwrap();
    assert_eq!(transcript_ids(&runtime, &id), ["a", "b", "c"]);
    let entry = &runtime.catalog()[&id];
    assert_eq!(entry.meta.turn_count, 3);
    assert_eq!(entry.meta.last_message_excerpt, "c1 says hi");

    let error = runtime.switch_leaf(&id, Some("zz")).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(matches!(
        runtime.switch_leaf("zz", None),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn a_turn_registered_after_a_switch_starts_a_branch_the_transcript_shows() {
    let runtime = Runtime::prepare(scratch("switch-branch")).unwrap();
    let id = chat_of_three(&runtime);
    runtime.switch_leaf(&id, Some("b")).unwrap();
    runtime
        .with_chat(&id, |chat| chat.register_turn(turn("x", &["x1"])))
        .unwrap();
    assert_eq!(transcript_ids(&runtime, &id), ["a", "b", "x"]);
    let view = runtime.turn_view(&id, "x").unwrap();
    assert_eq!(view.index, 2);
    assert_eq!(
        runtime.turn_view(&id, "c").unwrap().index,
        2,
        "on its own branch"
    );
    runtime.unregister_turn(&id, "b").unwrap();
    assert_eq!(transcript_ids(&runtime, &id), ["a", "x"]);
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.turns.len(), 4, "b stays for the branch through c");
    assert_eq!(chat.find_turn("c").unwrap().parent.as_deref(), Some("b"));
}

#[test]
fn labeling_a_turn_saves_it() {
    let paths = scratch("label-turn");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = chat_of_three(&runtime);
    assert_eq!(runtime.label_turn(&id, "b", "  start ").unwrap(), "start");
    assert_eq!(saved(&paths, &id).turns[1].label.as_deref(), Some("start"));
    let error = runtime.label_turn(&id, "b", " ").unwrap_err();
    assert_eq!(error.to_string(), "Label must not be empty.");
    assert_eq!(saved(&paths, &id).turns[1].label.as_deref(), Some("start"));
}

#[test]
fn forking_saves_a_new_open_chat_holding_the_path_down_to_the_turn() {
    let paths = scratch("fork");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = chat_of_three(&runtime);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.label_turn(&id, "a", "opening").unwrap();
    let before = saved(&paths, &id);

    let fork = runtime.fork_chat(&id, "b").unwrap();
    assert_ne!(fork, id);
    assert_eq!(transcript_ids(&runtime, &fork), ["a", "b"]);
    let bundle = saved(&paths, &fork);
    assert_eq!(bundle.state.leaf.as_deref(), Some("b"));
    assert_eq!(bundle.turns.len(), 2);
    assert_eq!(bundle.turns[0].label.as_deref(), Some("opening"));
    assert_eq!(bundle.meta.name.as_deref(), Some("Tea"));
    let entry = &runtime.catalog()[&fork];
    assert_eq!(entry.meta.turn_count, 2);
    assert_eq!(entry.meta.last_message_excerpt, "b1 says hi");
    assert_eq!(saved(&paths, &id), before, "the original is left as it was");
    assert_eq!(transcript_ids(&runtime, &id), ["a", "b", "c"]);

    runtime
        .with_chat(&id, |chat| chat.streaming = true)
        .unwrap();
    let error = runtime.fork_chat(&id, "b").unwrap_err();
    assert!(matches!(
        error,
        Error::Chat(chat::Error::StreamingInProgress)
    ));
    runtime
        .with_chat(&id, |chat| chat.streaming = false)
        .unwrap();
    assert!(matches!(
        runtime.fork_chat(&id, "zz"),
        Err(Error::Chat(chat::Error::TurnNotFound))
    ));
    assert_eq!(runtime.catalog().len(), 2, "a refused fork makes no chat");
}

#[test]
fn editing_a_message_formats_it_with_the_configs_context_template_without_saving() {
    let paths = scratch("edit-message");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| chat.register_turn(turn("a", &["a1"])))
        .unwrap();
    let turn = runtime.edit_message(&id, "a1", "  Hello.\n").unwrap();
    assert_eq!(turn, runtime.turn_view(&id, "a").unwrap());
    assert_eq!(turn.message.unwrap().content, "Hello.");
    let content = runtime
        .with_chat(&id, |chat| {
            chat.find_message("a1").unwrap().content().to_owned()
        })
        .unwrap();
    assert_eq!(content, "Hello.");
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(matches!(
        runtime.edit_message(&id, "zz", "x"),
        Err(Error::Chat(chat::Error::MessageNotFound))
    ));
    assert!(matches!(
        runtime.edit_message("zz", "a1", "x"),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn swiping_toggling_and_editing_reasoning_return_the_turn_without_saving() {
    let paths = scratch("turn-operations");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            chat.register_turn(turn("a", &["a1", "a2", "a3"]));
            let mut model = ModelMessage::new(chat);
            model.id = "b1".to_owned();
            model.reasoning = "Hmm.".to_owned();
            chat.register_turn(Turn::new(Message::Model(model)));
        })
        .unwrap();
    runtime.rename_chat(&id, "Tea").unwrap();
    let saved_before = saved(&paths, &id);
    let active = |runtime: &Runtime| runtime.open_chat(&id).unwrap().turns[0].active_message;

    let left = runtime.swipe_turn(&id, "a", Direction::Left).unwrap();
    assert_eq!(left, runtime.turn_view(&id, "a").unwrap());
    assert_eq!((left.active_message, active(&runtime)), (Some(2), Some(2)));
    let right = runtime.swipe_turn(&id, "a", Direction::Right).unwrap();
    assert_eq!(right, runtime.turn_view(&id, "a").unwrap());
    assert_eq!(right.message.unwrap().id, "a1");

    let toggled = runtime.toggle_turn(&id, "a").unwrap();
    assert_eq!(toggled, runtime.turn_view(&id, "a").unwrap());
    assert!(!toggled.enabled);
    assert!(runtime.toggle_turn(&id, "a").unwrap().enabled);

    let edited = runtime
        .edit_reasoning(&id, "b1", "Thought it through.")
        .unwrap();
    assert_eq!(edited.id, runtime.open_chat(&id).unwrap().turns[1].id);
    assert_eq!(edited, runtime.turn_view(&id, &edited.id).unwrap());
    let model = edited.message.unwrap().model.unwrap();
    assert_eq!(model.reasoning, "Thought it through.");

    assert_eq!(saved(&paths, &id), saved_before);
    let chat = runtime.open_chat(&id).unwrap();
    assert!(
        chat.time_modified > chat.time_saved,
        "left for the snapshot task"
    );

    for error in [
        runtime.swipe_turn(&id, "zz", Direction::Left).unwrap_err(),
        runtime.toggle_turn(&id, "zz").unwrap_err(),
    ] {
        assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    }
    assert!(matches!(
        runtime.edit_reasoning(&id, "zz", "x"),
        Err(Error::Chat(chat::Error::MessageNotFound))
    ));
    assert!(matches!(
        runtime.swipe_turn("zz", "a", Direction::Right),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn swiping_refuses_while_the_chat_streams() {
    let runtime = Runtime::prepare(scratch("swipe-streaming")).unwrap();
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            chat.register_turn(turn("a", &["a1", "a2"]));
            chat.streaming = true;
        })
        .unwrap();
    let before = runtime.open_chat(&id).unwrap();
    let error = runtime.swipe_turn(&id, "a", Direction::Right).unwrap_err();
    assert!(matches!(
        error,
        Error::Chat(chat::Error::StreamingInProgress)
    ));
    assert_eq!(error.to_string(), "Streaming in progress.");
    assert_eq!(runtime.open_chat(&id).unwrap(), before);
}

#[test]
fn editing_the_reasoning_of_a_human_message_refuses_and_changes_nothing() {
    let runtime = Runtime::prepare(scratch("reasoning-human")).unwrap();
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| chat.register_turn(turn("a", &["a1"])))
        .unwrap();
    let before = runtime.open_chat(&id).unwrap();
    let error = runtime.edit_reasoning(&id, "a1", "Why.").unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::ReasoningNotModel)));
    assert_eq!(error.to_string(), "Only a model message has reasoning.");
    let after = runtime.open_chat(&id).unwrap();
    assert_eq!(after.time_modified, before.time_modified);
    assert_eq!(after.turns[0].time_modified, before.turns[0].time_modified);
    let modified = |chat: &Chat| match &chat.turns[0].alternates[0] {
        Message::Human(message) => message.time_modified,
        Message::Model(_) => panic!("a human message"),
    };
    assert_eq!(modified(&after), modified(&before));
    assert_eq!(after, before);
}

#[test]
fn a_settings_patch_returns_the_greetings_turn_it_seeded_and_took_out() {
    let runtime = Runtime::prepare(scratch("settings-seeding")).unwrap();
    let values = serde_json::json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
    let values = values.as_object().unwrap();
    runtime
        .save_library_object(ashyo::config::Kind::Character, None, "Nyx", values)
        .unwrap();
    let values = serde_json::json!({"description": "Owl.", "greetings": ["Hoo."]});
    runtime
        .save_library_object(
            ashyo::config::Kind::Character,
            None,
            "Hoot",
            values.as_object().unwrap(),
        )
        .unwrap();
    let id = runtime.create_chat(None);
    let persona = SettingsPatch {
        persona: Some("User".to_owned()),
        ..Default::default()
    };
    let unchanged = GreetingChange::default();
    assert_eq!(
        runtime.update_chat_settings(&id, &persona).unwrap(),
        unchanged
    );
    let character = |name: &str| SettingsPatch {
        character: Some(name.to_owned()),
        ..Default::default()
    };
    let seeded = runtime
        .update_chat_settings(&id, &character("Nyx"))
        .unwrap();
    assert_eq!(seeded.removed, None);
    let seeded = seeded.seeded.unwrap();
    let turn_id = runtime.open_chat(&id).unwrap().turns[0].id.clone();
    assert_eq!(seeded, runtime.turn_view(&id, &turn_id).unwrap());
    assert_eq!((seeded.index, seeded.message_count), (0, 2));
    assert_eq!(seeded.message.unwrap().content, "Hi.");
    assert_eq!(
        runtime
            .update_chat_settings(&id, &character("Nyx"))
            .unwrap(),
        unchanged
    );
    let change = runtime
        .update_chat_settings(&id, &character("Hoot"))
        .unwrap();
    assert_eq!(change.removed.as_deref(), Some(turn_id.as_str()));
    let seeded = change.seeded.unwrap();
    assert_eq!(seeded.message.unwrap().content, "Hoo.");
    let change = runtime
        .update_chat_settings(&id, &character("Assistant"))
        .unwrap();
    assert_eq!(change.removed, Some(seeded.id));
    assert_eq!(change.seeded, None);
    assert!(runtime.open_chat(&id).unwrap().turns.is_empty());
}

// The context store and the temporary chat.

/// A record a crash left for a message no chat holds.
const STALE_RECORD_ID: &str = "00000000-0000-4000-8000-0000000000cc";

const STALE_RECORD: &str = r#"{"kind":"context_record","version":0,"items":[]}"#;

/// Point the open chat with `id` at koboldcpp, so a generation can freeze its inputs.
fn connect(runtime: &Runtime, id: &str) {
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Koboldcpp)),
        ..Default::default()
    };
    runtime.update_chat_settings(id, &patch).unwrap();
}

fn add_user_turn(runtime: &Runtime, id: &str, content: &str) {
    runtime
        .with_chat(id, |chat| {
            let message = HumanMessage::new(chat, content.to_owned());
            chat.register_turn(Turn::new(Message::Human(message)));
        })
        .unwrap();
}

/// Generate a reply holding `content` in a new turn of the open chat with `id`, and record it;
/// the reply's id.
fn record_reply(runtime: &Runtime, id: &str, content: &str) -> String {
    let config = runtime.config();
    let chat = runtime.open_chat(id).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let snapshot =
        Snapshot::new(&chat, &config, inputs, None, RequestType::Completion, None).unwrap();
    let message_id = runtime
        .with_chat(id, |chat| {
            let mut message = ModelMessage::new(chat);
            message.content = content.to_owned();
            let message_id = message.id.clone();
            chat.register_turn(Turn::new(Message::Model(message)));
            message_id
        })
        .unwrap();
    runtime
        .persist_context_record(id, &message_id, &snapshot)
        .unwrap();
    message_id
}

fn record_ids(store: &Store) -> Vec<String> {
    let mut ids = store.list_record_ids().unwrap();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[test]
fn closing_and_opening_sweep_the_context_store_and_cache_its_item_index() {
    let paths = scratch("context-lifecycle");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let id = runtime.create_chat(None);
    assert_eq!(
        runtime.open_chat(&id).unwrap().context_item_index,
        Some(ItemIndex::default())
    );
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    let first = record_reply(&runtime, &id, "Very well.");
    add_user_turn(&runtime, &id, "Continue.");
    let second = record_reply(&runtime, &id, "As you wish.");
    let expected = sorted(vec![first, second.clone()]);
    let store = Store::new(&paths.chats_dir.join(&id));
    let cached = runtime.open_chat(&id).unwrap().context_item_index.unwrap();
    assert_eq!(cached, index_context_item_log(&store).unwrap());
    assert!(cached.next_seq > 1);

    store.write_record(STALE_RECORD_ID, STALE_RECORD).unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(matches!(
        runtime.with_chat(&id, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    assert_eq!(record_ids(&store), expected);

    store.write_record(STALE_RECORD_ID, STALE_RECORD).unwrap();
    let reopened = runtime.open_chat(&id).unwrap();
    assert_eq!(record_ids(&store), expected);
    assert_eq!(
        reopened.context_item_index,
        Some(index_context_item_log(&store).unwrap())
    );
    let payload = runtime.read_message_itemization(&id, &second).unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["status"], "recorded");
    let contents: Vec<&str> = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"].as_str().unwrap())
        .collect();
    assert!(contents.ends_with(&["Begin.", "Very well.", "Continue."]));
}

#[test]
fn the_context_gc_task_sweeps_the_records_of_open_chats() {
    let paths = scratch("context-gc");
    let runtime = Arc::new(Runtime::prepare(paths.clone()).unwrap());
    let id = runtime.create_chat(None);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    let reply = record_reply(&runtime, &id, "Very well.");
    let store = Store::new(&paths.chats_dir.join(&id));
    store.write_record(STALE_RECORD_ID, STALE_RECORD).unwrap();
    let looping = thread::spawn({
        let runtime = Arc::clone(&runtime);
        move || runtime.run()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while store.read_record(STALE_RECORD_ID).unwrap().is_some() {
        assert!(Instant::now() < deadline, "the context-gc task never ran");
        thread::sleep(Duration::from_millis(10));
    }
    runtime.stop();
    looping.join().unwrap();
    assert_eq!(record_ids(&store), [reply]);
}

/// A task's failure is swallowed by the loop, so it is logged: once, as the context-gc task,
/// which fails here because the chat's records directory is a file, runs once in five minutes.
#[test]
fn a_failed_task_is_logged_once() {
    let paths = scratch("task-failure");
    let runtime = Arc::new(Runtime::prepare(paths.clone()).unwrap());
    let id = runtime.create_chat(None);
    let store = Store::new(&paths.chats_dir.join(&id));
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.records_dir(), "not a directory").unwrap();
    let mark = logs::mark();
    let looping = thread::spawn({
        let runtime = Arc::clone(&runtime);
        move || runtime.run()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while logs::reports_since(mark, &id).is_empty() {
        assert!(Instant::now() < deadline, "the failure was never logged");
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(350));
    runtime.stop();
    looping.join().unwrap();
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].starts_with("ERROR ashyo::runtime::tasks Task context-gc failed: "),
        "{}",
        reports[0]
    );
}

#[test]
fn a_temporary_chat_is_never_saved_and_records_nothing() {
    let paths = scratch("temporary");
    let runtime = Arc::new(Runtime::prepare(paths.clone()).unwrap());
    let id = runtime.create_temporary_chat(Some("Scratch".to_owned()));
    assert_eq!(
        runtime.open_chat(&id).unwrap().name.as_deref(),
        Some("Scratch")
    );
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Hello.");
    let reply = record_reply(&runtime, &id, "Nothing persists.");
    runtime.rename_chat(&id, "Other").unwrap();
    runtime
        .move_turn(&id, &runtime.open_chat(&id).unwrap().turns[0].id, 1)
        .unwrap();
    runtime.edit_message(&id, &reply, "Still nothing.").unwrap();
    assert!(runtime.delete_message(&id, &reply).unwrap().deleted);
    assert_eq!(
        runtime.open_chat(&id).unwrap().name.as_deref(),
        Some("Other")
    );

    let registered = runtime.create_chat(None);
    runtime.with_chat(&registered, Chat::mark_modified).unwrap();
    let looping = thread::spawn({
        let runtime = Arc::clone(&runtime);
        move || runtime.run()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !runtime.catalog().contains_key(&registered) {
        assert!(Instant::now() < deadline, "the snapshot task never ran");
        thread::sleep(Duration::from_millis(10));
    }
    runtime.stop();
    looping.join().unwrap();
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(!runtime.catalog().contains_key(&id));
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatNotFound)));

    runtime.close_chat(&id).unwrap();
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(matches!(
        runtime.with_chat(&id, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    assert!(matches!(runtime.open_chat(&id), Err(Error::ChatNotFound)));
}

#[test]
fn discarding_the_temporary_chat_needs_one_open() {
    let runtime = Runtime::prepare(scratch("discard-temporary")).unwrap();
    let error = runtime.discard_temporary_chat("nothing").unwrap_err();
    assert!(matches!(error, Error::ChatNotFound));
    let replaced = runtime.create_temporary_chat(None);
    let current = runtime.create_temporary_chat(None);
    assert!(matches!(
        runtime.with_chat(&replaced, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    runtime.discard_temporary_chat(&replaced).unwrap();
    assert!(runtime.with_chat(&current, |_| ()).is_ok());
    runtime.discard_temporary_chat(&current).unwrap();
    assert!(matches!(
        runtime.with_chat(&current, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    assert!(matches!(
        runtime.discard_temporary_chat(&current),
        Err(Error::ChatNotFound)
    ));
}

fn values(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn a_ui_update_is_saved_and_kept() {
    let paths = scratch("ui-update");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    runtime
        .update_ui(&values(
            json!({"color_scheme": "rose_mist", "show_message_indices": false}),
        ))
        .unwrap();
    let mut expected = Config::default();
    expected.ui.color_scheme = ColorScheme::RoseMist;
    expected.ui.show_message_indices = false;
    assert_eq!(runtime.config(), expected);
    assert_eq!(Config::load(&paths.config_file).unwrap(), expected);
    runtime
        .update_ui(&values(json!({"color_scheme": "blue_graphite"})))
        .unwrap();
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&paths.config_file).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"version": 0, "ui": {"show_message_indices": false}})
    );
}

#[test]
fn a_refused_ui_update_keeps_nothing() {
    let paths = scratch("ui-refused");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let cases = [
        (
            json!({"render_markdown": false, "color_scheme": "red"}),
            "config.ui.color_scheme",
        ),
        (
            json!({"render_markdown": false, "message_font_size": "large"}),
            "config.ui.message_font_size",
        ),
    ];
    for (change, path) in cases {
        let Error::Config(error) = runtime.update_ui(&values(change)).unwrap_err() else {
            panic!("a config error");
        };
        assert_eq!(error.path(), Some(path));
        assert_eq!(runtime.config(), Config::default());
        assert!(!paths.config_file.exists());
    }
}

#[test]
fn a_ui_update_that_fails_to_save_keeps_nothing() {
    let paths = scratch("ui-unsaved");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    fs::create_dir_all(paths.config_file.with_extension("tmp")).unwrap();
    let error = runtime
        .update_ui(&values(json!({"render_markdown": false})))
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert_eq!(runtime.config(), Config::default());
    assert!(!paths.config_file.exists());
}

// Provider requests off the caller's thread.

/// A koboldcpp on a loopback port answering each request for its context window only once the
/// test releases it, the first to arrive with `first` and every later one with `later`; each request's
/// arrival is told to the test. Endpoint probes, which send nothing, are let through.
struct HeldBackend {
    port: u16,
    arrivals: mpsc::Receiver<()>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl HeldBackend {
    fn start(first: i64, later: i64) -> HeldBackend {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (arrive, arrivals) = mpsc::channel();
        let release: Arc<(Mutex<bool>, Condvar)> = Arc::default();
        let gate = Arc::clone(&release);
        let arrived = Arc::new(AtomicUsize::new(0));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (arrive, gate, arrived) =
                    (arrive.clone(), Arc::clone(&gate), Arc::clone(&arrived));
                thread::spawn(move || {
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    while reader.read_line(&mut line).unwrap_or(0) > 0
                        && !line.ends_with("\r\n\r\n")
                    {}
                    let value = if arrived.fetch_add(1, Ordering::SeqCst) == 0 {
                        first
                    } else {
                        later
                    };
                    let _ = arrive.send(());
                    let (open, opened) = &*gate;
                    let open = open.lock().unwrap();
                    drop(opened.wait_while(open, |open| !*open).unwrap());
                    let body = format!(r#"{{"value":{value}}}"#);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        HeldBackend {
            port,
            arrivals,
            release,
        }
    }

    /// Wait for the next request to arrive.
    fn arrived(&self) {
        self.arrivals
            .recv_timeout(Duration::from_secs(10))
            .expect("a request arrives");
    }

    fn release(&self) {
        let (open, opened) = &*self.release;
        *open.lock().unwrap() = true;
        opened.notify_all();
    }
}

/// A saved chat on koboldcpp reaching the loopback `port`, closed.
fn closed_koboldcpp_chat(runtime: &Runtime, port: u16) -> String {
    let id = runtime.create_chat(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Koboldcpp)),
        connection_overrides: values(json!({"address": "127.0.0.1", "port": port})),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.close_chat(&id).unwrap();
    id
}

fn context_size(runtime: &Runtime, id: &str) -> Value {
    let config = runtime.config();
    runtime
        .with_chat(id, |chat| {
            chat.setting(&config, Kind::Connection, "context_size")
                .unwrap()
                .value
        })
        .unwrap()
}

/// The next event, waiting for it.
fn next_event(events: &mpsc::Receiver<StreamEvent>) -> StreamEvent {
    events
        .recv_timeout(Duration::from_secs(10))
        .expect("an event arrives")
}

#[test]
fn opening_a_chat_returns_before_its_connection_answers() {
    let runtime = Runtime::prepare(scratch("open-unanswered")).unwrap();
    let backend = HeldBackend::start(13312, 13312);
    let id = closed_koboldcpp_chat(&runtime, backend.port);
    let events = runtime.stream_events();
    let chat = runtime.open_chat(&id).unwrap();
    backend.arrived();
    let config = runtime.config();
    let size = chat.setting(&config, Kind::Connection, "context_size");
    assert_eq!(
        size.unwrap().value,
        Value::Null,
        "opened with nothing learned"
    );
    backend.release();
    assert!(matches!(
        next_event(&events),
        StreamEvent::Refreshed { chat_id } if chat_id == id
    ));
    assert_eq!(context_size(&runtime, &id), json!(13312));
}

#[test]
fn a_refresh_answers_only_the_opening_it_was_started_for() {
    let runtime = Runtime::prepare(scratch("refresh-opening")).unwrap();
    let backend = HeldBackend::start(13312, 8192);
    let id = closed_koboldcpp_chat(&runtime, backend.port);
    let events = runtime.stream_events();
    let mark = logs::mark();
    runtime.open_chat(&id).unwrap();
    backend.arrived();
    runtime.close_chat(&id).unwrap();
    runtime.open_chat(&id).unwrap();
    backend.arrived();
    backend.release();
    assert!(matches!(
        next_event(&events),
        StreamEvent::Refreshed { chat_id } if chat_id == id
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while logs::reports_since(mark, &id).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the stale answer was not dropped"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let reports = logs::reports_since(mark, &id);
    assert!(reports[0].starts_with("WARN "), "{reports:?}");
    assert!(reports[0].contains("learned nothing"), "{reports:?}");
    assert_eq!(
        context_size(&runtime, &id),
        json!(8192),
        "the reopening's answer, the first opening's dropped"
    );
    assert!(
        events.try_recv().is_err(),
        "nothing sent for the first opening"
    );
}

#[test]
fn a_panicking_worker_is_logged_and_the_runtime_goes_on() {
    let runtime = Runtime::prepare(scratch("worker-panic")).unwrap();
    let events = runtime.stream_events();
    let mark = logs::mark();
    let panicked = runtime.start_request("listing", |_| panic!("a worker panicked on purpose"));
    match next_event(&events) {
        StreamEvent::Refused { request, error } => {
            assert_eq!(request, panicked);
            assert_eq!(
                error.to_string(),
                "The listing panicked.",
                "a failed answer"
            );
        }
        event => panic!("not a refusal: {event:?}"),
    }
    let entry = "[ashyo worker listing] panicked: a worker panicked on purpose";
    let line = (logs::lines_since(mark).into_iter())
        .find(|line| line.contains(entry))
        .expect("the panic is logged");
    assert!(line.starts_with("ERROR "), "{line}");
    let request = runtime.start_request("after", |_| Ok(Answer::ConnectionTested));
    assert!(matches!(
        next_event(&events),
        StreamEvent::Answered { request: answered, answer: Answer::ConnectionTested }
            if answered == request
    ));
    let id = runtime.create_chat(None);
    assert!(
        runtime.with_chat(&id, |_| ()).is_ok(),
        "the runtime's lock is taken still"
    );
}
