//! The file access the chat store, the config, and the runtime share, failing with a
//! [`FileError`] each of their errors converts from, so `?` lifts it into theirs.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A failed file operation on `path`.
#[derive(Debug)]
pub(crate) struct FileError {
    pub path: PathBuf,
    pub source: io::Error,
}

/// What turns a failure of a file operation on `path` into a [`FileError`].
pub(crate) fn io_error(path: &Path) -> impl FnOnce(io::Error) -> FileError {
    let path = path.to_owned();
    move |source| FileError { path, source }
}

/// The text of `path`, or none when it does not exist.
pub(crate) fn read_optional(path: &Path) -> Result<Option<String>, FileError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error(path)(source)),
    }
}

/// Write `text` to `path` through a temporary file beside it with the extension `tmp`, renamed
/// into place, the temporary file removed if that fails.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), FileError> {
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(io_error(path))
}

/// Convert a [`FileError`] into each error type's `Io` variant.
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
