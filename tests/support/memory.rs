#![allow(dead_code)]

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use ashyo::chat::{Fault, Store};
use ashyo::storage::{Build, FileError, Name, Stamp, Storage};
use rusqlite::{Connection, OpenFlags, ffi};

static CREATED: AtomicU64 = AtomicU64::new(0);

struct Database {
    uri: String,
    anchor: Mutex<Connection>,
}

type Hook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct Held {
    files: HashMap<String, String>,
    databases: HashMap<String, Arc<Database>>,
    changes: HashMap<String, u64>,
    reads: HashMap<String, u64>,
    faults: HashMap<String, String>,
    connecting: Option<Hook>,
}

#[derive(Clone, Default)]
pub struct Memory {
    held: Arc<Mutex<Held>>,
}

fn key(name: Name) -> String {
    match name {
        Name::Config => "ashyo.json".to_owned(),
        Name::Credentials => "auth.json".to_owned(),
        Name::Chats => "chats".to_owned(),
        Name::Chat(name) => name.to_owned(),
    }
}

fn open(uri: &str) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(uri, flags)
}

fn stamped(change: u64, version: u32, size: u64) -> Stamp {
    Stamp { size, modified: Some(SystemTime::UNIX_EPOCH + Duration::new(change, version)), mode: 0 }
}

fn sqlite(code: i32, message: Option<String>) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(code), message)
}

impl Held {
    fn change(&mut self, key: &str) {
        *self.changes.entry(key.to_owned()).or_default() += 1;
    }

    fn fault(&self, name: Name) -> Option<String> {
        let chats = || matches!(name, Name::Chat(_)).then(|| self.faults.get(&key(Name::Chats)).cloned()).flatten();
        self.faults.get(&key(name)).cloned().or_else(chats)
    }

    fn refuse(&self, name: Name) -> Result<(), FileError> {
        match self.fault(name) {
            Some(fault) => Err(FileError { path: PathBuf::from(key(name)), source: io::Error::other(fault) }),
            None => Ok(()),
        }
    }
}

impl Memory {
    pub fn storage(&self) -> Arc<dyn Storage> {
        Arc::new(self.clone())
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn fail(&self, name: Name, fault: Option<&str>) {
        let mut held = self.held();
        let key = key(name);
        match fault {
            Some(fault) => held.faults.insert(key.clone(), fault.to_owned()),
            None => held.faults.remove(&key),
        };
        held.change(&key);
    }

    pub fn on_connect(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        self.held().connecting = Some(Arc::new(hook));
    }

    pub fn store(&self, chat: &str) -> Store {
        Store::new(&self.storage(), chat)
    }

    pub fn connection(&self, chat: &str) -> Connection {
        self.connect(Name::Chat(chat)).unwrap()
    }

    pub fn file(&self, name: Name) -> Option<String> {
        self.held().files.get(&key(name)).cloned()
    }

    pub fn reads(&self, name: Name) -> u64 {
        self.held().reads.get(&key(name)).copied().unwrap_or_default()
    }

    pub fn rename(&self, from: &str, to: &str) {
        let mut held = self.held();
        let database = held.databases.remove(from).unwrap();
        held.databases.insert(to.to_owned(), database);
        held.change(to);
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.held().databases.keys().cloned().collect();
        names.sort_unstable();
        names
    }
}

impl Storage for Memory {
    fn lock(&self) -> Result<(), FileError> {
        Ok(())
    }

    fn place(&self, name: Name) -> PathBuf {
        PathBuf::from(key(name))
    }

    fn exists(&self, name: Name) -> bool {
        let (held, key) = (self.held(), key(name));
        held.files.contains_key(&key) || held.databases.contains_key(&key)
    }

    fn stamp(&self, name: Name) -> Stamp {
        let (held, key) = (self.held(), key(name));
        let change = held.changes.get(&key).copied().unwrap_or_default();
        if let Some(text) = held.files.get(&key) {
            return stamped(change, 0, text.len() as u64);
        }
        let Some(database) = held.databases.get(&key).cloned() else {
            return if change == 0 { Stamp::default() } else { stamped(change, 0, 0) };
        };
        drop(held);
        let anchor = database.anchor.lock().unwrap_or_else(PoisonError::into_inner);
        let version = anchor.pragma_query_value(None, "data_version", |row| row.get(0)).unwrap();
        let sql = "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()";
        stamped(change, version, anchor.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap().unsigned_abs())
    }

    fn chats(&self) -> Result<Vec<(String, Stamp)>, FileError> {
        self.held().refuse(Name::Chats)?;
        Ok(self.names().into_iter().map(|name| (name.clone(), self.stamp(Name::Chat(&name)))).collect())
    }

    fn read(&self, name: Name) -> Result<Option<String>, FileError> {
        let mut held = self.held();
        *held.reads.entry(key(name)).or_default() += 1;
        held.refuse(name)?;
        Ok(held.files.get(&key(name)).cloned())
    }

    fn write(&self, name: Name, text: &str) -> Result<(), FileError> {
        let mut held = self.held();
        held.refuse(name)?;
        held.files.insert(key(name), text.to_owned());
        held.change(&key(name));
        Ok(())
    }

    fn connect(&self, name: Name) -> rusqlite::Result<Connection> {
        let held = self.held();
        if let Some(fault) = held.fault(name) {
            return Err(sqlite(ffi::SQLITE_IOERR, Some(fault)));
        }
        let database = held.databases.get(&key(name)).cloned().ok_or_else(|| sqlite(ffi::SQLITE_CANTOPEN, None))?;
        let hook = held.connecting.clone();
        drop(held);
        if let (Some(hook), Name::Chat(chat)) = (hook, name) {
            hook(chat);
        }
        let connection = open(&database.uri)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        Ok(connection)
    }

    fn publish(&self, name: Name, build: Build) -> Result<(), Fault> {
        self.held().refuse(name).map_err(|error| Fault::Io(error.source))?;
        let uri = format!("file:/ashyo-{}?vfs=memdb", CREATED.fetch_add(1, Ordering::Relaxed));
        let anchor = open(&uri)?;
        anchor.busy_timeout(Duration::from_secs(5))?;
        build(open(&uri)?)?;
        let mut held = self.held();
        held.databases.insert(key(name), Arc::new(Database { uri, anchor: Mutex::new(anchor) }));
        held.change(&key(name));
        Ok(())
    }

    fn remove(&self, name: Name) -> Result<(), FileError> {
        let mut held = self.held();
        held.refuse(name)?;
        held.databases.remove(&key(name));
        held.change(&key(name));
        Ok(())
    }
}
