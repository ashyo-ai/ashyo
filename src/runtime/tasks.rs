//! The tasks the main loop runs on every pass.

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

/// Run a task; a failure is logged at `error` and does not propagate.
pub(super) fn run_task(runtime: &Runtime, (name, task): &Task) {
    if let Err(failure) = task(runtime) {
        error!("Task {name} failed: {}", Chain(&failure));
    }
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
