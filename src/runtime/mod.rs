//! The runtime: the state a session holds, prepared once, and the main loop that runs its tasks
//! until stopped.
//!
//! [`Runtime::run`] blocks; to run it in the background, share the runtime with an [`Arc`] and
//! call it from a spawned thread, then call [`Runtime::stop`] from any other.
//!
//! [`Arc`]: std::sync::Arc

mod catalog;
mod error;
mod tasks;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::chat::{self, Chat, Turn};
use crate::config::{self, Config};

pub use catalog::{Catalog, CatalogEntry};
pub use error::{Error, Result};

/// How long the main loop sleeps after each pass over the tasks.
const PASS_INTERVAL: Duration = Duration::from_millis(100);

/// Where the runtime keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The config file; its parent is the config directory.
    pub config_file: PathBuf,
    /// The chats directory; its parent is the data directory.
    pub chats_dir: PathBuf,
}

impl Paths {
    /// The XDG locations: [`config::default_path`] and [`chat::default_chats_dir`].
    pub fn from_env() -> Result<Paths> {
        Ok(Paths {
            config_file: config::default_path()?,
            chats_dir: chat::default_chats_dir()?,
        })
    }
}

/// The parts of the runtime its lock guards.
struct Shared {
    catalog: Catalog,
    /// The chats open in memory, keyed by id.
    registered_chats: HashMap<String, Chat>,
}

/// A prepared runtime.
pub struct Runtime {
    paths: Paths,
    running: AtomicBool,
    config: Config,
    shared: Mutex<Shared>,
}

fn create_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_owned(),
        source,
    })
}

/// Create `path`'s parent directory, if it has one.
fn create_parent(path: &Path) -> Result<()> {
    match path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => create_dir(dir),
        None => Ok(()),
    }
}

