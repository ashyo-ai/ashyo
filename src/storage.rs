use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use rusqlite::Connection;

use crate::chat::Fault;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Name<'a> {
    Config,
    Credentials,
    Chats,
    Chat(&'a str),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: u32,
}

#[derive(Debug)]
pub struct FileError {
    pub path: PathBuf,
    pub source: io::Error,
}

pub type Build<'a> = Box<dyn FnOnce(Connection) -> Result<(), Fault> + 'a>;

pub trait Storage: Send + Sync {
    fn lock(&self) -> Result<(), FileError>;

    fn place(&self, name: Name) -> PathBuf;

    fn exists(&self, name: Name) -> bool;

    fn stamp(&self, name: Name) -> Stamp;

    fn chats(&self) -> Result<Vec<(String, Stamp)>, FileError>;

    fn read(&self, name: Name) -> Result<Option<String>, FileError>;

    fn write(&self, name: Name, text: &str) -> Result<(), FileError>;

    fn connect(&self, name: Name) -> rusqlite::Result<Connection>;

    fn publish(&self, name: Name, build: Build) -> Result<(), Fault>;

    fn remove(&self, name: Name) -> Result<(), FileError>;
}

macro_rules! from_file_error {
    ($($error:ty),+) => {
        $(impl From<FileError> for $error {
            fn from(FileError { path, source }: FileError) -> Self {
                Self::Io { path, error: source }
            }
        })+
    };
}

from_file_error!(crate::auth::Error, crate::config::Error, crate::runtime::Error);
