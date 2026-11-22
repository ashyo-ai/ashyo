use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ashyo::chat::Fault;
use ashyo::runtime;
use ashyo::storage::{Build, FileError, Name, Stamp, Storage};
use log::{info, warn};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::json;

const TEMP_NAME_BYTES: usize = 128;
const LEFTOVERS: [&str; 4] = [".db.tmp", ".db.tmp-wal", ".db.tmp-shm", ".db.tmp-journal"];

pub struct Disk {
    config: PathBuf,
    data: PathBuf,
    locks: Mutex<Vec<File>>,
}

fn failed(path: &Path) -> impl FnOnce(io::Error) -> FileError {
    let path = path.to_owned();
    move |source| FileError { path, source }
}

fn folder(path: &Path) -> &Path {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

pub fn write_atomic(path: &Path, text: &str, private: bool) -> io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = &name[..name.floor_char_boundary(TEMP_NAME_BYTES)];
    let (mut file, temp) = loop {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        let count = WRITES.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".{name}-{}-{count}-{nanos}.tmp", process::id()));
        match OpenOptions::new().write(true).create_new(true).mode(if private { 0o600 } else { 0o666 }).open(&temp) {
            Ok(file) => break (file, temp),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let mut leftover = Leftover(Some(&temp), remove_if_present);
    if private {
        file.set_permissions(Permissions::from_mode(0o600))?;
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    leftover.0 = None;
    File::open(folder(path))?.sync_all()
}

struct Leftover<'a>(Option<&'a Path>, fn(&Path) -> io::Result<()>);

impl Drop for Leftover<'_> {
    fn drop(&mut self) {
        let _ = self.0.map(self.1);
    }
}

pub type Writer = Arc<dyn Fn(&Path, &str) -> io::Result<()> + Send + Sync>;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct DialogState {
    pub directory: Option<PathBuf>,
    pub hidden: bool,
    #[serde(skip)]
    file: PathBuf,
}

impl DialogState {
    pub fn load(data: &Path) -> DialogState {
        let file = data.join("file-dialog.json");
        let saved = fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str(&text).ok());
        DialogState { file, ..saved.unwrap_or_default() }
    }

    pub fn save(&self, write: &Writer) -> runtime::Result<()> {
        let directory = self.directory.as_ref().map(|directory| directory.to_string_lossy());
        let text = json!({"directory": directory, "hidden": self.hidden}).to_string();
        write(&self.file, &text).map_err(|error| runtime::Error::Io { path: self.file.clone(), error })
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn remove_sidecars(path: &Path) -> io::Result<()> {
    ["-wal", "-shm"].iter().try_for_each(|suffix| {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        remove_if_present(Path::new(&sidecar))
    })
}

fn remove_database(path: &Path) -> io::Result<()> {
    remove_if_present(path)?;
    remove_sidecars(path)
}

impl Disk {
    pub fn from_env() -> Result<Disk, &'static str> {
        let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
        let home = |under: &str| absolute("HOME").map(|home| home.join(under));
        let data = absolute("XDG_DATA_HOME").or_else(|| home(".local/share"));
        let data = data.ok_or("neither XDG_DATA_HOME nor HOME is set")?;
        let config = absolute("XDG_CONFIG_HOME").or_else(|| home(".config"));
        Ok(Disk::at(config.ok_or("neither XDG_CONFIG_HOME nor HOME is set")?.join("ashyo"), data.join("ashyo")))
    }

    pub fn at(config: PathBuf, data: PathBuf) -> Disk {
        Disk { config, data, locks: Mutex::default() }
    }

    pub fn data(&self) -> &Path {
        &self.data
    }
}

