use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ashyo::chat::{
    Bundle, Chat, Meta, ParticipantSelection, Participants, Prompt, SamplerSelection, Samplers,
    Selection, State, TemplateSelection, Timestamp,
};
use ashyo::config::Config;
use ashyo::runtime::{Paths, Runtime};
use serde_json::Map;

/// Fresh paths under a scratch root that does not exist yet.
fn scratch(name: &str) -> Paths {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("runtime")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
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
    assert_eq!(runtime.config(), &Config::default());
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

    let catalog = Runtime::prepare(paths.clone()).unwrap().catalog();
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
