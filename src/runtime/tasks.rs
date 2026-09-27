//! The tasks the main loop runs on every pass.

use super::catalog::save_chat;
use super::{Result, Runtime};

/// A named task.
pub(super) type Task = (&'static str, fn(&Runtime) -> Result<()>);

/// Every task, in the order each pass runs them.
pub(super) const TASKS: &[Task] = &[("snapshot-chats", snapshot_chats)];

/// Run a task; a failure is logged to stderr and does not propagate.
pub(super) fn run_task(runtime: &Runtime, (name, task): &Task) {
    if let Err(error) = task(runtime) {
        eprintln!("[ashyo state task {name}] {error}");
    }
}

/// Save every open chat modified since it was last saved.
fn snapshot_chats(runtime: &Runtime) -> Result<()> {
    let mut shared = runtime.lock();
    let shared = &mut *shared;
    for bundle in shared.registered_chats.values_mut() {
        if let Some(modified) = bundle.meta.time_modified
            && bundle.meta.time_saved.is_none_or(|saved| modified > saved)
        {
            save_chat(&runtime.paths.chats_dir, &mut shared.catalog, bundle)?;
        }
    }
    Ok(())
}