impl Storage for Disk {
    fn lock(&self) -> Result<(), FileError> {
        let mut folders: Vec<PathBuf> = Vec::new();
        for dir in [self.config.clone(), self.place(Name::Chats)] {
            fs::create_dir_all(&dir).map_err(failed(&dir))?;
            let folder = fs::canonicalize(&dir).map_err(failed(&dir))?;
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        let mut locks = Vec::new();
        for folder in folders {
            let file = File::open(&folder).map_err(failed(&folder))?;
            file.try_lock().map_err(|error| failed(&folder)(error.into()))?;
            locks.push(file);
        }
        *self.locks.lock().unwrap_or_else(PoisonError::into_inner) = locks;
        let dir = self.place(Name::Chats);
        for entry in fs::read_dir(&dir).map_err(failed(&dir))?.flatten() {
            let (path, regular) = (entry.path(), entry.file_type().is_ok_and(|kind| kind.is_file()));
            if regular && LEFTOVERS.iter().any(|end| path.to_string_lossy().ends_with(end)) {
                match fs::remove_file(&path) {
                    Ok(()) => info!("Removed the leftover temporary file {}", path.display()),
                    Err(error) => warn!("Could not remove the leftover temporary file {}: {error}", path.display()),
                }
            }
        }
        Ok(())
    }

    fn place(&self, name: Name) -> PathBuf {
        match name {
            Name::Config => self.config.join("ashyo.json"),
            Name::Credentials => self.data.join("auth.json"),
            Name::Chats => self.data.join("chats"),
            Name::Chat(name) => self.place(Name::Chats).join(name),
        }
    }

    fn exists(&self, name: Name) -> bool {
        self.place(name).is_file()
    }

    fn stamp(&self, name: Name) -> Stamp {
        let path = self.place(name);
        let metadata = if name == Name::Credentials { fs::symlink_metadata(path) } else { fs::metadata(path) };
        metadata.map_or_else(
            |_| Stamp::default(),
            |metadata| Stamp { size: metadata.len(), modified: metadata.modified().ok(), mode: metadata.mode() },
        )
    }

    fn chats(&self) -> Result<Vec<(String, Stamp)>, FileError> {
        let dir = self.place(Name::Chats);
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir).map_err(failed(&dir))? {
            let path = entry.map_err(failed(&dir))?.path();
            let name = path.file_name().and_then(|name| name.to_str()).map(str::to_owned);
            if let Some(name) = name.filter(|_| path.is_file() && path.extension().is_some_and(|ext| ext == "db")) {
                names.push(name);
            }
        }
        names.sort_unstable();
        Ok(names.into_iter().map(|name| (name.clone(), self.stamp(Name::Chat(&name)))).collect())
    }

