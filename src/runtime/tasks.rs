use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use log::error;

use super::Runtime;

const CONTEXT_GC_INTERVAL: Duration = Duration::from_secs(300);

pub(super) type Task = (&'static str, fn(&Runtime, Instant));

pub(super) const TASKS: &[Task] = &[("write-chats", Runtime::write_due), ("context-gc", context_gc)];

pub(super) fn run_task(runtime: &Runtime, (name, task): &Task, now: Instant) {
    if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| task(runtime, now))) {
        error!("[ashyo state task {name}] panicked: {}", panic_message(&*payload));
    }
}

pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>")
}

fn context_gc(runtime: &Runtime, now: Instant) {
    {
        let mut shared = runtime.lock();
        if shared.context_gc_last_run.is_some_and(|last| now - last < CONTEXT_GC_INTERVAL) {
            return;
        }
        shared.context_gc_last_run = Some(now);
    }
    runtime.sweep_open_chats();
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use serde_json::json;

    use super::*;
    use crate::chat::{Bundle, Chat, TreeViewKind, Turn};
    use crate::config::Kind;
    use crate::runtime::Direction;
    use crate::runtime::writer::WRITE_INTERVAL;
    use crate::settings_patch;
    use crate::support::bundle::{contents, generated, turn, uuid};
    use crate::support::logs;
    use crate::support::scratch::runtime;
    use crate::support::staging::{populate, sql};

    fn panic_holding_lock(runtime: &Runtime, _: Instant) {
        let _shared = runtime.lock();
        panic!("a task panicked on purpose");
    }

    fn panic_with_string(_: &Runtime, _: Instant) {
        panic!("{} panicked on purpose", "a formatted task");
    }

    #[test]
    fn a_panicking_task_is_logged_and_the_next_still_runs() {
        let mark = logs::mark();
        let runtime = runtime();
        let now = runtime.source.instant();
        run_task(&runtime, &("panic-holding-lock", panic_holding_lock), now);
        run_task(&runtime, &("panic-with-string", panic_with_string), now);
        run_task(&runtime, &("context-gc", context_gc), now);
        assert!(runtime.lock().context_gc_last_run.is_some());
        let panics: Vec<_> = logs::messages_since(mark).into_iter().filter(|e| e.contains("panicked")).collect();
        assert_eq!(
            panics,
            [
                "ERROR [ashyo state task panic-holding-lock] panicked: a task panicked on purpose",
                "ERROR [ashyo state task panic-with-string] panicked: a formatted task panicked \
                 on purpose",
            ]
        );
    }

    fn add_turn(runtime: &Runtime, chat_id: &str, name: &str, messages: &[&str], parent: Option<&str>) {
        let made = turn(name, messages.iter().map(|message| generated(message, 0.0, 0.0)).collect(), 0);
        populate(runtime, chat_id, |chat| match parent {
            Some(parent) => chat.register_reply(Turn { parent: Some(uuid(parent)), ..made }),
            None => chat.register_turn(made),
        });
    }

    fn saved(runtime: &Runtime, chat_id: &str) -> Bundle {
        runtime.store(&runtime.catalog_entry(chat_id).unwrap().name).open().unwrap()
    }

    fn reloads(runtime: &Runtime, chat_id: &str) {
        let failed = runtime.flush();
        let chat = runtime.with_chat(chat_id, |chat| chat.clone()).unwrap();
        assert_eq!((failed, chat.unsaved(), saved(runtime, chat_id)), (Vec::new(), false, contents(&chat)));
    }

    fn tea() -> (Runtime, String) {
        let runtime = runtime();
        let greetings = json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
        runtime.save_library_object(Kind::Character, None, "Nyx", greetings.as_object().unwrap()).unwrap();
        let chat_id = runtime.create_chat(false);
        runtime.rename_chat(&chat_id, "Tea").unwrap();
        add_turn(&runtime, &chat_id, "a", &["a1"], None);
        add_turn(&runtime, &chat_id, "b", &["b1"], None);
        (runtime, chat_id)
    }

    fn modified(runtime: &Runtime, chat_id: &str) -> Option<crate::chat::Timestamp> {
        runtime.with_chat(chat_id, |chat| chat.time_modified).unwrap()
    }

    #[test]
    fn new_turns_reload_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn hiding_a_turn_saves_the_toggled_turn_alone() {
        let (runtime, chat_id) = tea();
        runtime.flush();
        let name = runtime.catalog_entry(&chat_id).unwrap().name;
        let b = uuid("b");
        sql(
            &*runtime.storage,
            &name,
            "UPDATE turn SET label = ?1 WHERE id = ?2",
            params!["untouched", &b.as_bytes()[..]],
        );
        runtime.set_turns_hidden(&chat_id, &[uuid("a")], true).unwrap();
        runtime.flush();
        let turns = saved(&runtime, &chat_id).turns;
        let turn = |name: &str| turns.iter().find(|turn| turn.id == uuid(name)).unwrap();
        assert_eq!((turn("a").hidden, turn("b").label.as_deref()), (true, Some("untouched")));
    }

    #[test]
    fn a_hidden_and_an_unhidden_turn_reload_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        runtime.set_turns_hidden(&chat_id, &[uuid("a")], true).unwrap();
        reloads(&runtime, &chat_id);
        runtime.set_turns_hidden(&chat_id, &[uuid("a")], false).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn an_edit_an_alternate_and_a_swipe_reload_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        runtime.edit_message(&chat_id, uuid("a"), uuid("a1"), "Edited.").unwrap();
        reloads(&runtime, &chat_id);
        let alternate = |chat: &mut Chat| chat.append_message(uuid("b"), generated("b2", 0.0, 0.0)).unwrap();
        runtime.with_chat(&chat_id, alternate).unwrap();
        reloads(&runtime, &chat_id);
        runtime.swipe_turn(&chat_id, uuid("b"), Direction::Left).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_token_stamp_modifies_nothing_and_reloads_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        let before = modified(&runtime, &chat_id);
        let stamp = std::collections::HashMap::from([((uuid("a"), uuid("a1")), (3, crate::chat::hash("a1 says hi")))]);
        let stamped = runtime.with_chat(&chat_id, |chat| chat.stamp_content_tokens(&stamp)).unwrap();
        assert_eq!((stamped, modified(&runtime, &chat_id)), (true, before));
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_draft_modifies_nothing_and_reloads_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        let before = modified(&runtime, &chat_id);
        runtime.with_chat(&chat_id, |chat| chat.set_draft("Half a thought.")).unwrap();
        assert_eq!(modified(&runtime, &chat_id), before);
        reloads(&runtime, &chat_id);
        runtime.with_chat(&chat_id, |chat| chat.set_draft("")).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_kept_input_reloads_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        runtime.with_chat(&chat_id, |chat| chat.keep_input("/inspect", 1)).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_switched_leaf_and_tree_view_reload_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        add_turn(&runtime, &chat_id, "c", &["c1"], None);
        add_turn(&runtime, &chat_id, "x", &["x1"], Some("b"));
        runtime.switch_leaf(&chat_id, Some(&crate::chat::Spot::owned(uuid("x")))).unwrap();
        runtime.set_tree_view(&chat_id, TreeViewKind::ActiveBranch).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_settings_change_and_a_restarts_greetings_reload_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        runtime.update_chat_settings(&chat_id, &settings_patch!(character: Some("Nyx".to_owned()))).unwrap();
        reloads(&runtime, &chat_id);
        runtime.restart_chat(&chat_id).unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_learned_context_size_reloads_as_the_chat_stands() {
        let (runtime, chat_id) = tea();
        let config = runtime.config();
        let size = |chat: &mut Chat| chat.set_setting(&config, Kind::Connection, "context_size", &json!(4096));
        runtime.with_chat(&chat_id, size).unwrap().unwrap();
        reloads(&runtime, &chat_id);
    }

    #[test]
    fn a_fork_reloads_as_it_stands() {
        let (runtime, chat_id) = tea();
        let fork = runtime.fork_chat(&chat_id, &crate::chat::Spot::owned(uuid("b"))).unwrap();
        reloads(&runtime, &fork);
    }

    #[test]
    fn the_writer_commits_on_a_fixed_clock() {
        let runtime = runtime();
        let chat_id = runtime.create_chat(false);
        let tick = runtime.lock().next_write;
        runtime.rename_chat(&chat_id, "Tea").unwrap();
        assert_eq!(runtime.lock().next_write, tick, "a change does not restart the clock");
        runtime.write_due(tick.checked_sub(Duration::from_nanos(1)).unwrap());
        assert!(runtime.catalog_entry(&chat_id).is_none(), "nothing before the tick");
        runtime.write_due(tick + WRITE_INTERVAL * 2);
        assert_eq!(runtime.lock().next_write, tick + WRITE_INTERVAL * 3, "the clock steps on in whole ticks");
        assert_eq!(saved(&runtime, &chat_id).meta.name.as_deref(), Some("Tea"), "written on the tick");
    }

    #[test]
    fn an_open_waits_for_the_closed_chats_pending_write() {
        let runtime = runtime();
        let chat_id = runtime.create_chat(false);
        add_turn(&runtime, &chat_id, "a", &["a1"], None);
        runtime.flush();
        runtime.set_turns_hidden(&chat_id, &[uuid("a")], true).unwrap();
        assert!(runtime.close_chat(&chat_id).unwrap(), "a close leaves the toggle to the writer");
        assert_eq!(runtime.saving(), std::slice::from_ref(&chat_id));
        runtime.spawn_worker("flush", Runtime::flush, |_, _| {});
        assert!(runtime.open_chat(&chat_id).unwrap().turns[0].hidden, "the pending toggle");
    }
}
