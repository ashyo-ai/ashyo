use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use log::error;

use crate::report::Chain;

use super::{Result, Runtime};

const CONTEXT_GC_INTERVAL: Duration = Duration::from_secs(300);

pub(super) type Task = (&'static str, fn(&Runtime) -> Result<()>);

pub(super) const TASKS: &[Task] = &[("write-chats", write_chats), ("context-gc", context_gc)];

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

fn write_chats(runtime: &Runtime) -> Result<()> {
    runtime.write_due();
    Ok(())
}

fn context_gc(runtime: &Runtime) -> Result<()> {
    let now = Instant::now();
    {
        let mut shared = runtime.lock();
        if shared.context_gc_last_run.is_some_and(|last| now - last < CONTEXT_GC_INTERVAL) {
            return Ok(());
        }
        shared.context_gc_last_run = Some(now);
    }
    runtime.sweep_open_chats();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, Once};
    use std::thread;

    use log::{Level, Log, Metadata, Record};
    use rusqlite::params;
    use serde_json::json;

    use super::*;
    use crate::chat::{self, Bundle, Chat, HumanMessage, Message, ModelMessage, TreeViewKind, Turn};
    use crate::config::{Config, Kind};
    use crate::context::hash_context_content;
    use crate::runtime::writer::WRITE_INTERVAL;
    use crate::runtime::{Direction, StreamEvent, test_runtime};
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

    fn id(name: &str) -> String {
        let mut bytes = [0; 16];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        uuid::Uuid::from_bytes(bytes).to_string()
    }

    fn add_turn(runtime: &Runtime, chat_id: &str, turn: &str, messages: &[&str], parent: Option<&str>) {
        runtime
            .with_chat(chat_id, |chat| {
                let messages = messages.iter().map(|message| {
                    let mut model = ModelMessage::new(chat, &Config::default());
                    model.id = id(message);
                    Message::Model(model)
                });
                let mut made =
                    Turn::new(Message::Human(HumanMessage::new(chat, &Config::default(), "Hello.".to_owned())));
                made.id = id(turn);
                made.alternates = messages.collect();
                match parent {
                    Some(parent) => chat.register_reply(Turn { parent: Some(id(parent)), ..made }),
                    None => chat.register_turn(made),
                }
            })
            .unwrap();
    }

    fn saved(runtime: &Runtime, chat_id: &str) -> Bundle {
        Bundle::open(&runtime.catalog_entry(chat_id).unwrap().path).unwrap()
    }

    #[test]
    fn every_saved_change_reloads_as_the_chat_stands() {
        let runtime = runtime("writes");
        let greetings = json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
        runtime.save_library_object(Kind::Character, None, "Nyx", greetings.as_object().unwrap()).unwrap();
        let chat_id = runtime.create_chat(None);
        runtime.rename_chat(&chat_id, "Tea").unwrap();
        let check = |what: &str| {
            assert!(runtime.flush().is_empty(), "{what}");
            let chat = runtime.with_chat(&chat_id, |chat| chat.clone()).unwrap();
            assert!(!chat.unsaved(), "{what}");
            assert_eq!(saved(&runtime, &chat_id), chat.to_bundle(), "{what}");
        };
        add_turn(&runtime, &chat_id, "a", &["a1"], None);
        check("a new turn");
        add_turn(&runtime, &chat_id, "b", &["b1"], None);
        check("a new reply");
        let grow = |chat: &mut Chat| chat.find_message_mut(&id("b1")).unwrap().edit("Once upon".to_owned());
        runtime.with_chat(&chat_id, grow).unwrap();
        check("a streamed reply growing");
        let path = runtime.catalog_entry(&chat_id).unwrap().path;
        let label = |label: Option<&str>| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            let turn = uuid::Uuid::parse_str(&id("b")).unwrap();
            connection
                .execute("UPDATE turn SET label = ?1 WHERE id = ?2", params![label, &turn.as_bytes()[..]])
                .unwrap();
        };
        label(Some("untouched"));
        runtime.toggle_turn(&chat_id, &id("a")).unwrap();
        runtime.flush();
        let turns = saved(&runtime, &chat_id).turns;
        let turn = |name: &str| turns.iter().find(|turn| turn.id == id(name)).unwrap();
        assert!(!turn("a").enabled && turn("b").label.as_deref() == Some("untouched"), "the toggled turn alone");
        label(None);
        check("a disabled turn");
        runtime.toggle_turn(&chat_id, &id("a")).unwrap();
        check("an enabled turn");
        runtime.edit_message(&chat_id, &id("a1"), "Edited.").unwrap();
        check("an edit");
        runtime.edit_reasoning(&chat_id, &id("b1"), "Hmm.").unwrap();
        check("an edited reasoning");
        let alternate = |chat: &mut Chat| {
            let mut model = ModelMessage::new(chat, &Config::default());
            model.id = id("b2");
            chat.append_message(&id("b"), Message::Model(model)).unwrap();
        };
        runtime.with_chat(&chat_id, alternate).unwrap();
        check("a new alternate");
        runtime.swipe_turn(&chat_id, &id("b"), Direction::Left).unwrap();
        check("a swipe");
        runtime.delete_message(&chat_id, &id("b2")).unwrap();
        check("a deleted alternate");
        runtime.label_turn(&chat_id, &id("a"), "start").unwrap();
        check("a label");
        runtime.clear_label(&chat_id, &id("a")).unwrap();
        check("a cleared label");
        let modified = runtime.with_chat(&chat_id, |chat| chat.time_modified).unwrap();
        assert!(runtime.stamp_content_tokens(&chat_id, &id("a1"), 3, hash_context_content("Edited.")));
        assert_eq!(
            runtime.with_chat(&chat_id, |chat| chat.time_modified).unwrap(),
            modified,
            "a stamp modifies nothing"
        );
        check("a token stamp");
        add_turn(&runtime, &chat_id, "c", &["c1"], None);
        add_turn(&runtime, &chat_id, "d", &["d1"], None);
        runtime.move_turn(&chat_id, &id("d"), 1).unwrap();
        check("an unbranched move");
        add_turn(&runtime, &chat_id, "x", &["x1"], Some("d"));
        runtime.move_turn(&chat_id, &id("b"), 1).unwrap();
        check("a branched move");
        runtime.switch_leaf(&chat_id, Some(&id("x"))).unwrap();
        runtime.set_tree_view(&chat_id, TreeViewKind::ActiveBranch).unwrap();
        check("a switched leaf and tree view");
        runtime.unregister_turn(&chat_id, &id("d")).unwrap();
        check("a deleted turn others hang from");
        runtime.unregister_turns(&chat_id, &[&id("x"), &id("a")]).unwrap();
        check("deleted turns");
        runtime.update_chat_settings(&chat_id, &settings_patch!(character: Some("Nyx".to_owned()))).unwrap();
        check("a settings change");
        runtime.restart_chat(&chat_id).unwrap();
        check("a restart's greetings");
        let config = runtime.config();
        let size = |chat: &mut Chat| chat.set_setting(&config, Kind::Connection, "context_size", &json!(4096));
        runtime.with_chat(&chat_id, size).unwrap().unwrap();
        check("a learned context size");
        let leaf = runtime.with_chat(&chat_id, |chat| chat.leaf().unwrap().to_owned()).unwrap();
        let fork = runtime.fork_chat(&chat_id, &leaf).unwrap();
        runtime.flush();
        let forked = runtime.with_chat(&fork, |chat| chat.to_bundle()).unwrap();
        assert_eq!(saved(&runtime, &fork), forked, "a fork");
    }

    #[test]
    fn a_one_turn_change_saves_without_reading_every_turn() {
        let read = |count: usize| {
            let runtime = runtime(&format!("write-reads-{count}"));
            let chat_id = runtime.create_chat(None);
            for n in 0..count {
                add_turn(&runtime, &chat_id, &format!("t{n}"), &[&format!("m{n}")], None);
            }
            runtime.flush();
            let before = chat::READ_TURNS.with(std::cell::Cell::get);
            runtime.toggle_turn(&chat_id, &id(&format!("t{}", count - 1))).unwrap();
            runtime.flush();
            chat::READ_TURNS.with(std::cell::Cell::get) - before
        };
        assert_eq!(read(20), read(200), "the save of a toggle reads as many turns in a short chat as in a long one");
    }

    #[test]
    fn the_writer_commits_on_a_fixed_clock() {
        let runtime = runtime("writer-clock");
        let chat_id = runtime.create_chat(None);
        let tick = runtime.lock().next_write;
        runtime.rename_chat(&chat_id, "Tea").unwrap();
        assert_eq!(runtime.lock().next_write, tick, "a change does not restart the clock");
        write_chats(&runtime).unwrap();
        assert!(runtime.catalog_entry(&chat_id).is_none(), "nothing before the tick");
        runtime.lock().next_write = Instant::now() - WRITE_INTERVAL * 2;
        write_chats(&runtime).unwrap();
        let next = runtime.lock().next_write;
        assert!(next > Instant::now() && next <= Instant::now() + WRITE_INTERVAL, "the clock steps on in whole ticks");
        assert_eq!(saved(&runtime, &chat_id).meta.name.as_deref(), Some("Tea"), "written on the tick");
    }

    #[test]
    fn an_open_waits_for_the_closed_chats_pending_write() {
        let runtime = runtime("pending-open");
        let events = runtime.stream_events();
        let chat_id = runtime.create_chat(None);
        add_turn(&runtime, &chat_id, "a", &["a1"], None);
        runtime.flush();
        runtime.toggle_turn(&chat_id, &id("a")).unwrap();
        assert!(runtime.close_chat(&chat_id).unwrap(), "a close leaves the toggle to the writer");
        assert_eq!(runtime.saving(), std::slice::from_ref(&chat_id));
        let loads = || chat::LOADS.load(std::sync::atomic::Ordering::SeqCst);
        let before = loads();
        runtime.start_open_chat(&chat_id, 24);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(loads(), before, "nothing read while the write is pending");
        runtime.flush();
        assert!(runtime.saving().is_empty());
        loop {
            match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
                StreamEvent::Opened { chat_id: opened, .. } if opened == chat_id => break,
                _ => continue,
            }
        }
        assert!(!runtime.with_chat(&chat_id, |chat| chat.turns[0].enabled).unwrap(), "the pending toggle");
    }
}
