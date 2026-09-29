//! Each crate error converts from [`FileError`], so `?` lifts it into theirs.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) struct FileError {
    pub path: PathBuf,
    pub source: io::Error,
}

pub(crate) fn io_error(path: &Path) -> impl FnOnce(io::Error) -> FileError {
    let path = path.to_owned();
    move |source| FileError { path, source }
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>, FileError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error(path)(source)),
    }
}

/// Written to a `tmp` file beside `path`, then renamed into place; removed on failure.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), FileError> {
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(io_error(path))
}

macro_rules! from_file_error {
    ($($error:ty),+) => {
        $(impl From<FileError> for $error {
            fn from(FileError { path, source }: FileError) -> Self {
                Self::Io { path, source }
            }
        })+
    };
}

from_file_error!(
    crate::chat::Error,
    crate::config::Error,
    crate::runtime::Error
);
