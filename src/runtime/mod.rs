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

use crate::chat::{self, Bundle};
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
    /// The chats open in memory, keyed by id. Ashyo has no chat domain object yet, so an open
    /// chat is its bundle for now.
    registered_chats: HashMap<String, Bundle>,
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

    /// Register `bundle` as an open chat, keyed by its id, replacing any chat open under that id.
    pub fn register_chat(&self, bundle: Bundle) {
        self.lock()
            .registered_chats
            .insert(bundle.meta.id.clone(), bundle);
    }

    /// The lock over the shared parts. A task that panicked while holding it left nothing half
    /// done that a later holder must avoid, so poisoning is ignored.
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
