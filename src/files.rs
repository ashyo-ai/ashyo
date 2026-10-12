use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), FileError> {
    let temp = path.with_extension("tmp");
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    finish(result, &temp, path)
}

const TEMP_NAME_BYTES: usize = 128;

fn create_temp(path: &Path, mode: u32) -> Result<(fs::File, PathBuf), FileError> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = &name[..name.floor_char_boundary(TEMP_NAME_BYTES)];
    loop {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        let count = WRITES.fetch_add(1, Ordering::Relaxed);
        let unique = format!(".{name}-{}-{count}-{nanos}.tmp", process::id());
        let temp = dir.map_or_else(|| PathBuf::from(&unique), |dir| dir.join(&unique));
        match OpenOptions::new().write(true).create_new(true).mode(mode).open(&temp) {
            Ok(file) => return Ok((file, temp)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error(path)(error)),
        }
    }
}

pub(crate) fn write_atomic_unique(path: &Path, text: &str) -> Result<(), FileError> {
    let (mut file, temp) = create_temp(path, 0o666)?;
    let result =
        (file.write_all(text.as_bytes())).and_then(|()| file.sync_all()).and_then(|()| fs::rename(&temp, path));
    finish(result, &temp, path)
}

pub(crate) fn write_atomic_with_mode(path: &Path, text: &str, mode: u32) -> Result<(), FileError> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let (mut file, temp) = create_temp(path, mode)?;
    let result = (|| {
        file.set_permissions(Permissions::from_mode(mode))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        fs::File::open(dir.unwrap_or(Path::new(".")))?.sync_all()
    })();
    finish(result, &temp, path)
}

pub(crate) fn create_dir_with_mode(dir: &Path, mode: u32) -> Result<(), FileError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(dir)
        .and_then(|()| fs::set_permissions(dir, Permissions::from_mode(mode)))
        .map_err(io_error(dir))
}

fn finish(result: io::Result<()>, temp: &Path, path: &Path) -> Result<(), FileError> {
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result.map_err(io_error(path))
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

from_file_error!(crate::auth::Error, crate::chat::Error, crate::config::Error, crate::runtime::Error);
