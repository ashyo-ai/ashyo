//! Per-name scratch directories under `target/tmp/<binary>/`, fresh for the test naming one.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use ashyo::runtime::{Paths, Runtime};

/// As it is, not made fresh.
fn root(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(env!("CARGO_CRATE_NAME"))
        .join(name)
}

fn layout(root: &Path) -> Paths {
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        credentials_file: root.join("data").join("ashyo").join("auth.json"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    }
}

/// Removed with all it held if a run before left it.
pub fn dir(name: &str) -> PathBuf {
    let dir = root(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// None of them exist yet.
pub fn paths(name: &str) -> Paths {
    layout(&dir(name))
}

/// As it is, not made fresh.
pub fn chats_dir(name: &str) -> PathBuf {
    layout(&root(name)).chats_dir
}

pub fn prepared(name: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}

pub fn runtime(name: &str) -> Runtime {
    prepared(name).1
}

/// The config file holds `config` before the runtime is prepared.
pub fn seeded(name: &str, config: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config).unwrap();
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}
