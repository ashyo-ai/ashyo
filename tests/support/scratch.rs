//! Scratch directories under `target/tmp/<binary>/`, one per name, made fresh by the test naming
//! it; and a runtime's paths laid out under one as on a desktop, the config file at
//! `config/ashyo/ashyo.json` and the chats at `data/ashyo/chats`.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use ashyo::runtime::{Paths, Runtime};

/// The scratch directory `name`, as it is.
fn root(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(env!("CARGO_CRATE_NAME"))
        .join(name)
}

fn layout(root: &Path) -> Paths {
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    }
}

/// The scratch directory `name`, removed with all it held if a run before left it.
pub fn dir(name: &str) -> PathBuf {
    let dir = root(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// A runtime's paths under the fresh scratch directory `name`, none of them existing yet.
pub fn paths(name: &str) -> Paths {
    layout(&dir(name))
}

/// The chats directory of the runtime under the scratch directory `name`, as it is.
pub fn chats_dir(name: &str) -> PathBuf {
    layout(&root(name)).chats_dir
}

/// A runtime prepared under the fresh scratch directory `name`, and its paths.
pub fn prepared(name: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}

/// A runtime prepared under the fresh scratch directory `name`.
pub fn runtime(name: &str) -> Runtime {
    prepared(name).1
}

/// A runtime prepared under the fresh scratch directory `name` from a config file holding
/// `config`, and its paths.
pub fn seeded(name: &str, config: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config).unwrap();
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}
