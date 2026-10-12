use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use log::{error, info};

use crate::context::sweep_chat_context_records;
use crate::report::Chain;

use super::{Result, Runtime};

const CONTEXT_GC_INTERVAL: Duration = Duration::from_secs(300);

pub(super) type Task = (&'static str, fn(&Runtime) -> Result<()>);

pub(super) const TASKS: &[Task] =
    &[("snapshot-chats", snapshot_chats), ("merge-journals", merge_journals), ("context-gc", context_gc)];

pub(super) fn run_task(runtime: &Runtime, (name, task): &Task) {
    match panic::catch_unwind(AssertUnwindSafe(|| task(runtime))) {
        Ok(Ok(())) => {}
        Ok(Err(failure)) => error!("Task {name} failed: {}", Chain(&failure)),
        Err(payload) => error!("[ashyo state task {name}] panicked: {}", panic_message(&*payload)),
    }
}

pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>")
}

pub(super) fn snapshot_chats(runtime: &Runtime) -> Result<()> {
    let mut shared = runtime.lock();
    let unsaved: Vec<String> =
        (shared.registered_chats.values()).filter(|chat| chat.unsaved()).map(|chat| chat.id.clone()).collect();
    for id in unsaved {
        runtime.save(&mut shared, &id)?;
    }
    Ok(())
}

fn merge_journals(runtime: &Runtime) -> Result<()> {
    runtime.merge_journals();
    Ok(())
}

