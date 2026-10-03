#![allow(dead_code)]

use std::fs;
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

pub fn offline(runtime: Runtime) -> Runtime {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let remote = runtime.config().providers.into_iter().filter(|provider| provider.address != "127.0.0.1");
    for mut provider in remote {
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        for endpoint in provider.endpoints.iter_mut().filter(|endpoint| endpoint.host.is_some()) {
            endpoint.host = Some(format!("127.0.0.1:{port}"));
        }
        runtime.set_provider(provider);
    }
    runtime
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
