#![allow(dead_code)]

use std::cell::RefCell;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ashyo::chat::{Store, Timestamp};
use ashyo::runtime::{CatalogEntry, Runtime};
use ashyo::storage::{Name, Storage};
use serde_json::Value;

use super::http::Routes;
use super::memory::Memory;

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

thread_local! {
    static BACKING: RefCell<Memory> = RefCell::default();
}

pub fn backing() -> Memory {
    BACKING.with_borrow(Memory::clone)
}

pub fn stored() -> (Memory, Store) {
    let memory = Memory::default();
    let store = Store::new(&memory.storage(), "chat.db");
    (memory, store)
}

pub fn store() -> Store {
    stored().1
}

pub fn prepare(memory: &Memory) -> Runtime {
    prepare_on(memory, &Routes::default())
}

pub fn prepare_on(memory: &Memory, network: &Routes) -> Runtime {
    BACKING.set(memory.clone());
    Runtime::prepare(memory.storage(), Arc::new(network.clone())).unwrap()
}

pub fn listed(runtime: &Runtime, id: &str) -> Option<CatalogEntry> {
    runtime.list_chats().into_iter().find(|entry| entry.meta.id == id)
}

pub fn saved(runtime: &Runtime, id: &str) -> String {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    listed(runtime, id).unwrap().name
}

pub fn prepared() -> (Memory, Runtime) {
    let memory = Memory::default();
    let runtime = prepare(&memory);
    (memory, runtime)
}

pub fn runtime() -> Runtime {
    prepared().1
}

pub fn stepping(runtime: Runtime) -> Runtime {
    let start = Timestamp::from_microsecond(1_800_000_000_000_000).unwrap();
    runtime.stepping(start, Duration::from_secs(4))
}

pub fn holding(name: Name, value: &Value) -> Memory {
    let memory = Memory::default();
    memory.write(name, &value.to_string()).unwrap();
    memory
}

pub fn seeded(config: &Value) -> (Memory, Runtime) {
    let memory = holding(Name::Config, config);
    let runtime = prepare(&memory);
    (memory, runtime)
}

pub fn seeded_credentials(credentials: &Value) -> (Memory, Runtime) {
    let memory = holding(Name::Credentials, credentials);
    let runtime = prepare(&memory);
    (memory, runtime)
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
