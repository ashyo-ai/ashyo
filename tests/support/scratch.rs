#![allow(dead_code)]

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::PermissionsExt;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ashyo::chat::{Store, Timestamp};
use ashyo::runtime::{CatalogEntry, Paths, Runtime};
use ashyo::tokenizer::{Vocabularies, shipped_tokenizers_dir};
use serde_json::Value;

use super::http::Routes;
use super::port;

const TMPDIR: &str = match option_env!("CARGO_TARGET_TMPDIR") {
    Some(dir) => dir,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"),
};

pub fn tmpdir() -> PathBuf {
    let mut checkout = DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut checkout);
    PathBuf::from(TMPDIR).join(format!("{:08x}", checkout.finish() >> 32))
}

#[track_caller]
fn root(name: &str) -> PathBuf {
    let file = Path::new(Location::caller().file()).file_stem().unwrap();
    tmpdir().join(file).join(name)
}

pub fn layout(root: &Path) -> Paths {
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
pub fn made(name: &str) -> PathBuf {
    let dir = dir(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[track_caller]
pub fn store(name: &str) -> Store {
    Store::new(made(name).join("chat.db"))
}

#[track_caller]
pub fn paths(name: &str) -> Paths {
    layout(&dir(name))
}

pub fn prepare(paths: Paths) -> Runtime {
    prepare_on(paths, &Routes::default())
}

pub fn prepare_on(paths: Paths, network: &Routes) -> Runtime {
    port::offline(Runtime::prepare_sharing(paths, Arc::clone(vocabularies()), Arc::new(network.clone())).unwrap())
}

pub fn listed(runtime: &Runtime, id: &str) -> Option<CatalogEntry> {
    runtime.list_chats().into_iter().find(|entry| entry.meta.id == id)
}

pub fn aside(path: &Path) -> PathBuf {
    path.with_extension("db.aside")
}

pub fn writable(path: &Path, writable: bool) {
    let moved = |from: &Path, to: &Path| {
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", from.display()));
            if from.exists() {
                fs::rename(&from, format!("{}{suffix}", to.display())).unwrap();
            }
        }
    };
    if writable {
        fs::remove_dir(path).unwrap();
        moved(&aside(path), path);
    } else {
        moved(path, &aside(path));
        fs::create_dir(path).unwrap();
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
pub fn stepping(name: &str) -> Runtime {
    let start = Timestamp::from_microsecond(1_800_000_000_000_000).unwrap();
    runtime(name).stepping(start, Duration::from_secs(1))
}

pub fn write_json(file: &Path, value: &Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
}

#[track_caller]
pub fn seeded(name: &str, config: &Value) -> (Paths, Runtime) {
    let paths = paths(name);
    write_json(&paths.config_file, config);
    let runtime = prepare(paths.clone());
    (paths, runtime)
}

#[track_caller]
pub fn seeded_credentials(name: &str, credentials: &Value) -> (Paths, Runtime) {
    let paths = paths(name);
    write_json(&paths.credentials_file, credentials);
    fs::set_permissions(&paths.credentials_file, fs::Permissions::from_mode(0o600)).unwrap();
    let runtime = prepare(paths.clone());
    (paths, runtime)
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push(path);
        }
    }
    found
}
