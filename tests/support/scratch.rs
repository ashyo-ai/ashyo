#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use ashyo::runtime::{CatalogEntry, Paths, Runtime};
use ashyo::tokenizer::{Vocabularies, shipped_tokenizers_dir};

#[track_caller]
fn root(name: &str) -> PathBuf {
    let file = Path::new(Location::caller().file()).file_stem().unwrap();
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(file).join(name)
}

fn layout(root: &Path) -> Paths {
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        credentials_file: root.join("data").join("ashyo").join("auth.json"),
        shipped_tokenizers_dir: shipped_tokenizers_dir(),
    }
}

pub fn vocabularies() -> &'static Arc<Vocabularies> {
    static SHIPPED: LazyLock<Arc<Vocabularies>> =
        LazyLock::new(|| Arc::new(Vocabularies::new(shipped_tokenizers_dir())));
    &SHIPPED
}

#[track_caller]
pub fn dir(name: &str) -> PathBuf {
    let dir = root(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[track_caller]
pub fn paths(name: &str) -> Paths {
    layout(&dir(name))
}

#[track_caller]
pub fn chats_dir(name: &str) -> PathBuf {
    layout(&root(name)).chats_dir
}

pub fn prepare(paths: Paths) -> Runtime {
    Runtime::prepare_sharing(paths, Arc::clone(vocabularies())).unwrap()
}

pub fn listed(runtime: &Runtime, id: &str) -> Option<CatalogEntry> {
    runtime.list_chats().into_iter().find(|entry| entry.meta.id == id)
}

pub fn writable(path: &Path, writable: bool) {
    let mode = if writable { 0o644 } else { 0o444 };
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", path.display()));
        if file.exists() {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        }
    }
}

pub fn saved(runtime: &Runtime, id: &str) -> PathBuf {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    listed(runtime, id).unwrap().path
}

#[track_caller]
pub fn prepared(name: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    let runtime = prepare(paths.clone());
    (paths, runtime)
}

#[track_caller]
pub fn runtime(name: &str) -> Runtime {
    prepared(name).1
}

#[track_caller]
pub fn seeded(name: &str, config: &str) -> (Paths, Runtime) {
    let paths = paths(name);
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config).unwrap();
    let runtime = prepare(paths.clone());
    (paths, runtime)
}