/// Clears the running flag when dropped, so a loop that exits by any path, a panic included,
/// leaves nothing running.
struct Teardown<'a>(&'a AtomicBool);

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Runtime {
    /// Create the config, data, and chats directories, load the config, and catalog every chat.
    /// The returned runtime is running, though no loop runs until [`Runtime::run`] is called.
    pub fn prepare(paths: Paths) -> Result<Runtime> {
        create_parent(&paths.config_file)?;
        create_parent(&paths.chats_dir)?;
        create_dir(&paths.chats_dir)?;
        let config = Config::load(&paths.config_file)?;
        let mut catalog = Catalog::new();
        catalog::catalog_chats(&paths.chats_dir, &mut catalog)?;
        Ok(Runtime {
            paths,
            running: AtomicBool::new(true),
            config,
            shared: Mutex::new(Shared {
                catalog,
                registered_chats: HashMap::new(),
            }),
        })
    }

    /// Run every task in turn, then sleep 100 ms, until stopped. A failing task is logged to
    /// stderr and the loop continues. On exit the runtime is no longer running.
    pub fn run(&self) {
        let _teardown = Teardown(&self.running);
        while self.running.load(Ordering::SeqCst) {
            for task in tasks::TASKS {
                tasks::run_task(self, task);
            }
            thread::sleep(PASS_INTERVAL);
        }
    }

    /// Stop the loop, which exits at its next check. Returns whether the runtime was running.
    pub fn stop(&self) -> bool {
        self.running.swap(false, Ordering::SeqCst)
    }

    /// The loaded config.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A copy of the chat catalog.
    pub fn catalog(&self) -> Catalog {
        self.lock().catalog.clone()
    }

    /// Create an unsaved chat named `name`, register it as open, and return its fresh id.
    pub fn create_chat(&self, name: Option<String>) -> String {
        let chat = Chat::new(name);
        let id = chat.id.clone();
        self.lock().registered_chats.insert(id.clone(), chat);
        id
    }

    /// A copy of the open chat with `id`, opening it first if it is not open: its bundle is
    /// loaded and normalized against the config, re-cataloged, and registered.
    pub fn open_chat(&self, id: &str) -> Result<Chat> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        if let Some(chat) = shared.registered_chats.get(id) {
            return Ok(chat.clone());
        }
        let chats_dir = &self.paths.chats_dir;
        let chat = match Chat::load(&chats_dir.join(id), &self.config) {
            Err(chat::Error::NotAChat { .. }) => return Err(Error::ChatNotFound),
            result => result?,
        };
        catalog::catalog_chat(chats_dir, &mut shared.catalog, id)?;
        shared.registered_chats.insert(id.to_owned(), chat.clone());
        Ok(chat)
    }

    /// Save the open chat with `id` and unregister it. A chat that is not open is left alone.
    pub fn close_chat(&self, id: &str) -> Result<()> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        if let Some(chat) = shared.registered_chats.get_mut(id) {
            catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, chat)?;
            shared.registered_chats.remove(id);
        }
        Ok(())
    }

    /// Unregister the chat with `id`, drop its catalog entry, and delete its bundle directory.
    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let dir = self.paths.chats_dir.join(id);
        if !dir.is_dir() {
            return Err(Error::ChatNotFound);
        }
        let mut shared = self.lock();
        shared.registered_chats.remove(id);
        shared.catalog.remove(id);
        fs::remove_dir_all(&dir).map_err(|source| Error::Io { path: dir, source })
    }

    /// Run `f` on the open chat with `id`, leaving it for the snapshot task to save.
    pub fn with_chat<R>(&self, id: &str, f: impl FnOnce(&mut Chat) -> R) -> Result<R> {
        let mut shared = self.lock();
        let chat = shared
            .registered_chats
            .get_mut(id)
            .ok_or(Error::ChatNotLoaded)?;
        Ok(f(chat))
    }

    /// Run `change` on the open chat with `id`, then save it if `save` accepts the result.
    fn change_chat<R>(
        &self,
        id: &str,
        change: impl FnOnce(&mut Chat) -> chat::Result<R>,
        save: impl FnOnce(&R) -> bool,
    ) -> Result<R> {
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = shared
            .registered_chats
            .get_mut(id)
            .ok_or(Error::ChatNotLoaded)?;
        let result = change(chat)?;
        if save(&result) {
            catalog::save_chat(&self.paths.chats_dir, &mut shared.catalog, chat)?;
        }
        Ok(result)
    }

    /// [`Chat::unregister_turn`] on the open chat with `chat_id`, then save it.
    pub fn unregister_turn(&self, chat_id: &str, turn_id: &str) -> Result<Turn> {
        self.change_chat(chat_id, |chat| chat.unregister_turn(turn_id), |_| true)
    }

    /// [`Chat::unregister_turns`] on the open chat with `chat_id`, then save it if any turn was
    /// removed.
    pub fn unregister_turns(&self, chat_id: &str, turn_ids: &[&str]) -> Result<Vec<String>> {
        self.change_chat(
            chat_id,
            |chat| Ok(chat.unregister_turns(turn_ids)),
            |deleted| !deleted.is_empty(),
        )
    }

    /// [`Chat::move_turn`] on the open chat with `chat_id`, then save it.
    pub fn move_turn(&self, chat_id: &str, turn_id: &str, index: usize) -> Result<()> {
        self.change_chat(chat_id, |chat| chat.move_turn(turn_id, index), |_| true)
    }

    /// [`Chat::delete_message`] on the open chat with `chat_id`, then save it.
    pub fn delete_message(&self, chat_id: &str, message_id: &str) -> Result<bool> {
        self.change_chat(chat_id, |chat| chat.delete_message(message_id), |_| true)
    }

    /// [`Chat::rename`] on the open chat with `chat_id`, then save it.
    pub fn rename_chat(&self, chat_id: &str, name: &str) -> Result<()> {
        self.change_chat(chat_id, |chat| chat.rename(name), |_| true)
    }

    /// The lock over the shared parts. A task that panicked while holding it left nothing half
    /// done that a later holder must avoid, so poisoning is ignored.
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