fn context_gc(runtime: &Runtime) -> Result<()> {
    let mut shared = runtime.lock();
    let now = Instant::now();
    if shared.context_gc_last_run.is_some_and(|last| now - last < CONTEXT_GC_INTERVAL) {
        return Ok(());
    }
    shared.context_gc_last_run = Some(now);
    for chat in shared.registered_chats.values() {
        let removed = sweep_chat_context_records(&runtime.store(&chat.id), chat)?;
        info!("Swept the context records of chat {}: removed {removed}", chat.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, Once};

    use log::{Level, Log, Metadata, Record};

    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::Receiver;

    use serde_json::json;

    use super::*;
    use crate::chat::{self, Bundle, Chat, HumanMessage, Message, ModelMessage, TreeViewKind, Turn};
    use crate::config::{Config, Kind};
    use crate::context::hash_context_content;
    use crate::runtime::merge::MERGE_DELAY;
    use crate::runtime::{Direction, Error, StreamEvent, test_runtime};
    use crate::settings_patch;

    static ENTRIES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Capture;

    impl Log for Capture {
        fn enabled(&self, _: &Metadata) -> bool {
            true
        }

        fn log(&self, record: &Record) {
            let entry = format!("{} {}", record.level(), record.args());
            ENTRIES.lock().unwrap().push(entry);
        }

        fn flush(&self) {}
    }

    fn capture_logs() {
        static CAPTURE: Once = Once::new();
        CAPTURE.call_once(|| {
            log::set_logger(&Capture).unwrap();
            log::set_max_level(Level::Trace.to_level_filter());
        });
    }

    fn runtime(name: &str) -> Runtime {
        test_runtime("tasks", name)
    }

    fn panic_holding_lock(runtime: &Runtime) -> Result<()> {
        let _shared = runtime.lock();
        panic!("a task panicked on purpose");
    }

    fn panic_with_string(_: &Runtime) -> Result<()> {
        panic!("{} panicked on purpose", "a formatted task");
    }

    #[test]
    fn a_panicking_task_is_logged_and_the_next_still_runs() {
        capture_logs();
        let runtime = runtime("panicking-task");
        run_task(&runtime, &("panic-holding-lock", panic_holding_lock));
        run_task(&runtime, &("panic-with-string", panic_with_string));
        run_task(&runtime, &("context-gc", context_gc));
        assert!(runtime.lock().context_gc_last_run.is_some());
        let entries = ENTRIES.lock().unwrap();
        let panics: Vec<_> = entries.iter().filter(|e| e.contains("panicked")).collect();
        assert_eq!(
            panics,
            [
                "ERROR [ashyo state task panic-holding-lock] panicked: a task panicked on purpose",
                "ERROR [ashyo state task panic-with-string] panicked: a formatted task panicked \
                 on purpose",
            ]
        );
    }

    #[test]
    fn an_opaque_payload_is_named_as_the_standard_hook_does() {
        assert_eq!(panic_message(&42), "Box<dyn Any>");
    }

    fn add_turn(runtime: &Runtime, id: &str, turn: &str, messages: &[&str], parent: Option<&str>) {
        runtime
            .with_chat(id, |chat| {
                let messages = messages.iter().map(|message| {
                    let mut model = ModelMessage::new(chat, &Config::default());
                    model.id = (*message).to_owned();
                    Message::Model(model)
                });
                let mut made =
                    Turn::new(Message::Human(HumanMessage::new(chat, &Config::default(), "Hello.".to_owned())));
                made.id = turn.to_owned();
                made.alternates = messages.collect();
                match parent {
                    Some(parent) => chat.register_reply(Turn { parent: Some(parent.to_owned()), ..made }),
                    None => chat.register_turn(made),
                }
            })
            .unwrap();
    }

    fn journal_lines(dir: &Path) -> usize {
        fs::read_to_string(dir.join("journal.jsonl")).map_or(0, |journal| journal.lines().count())
    }

    fn next_merge(events: &Receiver<StreamEvent>) -> String {
        loop {
            match events.recv_timeout(Duration::from_secs(10)).expect("the merge ends") {
                StreamEvent::Merged { chat_id } => return chat_id,
                _ => continue,
            }
        }
    }

    #[test]
    fn every_saved_change_reloads_as_the_chat_stands() {
        let runtime = runtime("journal-changes");
        let greetings = json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
        runtime.save_library_object(Kind::Character, None, "Nyx", greetings.as_object().unwrap()).unwrap();
        let id = runtime.create_chat(None);
        let dir = runtime.paths.chats_dir.join(&id);
        runtime.rename_chat(&id, "Tea").unwrap();
        let check = |what: &str| {
            snapshot_chats(&runtime).unwrap();
            let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
            assert!(!chat.unsaved(), "{what}");
            assert_eq!(Bundle::read(&dir).unwrap(), chat.to_bundle(), "{what}");
        };
        add_turn(&runtime, &id, "a", &["a1"], None);
        check("a new turn");
        add_turn(&runtime, &id, "b", &["b1"], None);
        check("a new reply");
        let grow = |chat: &mut Chat| chat.find_message_mut("b1").unwrap().edit("Once upon".to_owned());
        runtime.with_chat(&id, grow).unwrap();
        check("a streamed reply growing");
        let messages = fs::read(dir.join("messages.jsonl")).unwrap();
        let lines = journal_lines(&dir);
        runtime.toggle_turn(&id, "a").unwrap();
        check("a disabled turn");
        assert_eq!(journal_lines(&dir), lines + 1, "the one turn alone");
        assert_eq!(fs::read(dir.join("messages.jsonl")).unwrap(), messages, "messages.jsonl untouched");
        runtime.toggle_turn(&id, "a").unwrap();
        check("an enabled turn");
        runtime.edit_message(&id, "a1", "Edited.").unwrap();
        check("an edit");
        runtime.edit_reasoning(&id, "b1", "Hmm.").unwrap();
        check("an edited reasoning");
        let alternate = |chat: &mut Chat| {
            let mut model = ModelMessage::new(chat, &Config::default());
            model.id = "b2".to_owned();
            chat.append_message("b", Message::Model(model)).unwrap();
        };
        runtime.with_chat(&id, alternate).unwrap();
        check("a new alternate");
        runtime.swipe_turn(&id, "b", Direction::Left).unwrap();
        check("a swipe");
        runtime.delete_message(&id, "b2").unwrap();
        check("a deleted alternate");
        runtime.label_turn(&id, "a", "start").unwrap();
        check("a label");
        runtime.clear_label(&id, "a").unwrap();
        check("a cleared label");
        let modified = runtime.with_chat(&id, |chat| chat.time_modified).unwrap();
        assert!(runtime.stamp_content_tokens(&id, "a1", 3, hash_context_content("Edited.")));
        assert_eq!(runtime.with_chat(&id, |chat| chat.time_modified).unwrap(), modified, "a stamp modifies nothing");
        check("a token stamp");
        add_turn(&runtime, &id, "c", &["c1"], None);
        add_turn(&runtime, &id, "d", &["d1"], None);
        runtime.move_turn(&id, "d", 1).unwrap();
        check("an unbranched move");
        add_turn(&runtime, &id, "x", &["x1"], Some("d"));
        runtime.move_turn(&id, "b", 1).unwrap();
        check("a branched move");
        runtime.switch_leaf(&id, Some("x")).unwrap();
        runtime.set_tree_view(&id, TreeViewKind::ActiveBranch).unwrap();
        check("a switched leaf and tree view");
        runtime.unregister_turn(&id, "d").unwrap();
        check("a deleted turn others hang from");
        runtime.unregister_turns(&id, &["x", "a"]).unwrap();
        check("deleted turns");
        runtime.update_chat_settings(&id, &settings_patch!(character: Some("Nyx".to_owned()))).unwrap();
        check("a settings change");
        runtime.restart_chat(&id).unwrap();
        check("a restart's greetings");
        let config = runtime.config();
        let size = |chat: &mut Chat| chat.set_setting(&config, Kind::Connection, "context_size", &json!(4096));
        runtime.with_chat(&id, size).unwrap().unwrap();
        check("a learned context size");
        let leaf = runtime.with_chat(&id, |chat| chat.leaf().unwrap().to_owned()).unwrap();
        let fork = runtime.fork_chat(&id, &leaf).unwrap();
        let forked = runtime.with_chat(&fork, |chat| chat.to_bundle()).unwrap();
        assert_eq!(Bundle::read(&runtime.paths.chats_dir.join(&fork)).unwrap(), forked, "a fork");
    }

    #[test]
    fn a_one_turn_change_saves_without_reading_every_turn() {
        let read = |count: usize| {
            let runtime = runtime(&format!("journal-reads-{count}"));
            let id = runtime.create_chat(None);
            for n in 0..count {
                add_turn(&runtime, &id, &format!("t{n}"), &[&format!("m{n}")], None);
            }
            snapshot_chats(&runtime).unwrap();
            let before = chat::READ_TURNS.with(std::cell::Cell::get);
            runtime.toggle_turn(&id, &format!("t{}", count - 1)).unwrap();
            snapshot_chats(&runtime).unwrap();
            chat::READ_TURNS.with(std::cell::Cell::get) - before
        };
        assert_eq!(read(20), read(200), "the save of a toggle reads as many turns in a short chat as in a long one");
    }

    #[test]
    fn a_journal_merges_after_five_still_seconds_and_at_close() {
        let runtime = runtime("journal-merge");
        let events = runtime.stream_events();
        let id = runtime.create_chat(None);
        let dir = runtime.paths.chats_dir.join(&id);
        runtime.rename_chat(&id, "Tea").unwrap();
        add_turn(&runtime, &id, "a", &["a1"], None);
        snapshot_chats(&runtime).unwrap();
        let saved = runtime.lock().journals[&id];
        let due = |after: Duration| runtime.lock().due_merges(saved + after);
        assert!(due(MERGE_DELAY - Duration::from_millis(1)).is_empty(), "not before five seconds");
        assert_eq!(due(MERGE_DELAY), std::slice::from_ref(&id));
        runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
        assert!(due(MERGE_DELAY).is_empty(), "nothing streaming in it");
        runtime.with_chat(&id, |chat| chat.streaming = false).unwrap();

        let merged = chat::merge_journal(&dir, chat::journal_length(&dir).unwrap()).unwrap();
        let length = chat::journal_length(&dir).unwrap();
        add_turn(&runtime, &id, "b", &["b1"], None);
        snapshot_chats(&runtime).unwrap();
        chat::commit_merge(&dir, &merged, length).unwrap();
        assert!(!merged.exists(), "renamed over messages.jsonl");
        assert_eq!(journal_lines(&dir), 1, "the change made while it ran is kept");
        let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
        assert_eq!(Bundle::read(&dir).unwrap(), chat.to_bundle());

        runtime.lock().journals.insert(id.clone(), Instant::now() - MERGE_DELAY);
        merge_journals(&runtime).unwrap();
        assert_eq!(next_merge(&events), id);
        assert!(!dir.join("journal.jsonl").exists());
        assert_eq!(fs::read_to_string(dir.join("messages.jsonl")).unwrap(), chat::messages_to_string(&chat.turns));
        assert!(runtime.lock().journals.is_empty());

        runtime.toggle_turn(&id, "a").unwrap();
        assert!(runtime.close_chat(&id).unwrap(), "a close merges what it saved");
        assert_eq!(next_merge(&events), id);
        assert!(!dir.join("journal.jsonl").exists());
        let reopened = runtime.open_chat(&id).unwrap();
        assert!(!reopened.turns[0].enabled);
        let meta = dir.join("meta.json");
        let written = (fs::read(&meta).unwrap(), fs::metadata(&meta).unwrap().modified().unwrap());
        assert!(!runtime.close_chat(&id).unwrap(), "nothing to merge");
        assert_eq!((fs::read(&meta).unwrap(), fs::metadata(&meta).unwrap().modified().unwrap()), written);
        assert!(!dir.join("journal.jsonl").exists(), "nothing changed, nothing written");
    }

    #[test]
    fn a_finished_merges_callback_leaves_a_merge_started_after_it() {
        let runtime = runtime("journal-merge-finished");
        let events = runtime.stream_events();
        let id = "again".to_owned();
        runtime.lock().merging.push(id.clone());
        runtime.merged(id.clone(), Some(Ok(())));
        assert_eq!(next_merge(&events), id);
        assert_eq!(runtime.merging(), std::slice::from_ref(&id), "the finished merge removed its own entry already");
        runtime.merged(id.clone(), Some(Err(Error::ChatNotFound)));
        assert_eq!(next_merge(&events), id);
        assert!(runtime.merging().is_empty(), "a failed merge leaves through its callback");
        runtime.lock().merging.push(id.clone());
        runtime.merged(id.clone(), None);
        assert_eq!(next_merge(&events), id);
        assert!(runtime.merging().is_empty(), "a panicked merge leaves through its callback");
    }

    #[test]
    fn an_open_waits_for_the_chats_running_merge() {
        let runtime = runtime("journal-merge-open");
        let events = runtime.stream_events();
        let id = runtime.create_chat(None);
        let dir = runtime.paths.chats_dir.join(&id);
        add_turn(&runtime, &id, "a", &["a1"], None);
        snapshot_chats(&runtime).unwrap();
        runtime.toggle_turn(&id, "a").unwrap();
        runtime.lock().merging.push(id.clone());
        assert!(runtime.close_chat(&id).unwrap());
        let loads = || chat::LOADS.load(std::sync::atomic::Ordering::SeqCst);
        let before = loads();
        runtime.start_open_chat(&id);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(loads(), before, "nothing read while the merge runs");
        let length = chat::journal_length(&dir).unwrap();
        let merged = chat::merge_journal(&dir, length).unwrap();
        chat::commit_merge(&dir, &merged, length).unwrap();
        runtime.lock().merging.clear();
        loop {
            match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
                StreamEvent::Opened { chat_id, .. } if chat_id == id => break,
                _ => continue,
            }
        }
        assert!(!runtime.with_chat(&id, |chat| chat.turns[0].enabled).unwrap(), "the journaled toggle");
    }
}
