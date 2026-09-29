//! The tasks the main loop runs on every pass.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use log::{error, info};

use crate::context::sweep_chat_context_records;
use crate::report::Chain;

use super::catalog::save_chat;
use super::{Result, Runtime};

/// How often the context-gc task sweeps.
const CONTEXT_GC_INTERVAL: Duration = Duration::from_secs(300);

/// A named task.
pub(super) type Task = (&'static str, fn(&Runtime) -> Result<()>);

/// Every task, in the order each pass runs them.
pub(super) const TASKS: &[Task] = &[
    ("snapshot-chats", snapshot_chats),
    ("context-gc", context_gc),
];

/// Run a task; a failure or a panic is logged at `error` and does not propagate. A lock the
/// panic poisoned is taken by the next holder as it is, see `State::lock`, so unwinding past the
/// runtime is sound.
pub(super) fn run_task(runtime: &Runtime, (name, task): &Task) {
    match panic::catch_unwind(AssertUnwindSafe(|| task(runtime))) {
        Ok(Ok(())) => {}
        Ok(Err(failure)) => error!("Task {name} failed: {}", Chain(&failure)),
        Err(payload) => error!(
            "[ashyo state task {name}] panicked: {}",
            panic_message(&*payload)
        ),
    }
}

/// The text of a panic's payload: the message of a `panic!` with a `&str` or a `String`, else
/// `Box<dyn Any>`, as the standard panic hook prints it.
pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>")
}

/// Save every open chat modified since it was last saved.
fn snapshot_chats(runtime: &Runtime) -> Result<()> {
    let mut shared = runtime.lock();
    let shared = &mut *shared;
    for chat in shared.registered_chats.values_mut() {
        if let Some(modified) = chat.time_modified
            && chat.time_saved.is_none_or(|saved| modified > saved)
        {
            save_chat(&runtime.paths.chats_dir, &mut shared.catalog, chat)?;
        }
    }
    Ok(())
}

/// Every five minutes, from the first pass on, delete the records of messages each open chat no
/// longer holds.
fn context_gc(runtime: &Runtime) -> Result<()> {
    let mut shared = runtime.lock();
    let now = Instant::now();
    if shared
        .context_gc_last_run
        .is_some_and(|last| now - last < CONTEXT_GC_INTERVAL)
    {
        return Ok(());
    }
    shared.context_gc_last_run = Some(now);
    for chat in shared.registered_chats.values() {
        let removed = sweep_chat_context_records(&runtime.store(&chat.id), chat)?;
        info!(
            "Swept the context records of chat {}: removed {removed}",
            chat.id
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Mutex, Once};

    use log::{Level, Log, Metadata, Record};

    use super::*;
    use crate::runtime::Paths;

    /// Every entry logged in this test binary, as `<LEVEL> <message>`.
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

    /// A runtime on a fresh data directory named `name`.
    fn runtime(name: &str) -> Runtime {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("tmp")
            .join("tasks")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        Runtime::prepare(Paths {
            config_file: root.join("config").join("ashyo.json"),
            chats_dir: root.join("chats"),
            shipped_tokenizers_dir: crate::tokenizer::shipped_tokenizers_dir(),
        })
        .unwrap()
    }

    /// Panics while holding the runtime's lock, poisoning it.
    fn panic_holding_lock(runtime: &Runtime) -> Result<()> {
        let _shared = runtime.lock();
        panic!("a task panicked on purpose");
    }

    fn panic_with_string(_: &Runtime) -> Result<()> {
        panic!("{} panicked on purpose", "a formatted task");
    }

    #[test]
    fn a_panicking_task_is_logged_and_the_next_task_still_runs() {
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
    fn a_non_text_payload_is_named_as_the_standard_hook_names_it() {
        assert_eq!(panic_message(&42), "Box<dyn Any>");
    }
}
