use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::{Error, Result};
use crate::files::io_error;

pub(crate) type Step = fn(&Path) -> Result<PathBuf>;

pub(crate) const STEPS: &[Step] = &[super::folder::to_database];

pub(crate) const VERSION: usize = STEPS.len();

pub(crate) fn version(path: &Path) -> Result<usize> {
    if path.is_dir() {
        return Ok(0);
    }
    if !path.exists() {
        return Err(Error::NotAChat { dir: path.to_owned() });
    }
    let database = |error| Error::Database { path: path.to_owned(), error };
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(path, flags).map_err(database)?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0)).map_err(database)?;
    usize::try_from(version)
        .ok()
        .filter(|&version| version > 0)
        .ok_or_else(|| Error::Unversioned { path: path.to_owned() })
}

pub(crate) fn migrate(path: &Path, version: usize, steps: &[Step], mut moved: impl FnMut(&Path)) -> Result<PathBuf> {
    let newer = || Error::NewerFormat { path: path.to_owned(), version, known: steps.len() };
    let mut path = path.to_owned();
    for step in steps.get(version..).ok_or_else(newer)? {
        let next = step(&path)?;
        if next != path {
            let folder = path.is_dir();
            let retired = if folder { path.join("meta.json") } else { path.clone() };
            if let Err(error) = fs::remove_file(&retired)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(io_error(&retired)(error).into());
            }
            moved(&next);
            if folder {
                fs::remove_dir_all(&path).map_err(io_error(&path))?;
            }
        }
        path = next;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use rusqlite::Connection;

    use super::{Step, migrate, version};
    use crate::chat::{Error, Result};

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/chat/migrate").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn database(path: &Path, version: i64) -> PathBuf {
        let connection = Connection::open(path).unwrap();
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())).unwrap();
        connection.pragma_update(None, "user_version", version).unwrap();
        path.to_owned()
    }

    fn folder(chats: &Path) -> PathBuf {
        let dir = chats.join("chat");
        fs::create_dir_all(dir.join("context")).unwrap();
        fs::write(dir.join("meta.json"), "{}").unwrap();
        fs::write(dir.join("context").join("blob"), "x").unwrap();
        dir
    }

    fn to_database(dir: &Path) -> Result<PathBuf> {
        assert_eq!(version(dir).unwrap(), 0, "the first step starts from the folder");
        let temp = database(&dir.with_extension("db.tmp"), 1);
        let file = dir.with_extension("db");
        fs::rename(temp, &file).unwrap();
        Ok(file)
    }

    fn in_place(file: &Path) -> Result<PathBuf> {
        assert_eq!(version(file).unwrap(), 1, "the second step starts where the first ended");
        Ok(database(file, 2))
    }

    fn failing(dir: &Path) -> Result<PathBuf> {
        Err(Error::MissingFile { path: dir.join("messages.jsonl") })
    }

    #[test]
    fn a_folder_is_version_0_and_a_database_without_a_version_is_refused() {
        let chats = scratch("version");
        assert_eq!(version(&folder(&chats)).unwrap(), 0);
        let unversioned = database(&chats.join("a.db"), 0);
        assert!(matches!(version(&unversioned), Err(Error::Unversioned { .. })));
        assert!(matches!(version(&chats.join("gone")), Err(Error::NotAChat { .. })));
        let mut names: Vec<_> = fs::read_dir(&chats).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort_unstable();
        assert_eq!(names, ["a.db", "chat"], "reading a version leaves nothing beside the file");
    }

    #[test]
    fn a_migration_runs_the_steps_from_the_chats_version_in_order_and_removes_what_they_replace() {
        let chats = scratch("steps");
        let steps: &[Step] = &[to_database, in_place];
        let mut moves = Vec::new();
        let migrated = migrate(&folder(&chats), 0, steps, |moved| moves.push(moved.to_owned())).unwrap();
        assert_eq!(migrated, chats.join("chat.db"));
        assert_eq!(moves, std::slice::from_ref(&migrated), "only a step that moves the chat reports where it went");
        assert_eq!(version(&migrated).unwrap(), 2);
        assert!(!chats.join("chat").exists(), "the folder the first step replaced is gone");
        let bytes = fs::read(&migrated).unwrap();
        assert_eq!(migrate(&migrated, 2, steps, |_| {}).unwrap(), migrated, "a current chat runs no step");
        let newer = migrate(&migrated, 2, &steps[..1], |_| {});
        assert!(matches!(newer, Err(Error::NewerFormat { version: 2, known: 1, .. })));
        assert_eq!(fs::read(&migrated).unwrap(), bytes, "a newer chat is left untouched");

        let dir = folder(&chats);
        assert!(matches!(migrate(&dir, 0, &[failing], |_| {}), Err(Error::MissingFile { .. })));
        assert!(dir.join("meta.json").is_file(), "a failed step leaves the old folder to start again from");
    }
}