    fn read(&self, name: Name) -> Result<Option<String>, FileError> {
        let path = self.place(name);
        let refused = |message: String| Err(FileError { path: path.clone(), source: io::Error::other(message) });
        if name == Name::Credentials
            && let Ok(metadata) = fs::symlink_metadata(&path)
        {
            let mode = metadata.mode() & 0o777;
            if !metadata.file_type().is_file() {
                return refused("the credentials file must be a regular file, not a symlink".to_owned());
            }
            if mode & 0o077 != 0 {
                return refused(format!("permissions {mode:04o} expose credentials; require 0600"));
            }
        }
        match fs::read_to_string(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some).map_err(failed(&path)),
        }
    }

    fn write(&self, name: Name, text: &str) -> Result<(), FileError> {
        let path = self.place(name);
        let (dir, private) = (folder(&path), name == Name::Credentials);
        let made = DirBuilder::new().recursive(true).mode(if private { 0o700 } else { 0o777 }).create(dir);
        let owned = |()| if private { fs::set_permissions(dir, Permissions::from_mode(0o700)) } else { Ok(()) };
        made.and_then(owned).map_err(failed(dir))?;
        write_atomic(&path, text, private).map_err(failed(&path))
    }

    fn connect(&self, name: Name) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.place(name),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }

    fn publish(&self, name: Name, build: Build) -> Result<(), Fault> {
        let path = self.place(name);
        let temp = path.with_extension("db.tmp");
        remove_database(&temp)?;
        let mut leftover = Leftover(Some(&temp), remove_database);
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        build(Connection::open_with_flags(&temp, flags)?)?;
        File::open(&temp)?.sync_all()?;
        remove_sidecars(&path)?;
        fs::rename(&temp, &path)?;
        leftover.0 = None;
        Ok(File::open(folder(&path))?.sync_all()?)
    }

    fn remove(&self, name: Name) -> Result<(), FileError> {
        let path = self.place(name);
        remove_database(&path).map_err(failed(&path))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::Arc;

    use ashyo::chat::Role;
    use ashyo::config::LogLevel;
    use ashyo::runtime::{Error, Runtime};

    use super::*;
    use crate::logging::LOG_FILE;
    use crate::logging::tests::{logger, send, session};
    use crate::support::http::Offline;
    use crate::support::{logs, scratch};
    use log::Level;

    fn disk(root: &Path) -> Disk {
        Disk::at(root.join("config"), root.join("data"))
    }

    fn prepared(disk: Disk) -> Result<Runtime, Error> {
        Runtime::prepare(Arc::new(disk), Arc::new(Offline))
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn a_chat_written_through_a_runtime_reopens_in_the_next() {
        let root = scratch::dir("reopened");
        let runtime = prepared(disk(&root)).unwrap();
        let id = runtime.create_chat();
        runtime.add_message(&id, Role::User, "Hello.").unwrap();
        runtime.close_chat(&id).unwrap();
        assert!(runtime.flush().is_empty());
        let written = runtime.list_chats();
        drop(runtime);
        let runtime = prepared(disk(&root)).unwrap();
        assert_eq!(runtime.list_chats(), written, "scanned from the folder as it was written");
        assert_eq!(runtime.open_chat(&id).unwrap().turns[0].alternates[0].content.as_str(), "Hello.");
    }

    #[test]
    fn the_chats_listing_holds_the_regular_db_files_in_name_order() {
        let root = scratch::dir("listing");
        let chats = root.join("data").join("chats");
        fs::create_dir_all(chats.join("folder.db")).unwrap();
        for (name, text) in [("b.db", "Bee."), ("a.db", "A."), ("notes.txt", "")] {
            fs::write(chats.join(name), text).unwrap();
        }
        let listed = disk(&root).chats().unwrap();
        let sizes: Vec<(&str, u64)> = listed.iter().map(|(name, stamp)| (name.as_str(), stamp.size)).collect();
        assert_eq!(sizes, [("a.db", 2), ("b.db", 4)]);
    }

    #[test]
    fn the_credentials_are_written_owner_only_in_an_owner_only_folder() {
        let root = scratch::made("modes");
        let (disk, data) = (disk(&root), root.join("data"));
        fs::create_dir_all(&data).unwrap();
        fs::set_permissions(&data, Permissions::from_mode(0o755)).unwrap();
        disk.write(Name::Credentials, "{}").unwrap();
        assert_eq!((mode(&data.join("auth.json")), mode(&data)), (0o600, 0o700));
    }

    #[test]
    fn credentials_behind_a_link_in_a_folder_or_readable_by_others_are_refused() {
        let root = scratch::made("refusals");
        let (disk, file) = (disk(&root), root.join("data").join("auth.json"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let refused = || disk.read(Name::Credentials).unwrap_err().source.to_string();
        symlink(root.join("elsewhere.json"), &file).unwrap();
        let link = refused();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let folder = refused();
        fs::remove_dir(&file).unwrap();
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        let linked = "the credentials file must be a regular file, not a symlink";
        assert_eq!([link, folder, refused()], [linked, linked, "permissions 0644 expose credentials; require 0600"]);
    }

    #[test]
    fn a_removed_chat_takes_its_sidecars_from_a_folder_whose_name_is_not_text() {
        let data = scratch::dir("sidecars").join(OsStr::from_bytes(b"data\xff"));
        let chats = data.join("chats");
        fs::create_dir_all(&chats).unwrap();
        for name in ["chat.db", "chat.db-wal", "chat.db-shm"] {
            fs::write(chats.join(name), "").unwrap();
        }
        Disk::at(data.join("config"), data).remove(Name::Chat("chat.db")).unwrap();
        assert_eq!(fs::read_dir(&chats).unwrap().count(), 0);
    }

    #[test]
    fn a_link_put_in_place_of_the_credentials_changes_their_stamp() {
        let root = scratch::dir("relinked");
        let (disk, data) = (disk(&root), root.join("data"));
        disk.write(Name::Credentials, "{}").unwrap();
        let stamp = disk.stamp(Name::Credentials);
        fs::rename(data.join("auth.json"), data.join("keys.json")).unwrap();
        symlink("keys.json", data.join("auth.json")).unwrap();
        assert_ne!(disk.stamp(Name::Credentials), stamp);
    }

    #[test]
    fn a_second_runtime_on_the_same_folders_is_refused_until_the_first_is_dropped() {
        let root = scratch::dir("one-copy");
        let first = prepared(disk(&root)).unwrap();
        let Err(error) = prepared(disk(&root)) else { panic!("a second runtime shared the folders") };
        assert_eq!(error.to_string(), "Another copy of Ashyo is already running.");
        drop(first);
        prepared(Disk::at(root.join("data").join("chats"), root.join("data"))).unwrap();
    }

    fn log_file(disk: &Disk) -> Vec<String> {
        let text = fs::read_to_string(disk.data().join(LOG_FILE)).unwrap();
        text.lines().map(|line| line.split_once(' ').unwrap().1.to_owned()).collect()
    }

    #[test]
    fn what_is_held_until_the_level_is_known_is_written_through_to_the_log_file_in_the_data_folder() {
        let disk = disk(&scratch::dir("held"));
        let (logging, logger) = logger(disk.data());
        for (level, target, message) in [
            (Level::Info, "ashyo::runtime", "Kept, ours."),
            (Level::Debug, "ashyo::runtime", "Dropped, ours."),
            (Level::Info, "ureq", "Dropped, theirs."),
            (Level::Warn, "ureq", "Kept, theirs."),
        ] {
            send(&*logger, level, target, message);
        }
        logging.apply(LogLevel::Info).unwrap();
        assert_eq!(log_file(&disk), ["INFO ashyo::runtime Kept, ours.", "WARN ureq Kept, theirs."]);
        assert_eq!(session(&logging), ["INFO  ashyo::runtime Kept, ours.", "WARN  ureq Kept, theirs."]);
    }

    #[test]
    fn turning_logging_on_opens_the_log_file_and_turning_it_off_stops_both_outputs() {
        let disk = disk(&scratch::dir("toggled"));
        let (logging, logger) = logger(disk.data());
        logging.apply(LogLevel::Off).unwrap();
        logging.apply(LogLevel::Debug).unwrap();
        send(&*logger, Level::Debug, "ashyo::tui", "On.");
        logging.apply(LogLevel::Off).unwrap();
        send(&*logger, Level::Error, "ashyo::tui", "Off.");
        logging.apply(LogLevel::Error).unwrap();
        send(&*logger, Level::Warn, "ashyo::tui", "Below the level.");
        send(&*logger, Level::Error, "ashyo::tui", "On again.");
        assert_eq!(log_file(&disk), ["DEBUG ashyo::tui On.", "ERROR ashyo::tui On again."]);
        assert_eq!(session(&logging), ["DEBUG ashyo::tui On.", "ERROR ashyo::tui On again."]);
    }

    #[test]
    fn the_file_dialog_remembers_its_folder_in_the_data_folder() {
        let data = scratch::made("dialog");
        let mut state = DialogState::load(&data);
        (state.directory, state.hidden) = (Some(data.clone()), true);
        let write: Writer = Arc::new(|path: &Path, text: &str| write_atomic(path, text, false));
        state.save(&write).unwrap();
        let remembered = DialogState::load(&data);
        assert_eq!((remembered.directory, remembered.hidden), (Some(data), true));
    }

    #[test]
    fn a_write_goes_through_a_temporary_file_of_its_own() {
        let root = scratch::made("export");
        let planted = root.join("User.tmp");
        fs::write(&planted, "Mine.").unwrap();
        write_atomic(&root.join("User.json"), "Yours.", false).unwrap();
        let longest = root.join(format!("{}.json", "é".repeat(125)));
        write_atomic(&longest, "Long.", false).unwrap();
        let (listed, longest) = (names(&root), longest.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(listed, ["User.json", "User.tmp", &longest], "a sibling left alone and no temporary file left");
        assert_eq!(fs::read_to_string(&planted).unwrap(), "Mine.");
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_first_write_that_fails_or_panics_leaves_no_temporary_file() {
        let disk = disk(&scratch::dir("unpublished"));
        fs::create_dir_all(disk.place(Name::Chats)).unwrap();
        let _ = disk.publish(Name::Chat("a.db"), Box::new(|_| Err(Fault::Io(io::Error::other("Refused.")))));
        let build: Build = Box::new(|_| panic!("A first write panicked on purpose."));
        let _ = panic::catch_unwind(AssertUnwindSafe(|| disk.publish(Name::Chat("b.db"), build)));
        assert_eq!(names(&disk.place(Name::Chats)), [""; 0]);
    }

    #[test]
    fn startup_removes_and_logs_each_leftover_temporary_file_and_nothing_else() {
        let root = scratch::dir("leftovers");
        let chats = root.join("data").join("chats");
        fs::create_dir_all(chats.join("folder.db.tmp")).unwrap();
        let leftovers = ["a.db.tmp", "a.db.tmp-journal", "a.db.tmp-shm", "a.db.tmp-wal"];
        for name in leftovers.iter().chain(&["a.db", "a.db-wal", "notes.tmp"]) {
            fs::write(chats.join(name), "").unwrap();
        }
        let mark = logs::mark();
        disk(&root).lock().unwrap();
        let mut logged = logs::messages_since(mark);
        logged.sort();
        let removed =
            leftovers.map(|name| format!("INFO Removed the leftover temporary file {}", chats.join(name).display()));
        assert_eq!(logged, removed);
        assert_eq!(names(&chats), ["a.db", "a.db-wal", "folder.db.tmp", "notes.tmp"]);
    }

    #[test]
    fn a_leftover_that_cannot_be_removed_is_logged_and_startup_goes_on() {
        let root = scratch::dir("kept-leftover");
        let chats = root.join("data").join("chats");
        fs::create_dir_all(&chats).unwrap();
        fs::write(chats.join("a.db.tmp"), "").unwrap();
        fs::set_permissions(&chats, Permissions::from_mode(0o555)).unwrap();
        let mark = logs::mark();
        let locked = disk(&root).lock();
        fs::set_permissions(&chats, Permissions::from_mode(0o755)).unwrap();
        locked.unwrap();
        let path = chats.join("a.db.tmp").display().to_string();
        let warned =
            format!("WARN Could not remove the leftover temporary file {path}: Permission denied (os error 13)");
        assert_eq!(logs::messages_since(mark), [warned]);
    }
}
