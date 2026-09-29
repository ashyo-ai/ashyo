//! Per-name scratch directories under `target/tmp/<binary>/`, fresh for the test naming one, and
//! runtimes over them sharing the shipped vocabularies.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use ashyo::runtime::{Paths, Runtime};
use ashyo::tokenizer::{Vocabularies, shipped_tokenizers_dir};

/// As it is, not made fresh.
fn root(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME")).join(name)
}

fn layout(root: &Path) -> Paths {
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        credentials_file: root.join("data").join("ashyo").join("auth.json"),
        shipped_tokenizers_dir: shipped_tokenizers_dir(),
    }
}

/// The shipped vocabularies, each parsed once per binary and shared by every runtime and test.
pub fn vocabularies() -> &'static Arc<Vocabularies> {
    static SHIPPED: LazyLock<Arc<Vocabularies>> =
        LazyLock::new(|| Arc::new(Vocabularies::new(shipped_tokenizers_dir())));
    &SHIPPED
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

/// Over the shared vocabularies.
pub fn prepare(paths: Paths) -> Runtime {
    Runtime::prepare_sharing(paths, Arc::clone(vocabularies())).unwrap()
}

pub fn prepared(name: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    let runtime = prepare(paths.clone());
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
    let runtime = prepare(paths.clone());
    (paths, runtime)
}
