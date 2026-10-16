use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use rusqlite::types::Value as Column;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Statement, Transaction, params, params_from_iter};
use serde_json::Value;
use uuid::Uuid;
use xxhash_rust::xxh3::xxh3_128;
use zstd::bulk::{Compressor, Decompressor};

use super::place::{Branch, Joins, Remembered};
use super::unsaved::Commit;
use super::walk::{self, Joined, Linked, Reached, Shape, Walker};
use super::{
    Bundle, Error, HumanMessage, Message, Meta, ModelMessage, Result, Role, State, Stretch, Text, Timestamp, Turn,
    parse_state, state_to_string,
};
use crate::context::{sweep_chat_context, write_context_record};

const SCHEMA: &str = "
CREATE TABLE chat (
    id BLOB NOT NULL,
    name TEXT,
    time_created INTEGER NOT NULL,
    time_modified INTEGER,
    time_saved INTEGER,
    duration INTEGER NOT NULL,
    turn_count INTEGER NOT NULL,
    excerpt TEXT NOT NULL,
    persona TEXT NOT NULL,
    personas TEXT NOT NULL,
    character TEXT NOT NULL,
    characters TEXT NOT NULL,
    state TEXT NOT NULL,
    text_size INTEGER NOT NULL
);
CREATE TABLE dictionary (id INTEGER PRIMARY KEY, size INTEGER NOT NULL, data BLOB NOT NULL);
CREATE TABLE text (
    id INTEGER PRIMARY KEY,
    hash BLOB NOT NULL UNIQUE,
    size INTEGER NOT NULL,
    dictionary INTEGER,
    data BLOB NOT NULL
);
CREATE TABLE turn (
    seq INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE,
    parent BLOB,
    label TEXT,
    enabled INTEGER NOT NULL,
    time_created INTEGER NOT NULL,
    time_modified INTEGER,
    active INTEGER,
    first_turn BLOB,
    last_turn BLOB,
    copy_of BLOB
);
CREATE INDEX turn_link ON turn (seq) WHERE first_turn IS NOT NULL;
CREATE TABLE message (
    id BLOB PRIMARY KEY,
    turn BLOB NOT NULL,
    position INTEGER NOT NULL,
    generated INTEGER NOT NULL,
    role INTEGER NOT NULL,
    participant TEXT NOT NULL,
    time_created INTEGER NOT NULL,
    time_modified INTEGER,
    content INTEGER,
    content_tokens INTEGER,
    content_hash BLOB,
    moved INTEGER NOT NULL,
    provider TEXT,
    model TEXT,
    reasoning INTEGER,
    completion_tokens INTEGER,
    reasoning_tokens INTEGER,
    reasoning_hash BLOB,
    content_duration REAL,
    reasoning_duration REAL,
    reply_received_time INTEGER,
    finish_reason TEXT,
    record INTEGER
) WITHOUT ROWID;
CREATE INDEX message_turn ON message (turn);
CREATE TABLE record (id INTEGER PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE item (seq INTEGER PRIMARY KEY, key BLOB NOT NULL, entry TEXT NOT NULL);
CREATE INDEX item_key ON item (key);
";

const CHAT_COLUMNS: &str = "id, name, time_created, time_modified, time_saved, duration, turn_count, excerpt, \
                            persona, personas, character, characters, state";

const MESSAGE_COLUMNS: &str = "id, turn, position, generated, role, participant, time_created, time_modified, \
                               content, content_tokens, content_hash, moved, provider, model, reasoning, \
                               completion_tokens, reasoning_tokens, reasoning_hash, content_duration, \
                               reasoning_duration, reply_received_time, finish_reason";

pub(crate) const VERSION: i64 = 3;

const LEVEL: i32 = 3;
const FIRST_DICTIONARY: i64 = 2 * 1024 * 1024;
const DICTIONARY_SIZE: usize = 112 * 1024;
const SAMPLES: i64 = 20_000;
const EMPTY_HASH: &str = "99aa06d3014798d86001c324468d497f";

#[derive(Debug)]
pub(crate) enum Fault {
    Sql(rusqlite::Error),
    Io(io::Error),
    Chat(Error),
}

pub(crate) type Done<T> = std::result::Result<T, Fault>;

impl From<rusqlite::Error> for Fault {
    fn from(error: rusqlite::Error) -> Fault {
        Fault::Sql(error)
    }
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Fault {
        Fault::Io(error)
    }
}

impl From<Error> for Fault {
    fn from(error: Error) -> Fault {
        Fault::Chat(error)
    }
}

impl Fault {
    pub(crate) fn at(self, path: &Path) -> Error {
        match self {
            Fault::Sql(error) => Error::Database { path: path.to_owned(), error },
            Fault::Io(error) => Error::Io { path: path.to_owned(), error },
            Fault::Chat(error) => error,
        }
    }
}

fn corrupt(what: &str) -> Fault {
    Fault::Io(io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not valid")))
}

pub(crate) fn file_name(time_created: Timestamp, id: &str) -> String {
    let group = id.split('-').next().unwrap_or(id);
    format!("{}_{group}.db", time_created.0.strftime("%Y-%m-%d_%H-%M-%SZ"))
}

pub(crate) fn uuid(id: &str) -> Done<[u8; 16]> {
    match Uuid::try_parse(id) {
        Ok(uuid) if uuid.to_string() == id => Ok(uuid.into_bytes()),
        _ => Err(Error::InvalidId { id: id.to_owned() }.into()),
    }
}

fn id_text(bytes: &[u8]) -> Done<String> {
    Uuid::from_slice(bytes).map(|uuid| uuid.to_string()).map_err(|_| corrupt("an id"))
}

fn micros(time: Timestamp) -> i64 {
    time.0.as_microsecond()
}

fn time(micros: i64) -> Done<Timestamp> {
    jiff::Timestamp::from_microsecond(micros).map(Timestamp).map_err(|_| corrupt("a time"))
}

fn int(value: u64) -> Done<i64> {
    i64::try_from(value).map_err(|_| corrupt("a count"))
}

fn count(value: Option<i64>) -> Done<u64> {
    u64::try_from(value.unwrap_or(0)).map_err(|_| corrupt("a count"))
}

pub(crate) fn hash(text: &str) -> [u8; 16] {
    xxh3_128(text.as_bytes()).to_be_bytes()
}

pub(crate) fn hash_bytes(hex: impl AsRef<[u8]>) -> Option<[u8; 16]> {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let bytes = hex.as_ref();
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0; 16];
    for (index, pair) in bytes.chunks(2).enumerate() {
        out[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(out)
}

fn digit_pair(byte: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]]
}

pub(crate) fn digits(hash: [u8; 16]) -> [u8; 32] {
    let mut digits = [0; 32];
    for (at, byte) in hash.into_iter().enumerate() {
        [digits[2 * at], digits[2 * at + 1]] = digit_pair(byte);
    }
    digits
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 * bytes.len());
    for &byte in bytes {
        text.extend(digit_pair(byte).map(char::from));
    }
    text
}

fn hash_column(hash: &Option<String>) -> Column {
    hash.as_deref().and_then(hash_bytes).map_or(Column::Null, |bytes| Column::Blob(bytes.to_vec()))
}

fn hash_text(column: Column) -> Done<Option<String>> {
    match column {
        Column::Null => Ok(None),
        Column::Blob(bytes) => Ok(Some(hex(&bytes))),
        Column::Text(_) | Column::Integer(_) | Column::Real(_) => Err(corrupt("a hash")),
    }
}

fn role_number(role: Role) -> i64 {
    match role {
        Role::User => 0,
        Role::Assistant => 1,
        Role::System => 2,
    }
}

fn role(number: i64) -> Done<Role> {
    match number {
        0 => Ok(Role::User),
        1 => Ok(Role::Assistant),
        2 => Ok(Role::System),
        _ => Err(corrupt("a role")),
    }
}

fn connect(path: &Path, flags: OpenFlags) -> Done<Connection> {
    let connection = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    Ok(connection)
}

fn check_version(connection: &Connection, path: &Path) -> Done<()> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        VERSION => Ok(()),
        version => Err(Error::FormatVersion { path: path.to_owned(), version }.into()),
    }
}

fn close(connection: Connection) -> Done<()> {
    connection.close().map_err(|(_, error)| error.into())
}

fn sidecars(path: &Path) -> [PathBuf; 2] {
    let name = path.as_os_str().to_owned();
    ["-wal", "-shm"].map(|suffix| {
        let mut name = name.clone();
        name.push(suffix);
        PathBuf::from(name)
    })
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn remove_files(path: &Path) -> io::Result<()> {
    remove_if_present(path)?;
    sidecars(path).iter().try_for_each(|sidecar| remove_if_present(sidecar))
}

fn create<T>(path: &Path, write: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
    let temp = path.with_extension("db.tmp");
    remove_files(&temp)?;
    let built = build(&temp, path, write);
    if built.is_err() {
        let _ = remove_files(&temp);
    }
    built
}

fn build<T>(temp: &Path, path: &Path, write: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
    let mut connection = connect(temp, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
    connection.pragma_update(None, "auto_vacuum", 2)?;
    connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    let tx = connection.transaction()?;
    tx.execute_batch(SCHEMA)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    let value = write(&tx)?;
    tx.commit()?;
    close(connection)?;
    File::open(temp)?.sync_all()?;
    for sidecar in sidecars(path) {
        remove_if_present(&sidecar)?;
    }
    fs::rename(temp, path)?;
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(value)
}

fn update<T>(path: &Path, write: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
    let mut connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = connection.transaction()?;
    let value = write(&tx)?;
    tx.commit()?;
    close(connection)?;
    Ok(value)
}

#[derive(Default)]
struct Decoder {
    decompressors: HashMap<Option<i64>, Decompressor<'static>>,
}

impl Decoder {
    fn decompress(
        &mut self,
        connection: &Connection,
        dictionary: Option<i64>,
        size: i64,
        data: &[u8],
    ) -> Done<Vec<u8>> {
        let decompressor = match self.decompressors.entry(dictionary) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(match dictionary {
                None => Decompressor::new()?,
                Some(id) => {
                    let data: Vec<u8> =
                        connection.query_row("SELECT data FROM dictionary WHERE id = ?1", [id], |row| row.get(0))?;
                    Decompressor::with_dictionary(&data)?
                }
            }),
        };
        let capacity = usize::try_from(size).map_err(|_| corrupt("a text size"))?;
        Ok(decompressor.decompress(data, capacity)?)
    }

    fn text(&mut self, connection: &Connection, dictionary: Option<i64>, size: i64, data: &[u8]) -> Done<String> {
        let bytes = self.decompress(connection, dictionary, size, data)?;
        String::from_utf8(bytes).map_err(|_| corrupt("a text"))
    }
}

pub(crate) struct Texts {
    size: i64,
    newest: Option<(i64, i64)>,
    compressor: Compressor<'static>,
    untrainable: bool,
    orphaning: bool,
}

impl Texts {
    pub(crate) fn load(connection: &Connection) -> Done<Texts> {
        let size = connection.query_row("SELECT coalesce((SELECT text_size FROM chat), 0)", [], |row| row.get(0))?;
        let newest = connection
            .query_row("SELECT id, size, data FROM dictionary ORDER BY id DESC LIMIT 1", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, Vec<u8>>(2)?))
            })
            .optional()?;
        let compressor = match &newest {
            Some((_, _, data)) => Compressor::with_dictionary(LEVEL, data)?,
            None => Compressor::new(LEVEL)?,
        };
        let newest = newest.map(|(id, size, _)| (id, size));
        Ok(Texts { size, newest, compressor, untrainable: false, orphaning: false })
    }

    pub(crate) fn put(&mut self, connection: &Connection, text: &str) -> Done<Option<i64>> {
        self.put_hashed(connection, text, hash(text))
    }

    pub(crate) fn put_hashed(&mut self, connection: &Connection, text: &str, hash: [u8; 16]) -> Done<Option<i64>> {
        Ok(self.store(connection, text, hash)?.map(|(id, _)| id))
    }

    pub(crate) fn put_unheld(&mut self, connection: &Connection, text: &str, hash: [u8; 16]) -> Done<()> {
        let stored = self.store(connection, text, hash)?;
        self.orphaning |= stored.is_some_and(|(_, added)| added);
        Ok(())
    }

    fn store(&mut self, connection: &Connection, text: &str, hash: [u8; 16]) -> Done<Option<(i64, bool)>> {
        if text.is_empty() {
            return Ok(None);
        }
        let known = connection.query_row("SELECT id FROM text WHERE hash = ?1", [&hash[..]], |row| row.get(0));
        if let Some(id) = known.optional()? {
            return Ok(Some((id, false)));
        }
        let threshold = self.newest.map_or(FIRST_DICTIONARY, |(_, size)| size.saturating_mul(2));
        if self.size >= threshold && !self.untrainable {
            self.train(connection)?;
        }
        let data = self.compressor.compress(text.as_bytes())?;
        let size = i64::try_from(text.len()).map_err(|_| corrupt("a text size"))?;
        connection.execute(
            "INSERT INTO text (hash, size, dictionary, data) VALUES (?1, ?2, ?3, ?4)",
            params![&hash[..], size, self.newest.map(|(id, _)| id), data],
        )?;
        self.size += size;
        Ok(Some((connection.last_insert_rowid(), true)))
    }

    fn train(&mut self, connection: &Connection) -> Done<()> {
        let rows: i64 = connection.query_row("SELECT count(*) FROM text", [], |row| row.get(0))?;
        let stride = ((rows + SAMPLES - 1) / SAMPLES).max(1);
        let mut decoder = Decoder::default();
        let mut samples = Vec::new();
        let mut statement = connection.prepare("SELECT size, dictionary, data FROM text ORDER BY id")?;
        let mut found = statement.query([])?;
        let mut index = 0;
        while let Some(row) = found.next()? {
            if index % stride == 0 {
                let data: Vec<u8> = row.get(2)?;
                samples.push(decoder.decompress(connection, row.get(1)?, row.get(0)?, &data)?);
            }
            index += 1;
        }
        match zstd::dict::from_samples(&samples, DICTIONARY_SIZE) {
            Ok(dictionary) => {
                connection
                    .execute("INSERT INTO dictionary (size, data) VALUES (?1, ?2)", params![self.size, &dictionary])?;
                self.compressor = Compressor::with_dictionary(LEVEL, &dictionary)?;
                self.orphaning |= self.newest.is_some();
                self.newest = Some((connection.last_insert_rowid(), self.size));
                info!("Trained a text dictionary from {} of {rows} texts holding {} bytes", samples.len(), self.size);
            }
            Err(error) => {
                warn!("Could not train a text dictionary from {} texts: {error}", samples.len());
                self.untrainable = true;
            }
        }
        Ok(())
    }

    pub(crate) fn finish(&self, connection: &Connection) -> Done<()> {
        connection.execute("UPDATE chat SET text_size = ?1", [self.size])?;
        Ok(())
    }
}

fn chat_values(meta: &Meta, state: &State) -> Done<Vec<Column>> {
    let optional = |time: Option<Timestamp>| time.map_or(Column::Null, |time| Column::Integer(micros(time)));
    let names = |names: &[String]| Column::Text(serde_json::to_string(names).expect("names encode as JSON"));
    Ok(vec![
        Column::Blob(uuid(&meta.id)?.to_vec()),
        meta.name.clone().map_or(Column::Null, Column::Text),
        Column::Integer(micros(meta.time_created)),
        optional(meta.time_modified),
        optional(meta.time_saved),
        Column::Integer(int(meta.duration)?),
        Column::Integer(int(meta.turn_count)?),
        Column::Text(meta.last_message_excerpt.clone()),
        Column::Text(meta.persona.clone()),
        names(&meta.personas),
        Column::Text(meta.character.clone()),
        names(&meta.characters),
        Column::Text(state_to_string(state)),
    ])
}

fn insert_chat(connection: &Connection, meta: &Meta, state: &State) -> Done<()> {
    let sql = format!(
        "INSERT INTO chat ({CHAT_COLUMNS}, text_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)"
    );
    connection.execute(&sql, params_from_iter(chat_values(meta, state)?))?;
    Ok(())
}

fn update_chat(connection: &Connection, meta: &Meta, state: &State) -> Done<()> {
    let assignments: Vec<String> =
        CHAT_COLUMNS.split(", ").enumerate().map(|(index, column)| format!("{column} = ?{}", index + 1)).collect();
    let sql = format!("UPDATE chat SET {}", assignments.join(", "));
    connection.execute(&sql, params_from_iter(chat_values(meta, state)?))?;
    Ok(())
}

fn read_chat(connection: &Connection) -> Done<(Meta, State)> {
    let sql = format!("SELECT {CHAT_COLUMNS} FROM chat");
    let row = connection
        .query_row(&sql, [], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                [row.get::<_, Option<i64>>(3)?, row.get::<_, Option<i64>>(4)?],
                [row.get::<_, i64>(5)?, row.get::<_, i64>(6)?],
                [row.get::<_, String>(7)?, row.get(8)?, row.get(9)?, row.get(10)?, row.get(11)?, row.get(12)?],
            ))
        })
        .optional()?;
    let Some((id, name, created, [modified, saved], counts, texts)) = row else {
        return Err(corrupt("the chat"));
    };
    let [excerpt, persona, personas, character, characters, state] = texts;
    let names = |text: &str| serde_json::from_str::<Vec<String>>(text).map_err(|_| corrupt("a name list"));
    let meta = Meta {
        id: id_text(&id)?,
        name,
        time_created: time(created)?,
        time_modified: modified.map(time).transpose()?,
        time_saved: saved.map(time).transpose()?,
        duration: count(Some(counts[0]))?,
        turn_count: count(Some(counts[1]))?,
        last_message_excerpt: excerpt,
        persona,
        personas: names(&personas)?,
        character,
        characters: names(&characters)?,
    };
    Ok((meta, parse_state(&state)?))
}

struct Rows<'t> {
    insert_turn: Statement<'t>,
    update_turn: Statement<'t>,
    delete_turn: Statement<'t>,
    upsert_message: Statement<'t>,
    stored_texts: Statement<'t>,
    messages_of: Statement<'t>,
    delete_message: Statement<'t>,
    delete_messages_of: Statement<'t>,
    orphaning: bool,
}

impl<'t> Rows<'t> {
    fn prepare(connection: &'t Connection) -> Done<Rows<'t>> {
        let numbered = (1..=22).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
        let updates: Vec<String> =
            MESSAGE_COLUMNS.split(", ").skip(1).map(|column| format!("{column} = excluded.{column}")).collect();
        let upsert = format!(
            "INSERT INTO message ({MESSAGE_COLUMNS}) VALUES ({numbered}) ON CONFLICT (id) DO UPDATE SET {}",
            updates.join(", ")
        );
        Ok(Rows {
            insert_turn: connection.prepare(&format!(
                "INSERT OR REPLACE INTO turn ({TURN_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
            ))?,
            update_turn: connection.prepare(
                "UPDATE turn SET parent = ?2, label = ?3, enabled = ?4, time_created = ?5, time_modified = ?6, \
                 active = ?7, first_turn = ?8, last_turn = ?9, copy_of = ?10 WHERE id = ?1",
            )?,
            delete_turn: connection.prepare("DELETE FROM turn WHERE id = ?1")?,
            upsert_message: connection.prepare(&upsert)?,
            stored_texts: connection.prepare("SELECT content, reasoning FROM message WHERE id = ?1")?,
            messages_of: connection.prepare("SELECT id FROM message WHERE turn = ?1")?,
            delete_message: connection.prepare("DELETE FROM message WHERE id = ?1")?,
            delete_messages_of: connection.prepare("DELETE FROM message WHERE turn = ?1")?,
            orphaning: false,
        })
    }

    fn turn_values(turn: &Turn) -> Done<Vec<Column>> {
        let blob = |id: Option<&str>| -> Done<Column> {
            Ok(id.map(uuid).transpose()?.map_or(Column::Null, |id| Column::Blob(id.to_vec())))
        };
        let stretch = turn.shares.as_ref();
        Ok(vec![
            Column::Blob(uuid(&turn.id)?.to_vec()),
            blob(turn.parent.as_deref())?,
            turn.label.clone().map_or(Column::Null, Column::Text),
            Column::Integer(i64::from(turn.enabled)),
            Column::Integer(micros(turn.time_created)),
            turn.time_modified.map_or(Column::Null, |time| Column::Integer(micros(time))),
            turn.active_message.map_or(Column::Null, |active| Column::Integer(active as i64)),
            blob(stretch.map(|stretch| stretch.first.as_str()))?,
            blob(stretch.map(|stretch| stretch.last.as_str()))?,
            blob(turn.copy_of.as_deref())?,
        ])
    }

    fn insert_turn(&mut self, turn: &Turn, seq: i64) -> Done<()> {
        let values = Rows::turn_values(turn)?;
        self.insert_turn.execute(params_from_iter(std::iter::once(Column::Integer(seq)).chain(values)))?;
        Ok(())
    }

    fn update_turn(&mut self, turn: &Turn) -> Done<bool> {
        Ok(self.update_turn.execute(params_from_iter(Rows::turn_values(turn)?))? > 0)
    }

    fn delete(&mut self, id: &str) -> Done<()> {
        let id = uuid(id)?;
        self.orphaning |= self.delete_messages_of.execute([&id[..]])? > 0;
        self.delete_turn.execute([&id[..]])?;
        Ok(())
    }

    fn write_messages(&mut self, connection: &Connection, texts: &mut Texts, turn: &Turn, existing: bool) -> Done<()> {
        let turn_id = uuid(&turn.id)?;
        let mut kept = Vec::new();
        for (position, message) in turn.alternates.iter().enumerate() {
            let id = uuid(message.id())?;
            let content = texts.put_hashed(connection, message.content(), message.text().hash())?;
            let model = match message {
                Message::Human(_) => None,
                Message::Model(model) => Some(model),
            };
            let reasoning = model.map(|model| texts.put(connection, &model.reasoning)).transpose()?.flatten();
            if existing {
                let stored = self.stored_texts.query_row([&id[..]], |row| Ok([row.get(0)?, row.get(1)?])).optional()?;
                let replaced = |was: Option<i64>, now: Option<i64>| was.is_some_and(|was| Some(was) != now);
                self.orphaning |= stored.is_some_and(|[content_was, reasoning_was]| {
                    replaced(content_was, content) || replaced(reasoning_was, reasoning)
                });
            }
            let tokens = |tokens: Option<u64>| tokens.map(int).transpose();
            let model_tokens = |tokens: fn(&ModelMessage) -> u64| model.map(|model| int(tokens(model))).transpose();
            authored!(message, m => self.upsert_message.execute(params![
                &id[..],
                &turn_id[..],
                position as i64,
                model.is_some(),
                role_number(m.role),
                m.participant,
                micros(m.time_created),
                m.time_modified.map(micros),
                content,
                tokens(m.content_tokens)?,
                hash_column(&m.content_hash),
                m.moved,
                model.and_then(|model| model.provider.clone()),
                model.and_then(|model| model.model.clone()),
                reasoning,
                model_tokens(|model| model.completion_tokens)?,
                model_tokens(|model| model.reasoning_tokens)?,
                model.map_or(Column::Null, |model| hash_column(&model.reasoning_hash)),
                model.map(|model| model.content_duration),
                model.map(|model| model.reasoning_duration),
                model.and_then(|model| model.reply_received_time).map(micros),
                model.and_then(|model| model.finish_reason.clone()),
            ]))?;
            kept.push(id);
        }
        if existing {
            let stored = self.messages_of.query_map([&turn_id[..]], |row| row.get::<_, Vec<u8>>(0))?;
            let stale: Vec<Vec<u8>> = stored
                .filter(|id| match id {
                    Ok(id) => !kept.iter().any(|kept| kept[..] == id[..]),
                    Err(_) => true,
                })
                .collect::<rusqlite::Result<_>>()?;
            self.orphaning |= !stale.is_empty();
            for id in stale {
                self.delete_message.execute([id])?;
            }
        }
        Ok(())
    }
}

fn write_commit(tx: &Transaction, commit: &Commit) -> Done<bool> {
    let whole = commit.whole;
    if whole {
        insert_chat(tx, &commit.meta, &commit.state)?;
    }
    let mut texts = Texts::load(tx)?;
    let unsaved = &commit.unsaved;
    let mut copied = Vec::new();
    let mut records = tx.prepare("SELECT record FROM message WHERE id = ?1")?;
    for (copy, origin) in unsaved.copies() {
        let record = records.query_row([&uuid(origin)?[..]], |row| row.get::<_, Option<i64>>(0)).optional()?;
        if let Some(record) = record.flatten() {
            copied.push((uuid(copy)?, record));
        }
    }
    let mut rows = Rows::prepare(tx)?;
    let mut seq: i64 =
        if whole { 0 } else { tx.query_row("SELECT coalesce(max(seq) + 1, 0) FROM turn", [], |row| row.get(0))? };
    for turn in commit.turns.iter() {
        if whole || unsaved.is_appended(&turn.id) || !rows.update_turn(turn)? {
            rows.insert_turn(turn, seq)?;
            seq += 1;
        }
        rows.write_messages(tx, &mut texts, turn, !whole)?;
    }
    let mut orphaning = false;
    for (message, made_for, turn, snapshot) in &commit.records {
        let record = write_context_record(tx, &mut texts, made_for, turn, snapshot)?;
        let id = uuid(message)?;
        let stored: Option<Option<i64>> = records.query_row([&id[..]], |row| row.get(0)).optional()?;
        orphaning |= stored != Some(None);
        tx.execute("UPDATE message SET record = ?1 WHERE id = ?2", params![record, &id[..]])?;
    }
    for (copy, record) in copied {
        let sql = "UPDATE message SET record = ?2 WHERE id = ?1 AND record IS NULL";
        tx.execute(sql, params![&copy[..], record])?;
    }
    for id in &commit.removed {
        rows.delete(id)?;
    }
    orphaning |= rows.orphaning;
    drop(rows);
    if !whole {
        let bare = "NOT EXISTS (SELECT 1 FROM turn WHERE parent = ?1 OR first_turn = ?1 OR last_turn = ?1)";
        for id in unsaved.bare() {
            orphaning |= tx.execute(&format!("DELETE FROM message WHERE turn = ?1 AND {bare}"), [&uuid(id)?[..]])? > 0;
            tx.execute(&format!("DELETE FROM turn WHERE id = ?1 AND {bare}"), [&uuid(id)?[..]])?;
        }
        let named = (!unsaved.bare().is_empty()).then(|| participants(tx)).transpose()?;
        let named = named.map(|[personas, characters]| Meta { personas, characters, ..commit.meta.clone() });
        update_chat(tx, named.as_ref().unwrap_or(&commit.meta), &commit.state)?;
    }
    texts.finish(tx)?;
    Ok(orphaning || texts.orphaning)
}

fn participants(connection: &Connection) -> Done<[Vec<String>; 2]> {
    let sql = "SELECT m.role, m.participant FROM turn t JOIN message m ON m.turn = t.id ORDER BY t.seq, m.position";
    let mut statement = connection.prepare(sql)?;
    let mut found = statement.query([])?;
    let mut names: [Vec<String>; 2] = Default::default();
    while let Some(row) = found.next()? {
        let names = match role(row.get(0)?)? {
            Role::User => &mut names[0],
            Role::Assistant => &mut names[1],
            Role::System => continue,
        };
        let name: String = row.get(1)?;
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

pub(crate) fn commit(path: &Path, commit: &Commit) -> Result<bool> {
    let written = match commit.whole {
        true => create(path, |tx| write_commit(tx, commit)),
        false => update(path, |tx| write_commit(tx, commit)),
    };
    written.map_err(|fault| fault.at(path))
}

pub(crate) fn listing(path: &Path) -> Result<Meta> {
    let read = || -> Done<Meta> {
        let connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        check_version(&connection, path)?;
        let (meta, _) = read_chat(&connection)?;
        close(connection)?;
        Ok(meta)
    };
    read().map_err(|fault| fault.at(path))
}

pub(crate) fn rewrite_state(path: &Path, change: impl FnOnce(&mut State) -> bool) -> Result<Option<Meta>> {
    let rewritten = update(path, |tx| {
        check_version(tx, path)?;
        let (mut meta, mut state) = read_chat(tx)?;
        if !change(&mut state) {
            return Ok(None);
        }
        meta.persona.clone_from(&state.participants.persona.preset);
        meta.character.clone_from(&state.participants.character.preset);
        update_chat(tx, &meta, &state)?;
        Ok(Some(meta))
    });
    rewritten.map_err(|fault| fault.at(path))
}

fn free_pages(connection: &Connection) -> Done<()> {
    let mut vacuum = connection.prepare("PRAGMA incremental_vacuum")?;
    let mut freed = vacuum.query([])?;
    while freed.next()?.is_some() {}
    Ok(())
}

pub fn sweep(path: &Path, id: &str) -> Result<()> {
    let swept = || -> Done<_> {
        let mut connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = connection.transaction()?;
        let swept = sweep_chat_context(&tx)?;
        tx.commit()?;
        free_pages(&connection)?;
        close(connection)?;
        Ok(swept)
    };
    let swept = swept().map_err(|fault| fault.at(path))?;
    info!("Swept the context store of chat {id}: removed {swept}");
    Ok(())
}

pub(crate) fn vacuum(path: &Path) -> Result<()> {
    let vacuumed = || -> Done<()> {
        let connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        free_pages(&connection)?;
        close(connection)
    };
    vacuumed().map_err(|fault| fault.at(path))
}

const TURN_COLUMNS: &str =
    "seq, id, parent, label, enabled, time_created, time_modified, active, first_turn, last_turn, copy_of";

fn read_turn(row: &rusqlite::Row) -> Done<(i64, Vec<u8>, Turn)> {
    let id: Vec<u8> = row.get(1)?;
    let parent: Option<Vec<u8>> = row.get(2)?;
    let active: Option<i64> = row.get(7)?;
    let active = active.map(|active| usize::try_from(active).map_err(|_| corrupt("an active message")));
    let ends = [row.get::<_, Option<Vec<u8>>>(8)?, row.get::<_, Option<Vec<u8>>>(9)?];
    let shares = match ends {
        [Some(first), Some(last)] => Some(Stretch { first: id_text(&first)?, last: id_text(&last)? }),
        [None, None] => None,
        _ => return Err(corrupt("a link's stretch")),
    };
    let turn = Turn {
        id: id_text(&id)?,
        parent: parent.as_deref().map(id_text).transpose()?,
        label: row.get(3)?,
        enabled: row.get(4)?,
        time_created: time(row.get(5)?)?,
        time_modified: row.get::<_, Option<i64>>(6)?.map(time).transpose()?,
        active_message: active.transpose()?,
        alternates: Vec::new(),
        shares,
        copy_of: row.get::<_, Option<Vec<u8>>>(10)?.as_deref().map(id_text).transpose()?,
    };
    Ok((row.get(0)?, id, turn))
}

fn messages_sql(filter: &str) -> String {
    format!(
        "SELECT {}, r.size, r.dictionary, r.data FROM message m LEFT JOIN text r ON r.id = m.reasoning{filter}",
        MESSAGE_COLUMNS.split(", ").map(|column| format!("m.{column}")).collect::<Vec<_>>().join(", ")
    )
}

fn each_listed<P: rusqlite::ToSql>(
    connection: &Connection,
    sql: impl Fn(&str) -> String,
    keys: &[P],
    mut each: impl FnMut(&rusqlite::Row) -> Done<()>,
) -> Done<()> {
    for chunk in keys.chunks(CHUNK) {
        let sql = sql(&vec!["?"; chunk.len()].join(", "));
        let mut run = |statement: &mut Statement| -> Done<()> {
            let mut rows = statement.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                each(row)?;
            }
            Ok(())
        };
        match chunk.len() {
            CHUNK => run(&mut *connection.prepare_cached(&sql)?)?,
            _ => run(&mut connection.prepare(&sql)?)?,
        }
    }
    Ok(())
}

type Placed = Vec<Vec<(i64, Message)>>;

#[derive(Default)]
struct Messages {
    decoder: Decoder,
    shared: HashMap<i64, Arc<Text>>,
    unread: Vec<(usize, usize, i64)>,
    pending: Arc<Text>,
    read: usize,
}

impl Messages {
    fn gather(&mut self, connection: &Connection, row: &rusqlite::Row, placed: &mut Placed, slot: usize) -> Done<()> {
        let content = match row.get::<_, Option<i64>>(8)? {
            None => Arc::default(),
            Some(id) => match self.shared.get(&id) {
                Some(content) => Arc::clone(content),
                None => {
                    self.unread.push((slot, placed[slot].len(), id));
                    Arc::clone(&self.pending)
                }
            },
        };
        let message = self.read(connection, row, content)?;
        placed[slot].push(message);
        Ok(())
    }

    fn fill(&mut self, connection: &Connection, placed: &mut Placed) -> Done<()> {
        let mut ids: Vec<i64> = self.unread.iter().map(|&(.., id)| id).collect();
        ids.sort_unstable();
        ids.dedup();
        let (decoder, shared) = (&mut self.decoder, &mut self.shared);
        let sql = |marks: &str| format!("SELECT id, size, dictionary, data, hash FROM text WHERE id IN ({marks})");
        each_listed(connection, sql, &ids, |row| {
            let data: Vec<u8> = row.get(3)?;
            let text = decoder.text(connection, row.get(2)?, row.get(1)?, &data)?;
            let hash = row.get::<_, Vec<u8>>(4)?.try_into().map_err(|_| corrupt("a hash"))?;
            shared.insert(row.get(0)?, Arc::new(Text::hashed(text, hash)));
            Ok(())
        })?;
        for (slot, at, id) in self.unread.drain(..) {
            let content = self.shared.get(&id).ok_or_else(|| corrupt("a message's text"))?;
            authored!(&mut placed[slot][at].1, m => m.content = Arc::clone(content));
        }
        Ok(())
    }

    fn read(&mut self, connection: &Connection, row: &rusqlite::Row, content: Arc<Text>) -> Done<(i64, Message)> {
        self.read += 1;
        let reasoning = match row.get::<_, Option<i64>>(14)? {
            None => String::new(),
            Some(_) => {
                let data: Vec<u8> = row.get(24)?;
                self.decoder.text(connection, row.get(23)?, row.get(22)?, &data)?
            }
        };
        let id = id_text(&row.get::<_, Vec<u8>>(0)?)?;
        let role = role(row.get(4)?)?;
        let participant: String = row.get(5)?;
        let time_created = time(row.get(6)?)?;
        let time_modified = row.get::<_, Option<i64>>(7)?.map(time).transpose()?;
        let content_tokens = row.get::<_, Option<i64>>(9)?.map(|tokens| count(Some(tokens))).transpose()?;
        let content_hash = hash_text(row.get(10)?)?;
        let moved: bool = row.get(11)?;
        let message = match row.get::<_, bool>(3)? {
            false => Message::Human(HumanMessage {
                id,
                role,
                participant,
                time_created,
                time_modified,
                content,
                content_tokens,
                content_hash,
                moved,
            }),
            true => Message::Model(ModelMessage {
                id,
                role,
                participant,
                time_created,
                time_modified,
                content,
                content_tokens,
                content_hash,
                provider: row.get(12)?,
                model: row.get(13)?,
                reasoning,
                completion_tokens: count(row.get(15)?)?,
                reasoning_tokens: count(row.get(16)?)?,
                reasoning_hash: hash_text(row.get(17)?)?,
                content_duration: row.get::<_, Option<f64>>(18)?.unwrap_or_default(),
                reasoning_duration: row.get::<_, Option<f64>>(19)?.unwrap_or_default(),
                reply_received_time: row.get::<_, Option<i64>>(20)?.map(time).transpose()?,
                finish_reason: row.get(21)?,
                moved,
            }),
        };
        Ok((row.get(2)?, message))
    }
}

fn place_messages(turn: &mut Turn, mut messages: Vec<(i64, Message)>) -> Done<()> {
    if turn.shares.is_some() && (!messages.is_empty() || turn.active_message.is_some()) {
        return Err(corrupt("a link's stretch"));
    }
    messages.sort_by_key(|(position, _)| *position);
    let mut alternates = Vec::with_capacity(messages.len());
    alternates.extend(messages.into_iter().map(|(_, message)| message));
    turn.alternates = alternates;
    let valid = match turn.active_message {
        None => turn.alternates.is_empty(),
        Some(active) => active < turn.alternates.len(),
    };
    if !valid {
        return Err(corrupt("an active message"));
    }
    Ok(())
}

fn check_tree<T: Linked>(turns: &[T]) -> Done<()> {
    let at: HashMap<&str, usize> = turns.iter().enumerate().map(|(index, turn)| (turn.id(), index)).collect();
    check_parents(turns, &at)?;
    for turn in turns {
        let Some((first, last)) = turn.stretch() else {
            continue;
        };
        if !at.contains_key(first) {
            return Err(corrupt("a link's stretch"));
        }
        let mut walker = Walker::stretch(turn.id(), first, last);
        for _ in 0..=turns.len() {
            let Some(&id) = walker.next() else {
                break;
            };
            let node = &turns[*at.get(id).ok_or_else(|| corrupt("a link's stretch"))?];
            walker.visit(id, node.parent_id(), node.stretch());
        }
        if walker.next().is_some() || walker.broken() {
            return Err(corrupt("a link's stretch"));
        }
    }
    Ok(())
}

fn check_parents<T: Linked>(turns: &[T], at: &HashMap<&str, usize>) -> Done<()> {
    let mut rooted = vec![false; turns.len()];
    let mut chain = Vec::new();
    for (index, turn) in turns.iter().enumerate() {
        chain.push(index);
        let mut parent = turn.parent_id();
        while let Some(id) = parent {
            let next = *at.get(id).ok_or_else(|| corrupt("a turn's parent"))?;
            if rooted[next] {
                break;
            }
            if chain.len() > turns.len() {
                return Err(corrupt("a turn's parent"));
            }
            chain.push(next);
            parent = turns[next].parent_id();
        }
        for index in chain.drain(..) {
            rooted[index] = true;
        }
    }
    Ok(())
}

fn read_bundle(connection: &Connection) -> Done<Bundle> {
    let (meta, state) = read_chat(connection)?;
    let mut turns = Vec::new();
    let mut at: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut statement = connection.prepare(&format!("SELECT {TURN_COLUMNS} FROM turn ORDER BY seq"))?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let (_, id, turn) = read_turn(row)?;
        turns.push(turn);
        at.insert(id, turns.len() - 1);
    }
    let mut placed: Placed = (0..turns.len()).map(|_| Vec::with_capacity(1)).collect();
    let mut messages = Messages::default();
    let mut statement = connection.prepare(&messages_sql(""))?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let turn: Vec<u8> = row.get(1)?;
        let index = *at.get(&turn).ok_or_else(|| corrupt("a message's turn"))?;
        messages.gather(connection, row, &mut placed, index)?;
    }
    messages.fill(connection, &mut placed)?;
    for (turn, messages) in turns.iter_mut().zip(placed) {
        place_messages(turn, messages)?;
    }
    check_tree(&turns)?;
    if let Some(leaf) = &state.leaf
        && !turns.iter().any(|turn| &turn.id == leaf)
    {
        return Err(corrupt("the leaf"));
    }
    Ok(Bundle { meta, state, turns })
}

impl Bundle {
    pub fn open(path: &Path) -> Result<Bundle> {
        if !path.is_file() {
            return Err(Error::NotAChat { dir: path.to_owned() });
        }
        let read = || -> Done<Bundle> {
            let connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            check_version(&connection, path)?;
            let bundle = read_bundle(&connection)?;
            close(connection)?;
            Ok(bundle)
        };
        read().map_err(|fault| fault.at(path))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let created = create(path, |tx| {
            insert_chat(tx, &self.meta, &self.state)?;
            let mut texts = Texts::load(tx)?;
            let mut rows = Rows::prepare(tx)?;
            for (seq, turn) in (0..).zip(&self.turns) {
                rows.insert_turn(turn, seq)?;
                rows.write_messages(tx, &mut texts, turn, false)?;
            }
            drop(rows);
            texts.finish(tx)
        });
        created.map_err(|fault| fault.at(path))
    }
}

pub(crate) struct Batch {
    pub(crate) turns: Vec<Turn>,
    pub(crate) joins: Option<Joins>,
}

pub(crate) struct Read {
    pub(crate) path: Vec<(String, Option<String>, Option<Stretch>)>,
    pub(crate) order: Vec<Option<usize>>,
    pub(crate) at: Vec<usize>,
    pub(crate) branches: Vec<Turn>,
}

impl Read {
    pub(crate) fn links(&self) -> Vec<Shape<'_>> {
        let mut branches = self.branches.iter();
        (self.order.iter())
            .map(|slot| match slot {
                Some(at) => {
                    let (id, parent, stretch) = &self.path[*at];
                    let stretch = stretch.as_ref().map(|stretch| (stretch.first.as_str(), stretch.last.as_str()));
                    (id.as_str(), parent.as_deref(), stretch)
                }
                None => {
                    let turn = branches.next().expect("the order names each branch turn once");
                    (turn.id.as_str(), turn.parent.as_deref(), turn.stretch())
                }
            })
            .collect()
    }
}

type Walked = (i64, String, Option<String>, Option<Stretch>);

const CHUNK: usize = 8192;

const READER_CACHE: i64 = -65536;

pub(crate) struct Reader {
    path: PathBuf,
    connection: Connection,
    messages: Messages,
    leaf: Option<String>,
    walker: Walker<String>,
    linked: bool,
    positions: usize,
    joins: Option<Joins>,
    seen: HashSet<Vec<u8>>,
    after: i64,
    walked: Vec<Walked>,
    branches: Vec<(i64, Turn)>,
    pub(crate) total: usize,
}

struct Fetching<'a> {
    remembered: Remembered<'a>,
    connection: &'a Connection,
    fetched: HashMap<String, (Option<String>, Option<String>)>,
    climbs: HashMap<String, (Option<String>, String)>,
}

impl Joined for Fetching<'_> {
    type Error = Fault;

    fn position(&self, turn: &str) -> Option<usize> {
        self.remembered.position(turn)
    }

    fn reach(&mut self, from: &str, limit: usize) -> Done<Reached> {
        let (mut id, mut climbed, mut below) = (from.to_owned(), Vec::new(), None);
        let reached = loop {
            if self.remembered.held(&id).is_some() {
                break Some(id);
            }
            if let Some((reached, last)) = self.climbs.get(&id) {
                below = Some(last.clone());
                break reached.clone();
            }
            if climbed.len() > limit {
                return Err(self.endless());
            }
            let (parent, shared) = self.node(&id)?;
            below = Some(shared.unwrap_or_else(|| id.clone()));
            climbed.push(id);
            match parent {
                Some(parent) => id = parent,
                None => break None,
            }
        };
        let steps = climbed.len();
        if let Some(last) = below.as_ref() {
            for each in climbed {
                self.climbs.insert(each, (reached.clone(), last.clone()));
            }
        }
        let held = reached.as_deref().and_then(|reached| self.remembered.held(reached));
        Ok(Reached { held, below, steps })
    }

    fn endless(&self) -> Fault {
        corrupt("a link's stretch")
    }
}

impl Fetching<'_> {
    fn node(&mut self, id: &str) -> Done<(Option<String>, Option<String>)> {
        if let Some(known) = self.remembered.node(id) {
            return Ok(known);
        }
        if let Some(known) = self.fetched.get(id) {
            return Ok(known.clone());
        }
        let key = uuid(id).map_err(|_| corrupt("a link's stretch"))?;
        let sql = "SELECT parent, first_turn FROM turn WHERE id = ?1";
        let row = self.connection.query_row(sql, [&key[..]], |row| {
            Ok((row.get::<_, Option<Vec<u8>>>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
        });
        let (parent, first) = row.optional()?.ok_or_else(|| corrupt("a link's stretch"))?;
        let found = (parent.as_deref().map(id_text).transpose()?, first.as_deref().map(id_text).transpose()?);
        self.fetched.insert(id.to_owned(), found.clone());
        Ok(found)
    }
}

fn shape(id: &str, parent: &Option<String>, shares: &Option<Stretch>) -> Turn {
    Turn {
        id: id.to_owned(),
        parent: parent.clone(),
        label: None,
        enabled: true,
        time_created: Timestamp(jiff::Timestamp::UNIX_EPOCH),
        time_modified: None,
        active_message: None,
        alternates: Vec::new(),
        shares: shares.clone(),
        copy_of: None,
    }
}

impl Reader {
    pub(crate) fn open(path: &Path, rows: usize) -> Result<(Bundle, Reader)> {
        if !path.is_file() {
            return Err(Error::NotAChat { dir: path.to_owned() });
        }
        let open = || -> Done<(Bundle, Reader)> {
            let connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            connection.pragma_update(None, "cache_size", READER_CACHE)?;
            connection.execute_batch("BEGIN")?;
            check_version(&connection, path)?;
            let (meta, state) = read_chat(&connection)?;
            let total: i64 = connection.query_row("SELECT count(*) FROM turn", [], |row| row.get(0))?;
            if let Some(leaf) = &state.leaf {
                uuid(leaf).map_err(|_| corrupt("the leaf"))?;
            }
            let mut reader = Reader {
                path: path.to_owned(),
                connection,
                messages: Messages::default(),
                leaf: state.leaf.clone(),
                walker: Walker::chain(state.leaf.clone()),
                linked: false,
                positions: 0,
                joins: None,
                seen: HashSet::new(),
                after: -1,
                walked: Vec::new(),
                branches: Vec::new(),
                total: usize::try_from(total).map_err(|_| corrupt("a count"))?,
            };
            let turns = reader.path_turns(rows)?;
            Ok((Bundle { meta, state, turns }, reader))
        };
        open().map_err(|fault| fault.at(path))
    }

    pub(crate) fn read(&self) -> usize {
        self.walked.len() + self.branches.len()
    }

    pub(crate) fn positions(&self) -> usize {
        self.positions
    }

    pub(crate) fn path_read(&self) -> bool {
        self.linked
    }

    pub(crate) fn take_joins(&mut self) -> Option<Joins> {
        self.joins.take()
    }

    pub(crate) fn next(&mut self, count: usize) -> Result<Option<Batch>> {
        if self.path_read() {
            return Ok(None);
        }
        let turns = self.path_turns(count).map_err(|fault| fault.at(&self.path))?;
        Ok(Some(Batch { turns, joins: self.joins.take() }))
    }

    pub(crate) fn branches(&mut self, count: usize) -> Result<bool> {
        if self.read() >= self.total {
            return Ok(false);
        }
        let read = self.branch_turns(count).map_err(|fault| fault.at(&self.path))?;
        Ok(read > 0 && self.read() < self.total)
    }

    pub(crate) fn finish(self) -> Result<Read> {
        let Reader { path, connection, messages, walked, branches, .. } = self;
        let finish = || -> Done<Read> {
            let count: i64 = connection.query_row("SELECT count(*) FROM message", [], |row| row.get(0))?;
            if usize::try_from(count).ok() != Some(messages.read) {
                return Err(corrupt("a message's turn"));
            }
            let mut sorted: Vec<usize> = (0..walked.len()).collect();
            sorted.sort_unstable_by_key(|&at| walked[at].0);
            let mut seqs = branches.iter().map(|&(seq, _)| seq).peekable();
            let (mut order, mut at) = (Vec::with_capacity(walked.len() + branches.len()), vec![0; walked.len()]);
            for step in sorted {
                while seqs.next_if(|&seq| seq < walked[step].0).is_some() {
                    order.push(None);
                }
                at[step] = order.len();
                order.push(Some(step));
            }
            order.extend(seqs.map(|_| None));
            let path = walked.into_iter().map(|(_, id, parent, shares)| (id, parent, shares)).collect();
            let read = Read { path, order, at, branches: branches.into_iter().map(|(_, turn)| turn).collect() };
            check_tree(&read.links())?;
            Ok(read)
        };
        finish().map_err(|fault| fault.at(&path))
    }

    fn with_messages(&mut self, found: Vec<(i64, Vec<u8>, Turn)>) -> Done<Vec<(i64, Turn)>> {
        let mut placed: Placed = found.iter().map(|_| Vec::with_capacity(1)).collect();
        let owned = found.iter().filter(|(_, _, turn)| turn.shares.is_none());
        let ids: Vec<&[u8]> = owned.map(|(_, id, _)| &id[..]).collect();
        let slots: HashMap<&[u8], usize> = found.iter().enumerate().map(|(slot, (_, id, _))| (&id[..], slot)).collect();
        let (connection, messages) = (&self.connection, &mut self.messages);
        let sql = |marks: &str| messages_sql(&format!(" WHERE m.turn IN ({marks})"));
        each_listed(connection, sql, &ids, |row| {
            let turn = row.get_ref(1)?.as_blob().map_err(|_| corrupt("a message's turn"))?;
            let slot = *slots.get(turn).ok_or_else(|| corrupt("a message's turn"))?;
            messages.gather(connection, row, &mut placed, slot)
        })?;
        messages.fill(connection, &mut placed)?;
        let mut turns = Vec::with_capacity(found.len());
        for ((seq, _, mut turn), messages) in found.into_iter().zip(placed) {
            place_messages(&mut turn, messages)?;
            turns.push((seq, turn));
        }
        Ok(turns)
    }

    fn path_turns(&mut self, count: usize) -> Done<Vec<Turn>> {
        let mut found = Vec::new();
        let mut positions = 0;
        let mut statement = self.connection.prepare(&format!("SELECT {TURN_COLUMNS} FROM turn WHERE id = ?1"))?;
        while positions < count
            && let Some(id) = self.walker.next().cloned()
        {
            let what = if self.seen.is_empty() { "the leaf" } else { "a turn's parent" };
            let key = uuid(&id).map_err(|_| corrupt(what))?;
            let row = statement.query_row([&key[..]], |row| Ok(read_turn(row))).optional()?;
            let (seq, bytes, turn) = row.ok_or_else(|| corrupt(what))??;
            if !self.seen.insert(bytes.clone()) {
                return Err(corrupt("a turn's parent"));
            }
            let stretch = turn.shares.as_ref().map(|stretch| (stretch.first.clone(), stretch.last.clone()));
            self.walker.visit(turn.id.clone(), turn.parent.clone(), stretch);
            positions += usize::from(turn.shares.is_none());
            found.push((seq, bytes, turn));
        }
        drop(statement);
        if self.walker.broken() {
            return Err(corrupt("a link's stretch"));
        }
        self.positions += positions;
        found.reverse();
        let turns = self.with_messages(found)?;
        let walked = turns.iter().map(|(seq, turn)| (*seq, turn.id.clone(), turn.parent.clone(), turn.shares.clone()));
        self.walked.extend(walked);
        let mut turns: Vec<Turn> = turns.into_iter().map(|(_, turn)| turn).collect();
        if self.walker.next().is_none() && !self.linked {
            turns.extend(self.link_turns()?);
        }
        Ok(turns)
    }

    fn link_turns(&mut self) -> Done<Vec<Turn>> {
        let mut statement = self
            .connection
            .prepare(&format!("SELECT {TURN_COLUMNS} FROM turn WHERE first_turn IS NOT NULL ORDER BY seq"))?;
        let mut rows = statement.query([])?;
        let mut links = Vec::new();
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let (seq, bytes, turn) = read_turn(row)?;
            let stretch = turn.shares.clone().ok_or_else(|| corrupt("a link's stretch"))?;
            links.push((turn.id.clone(), stretch));
            if self.seen.insert(bytes) {
                self.walked.push((seq, turn.id.clone(), turn.parent.clone(), turn.shares.clone()));
                found.push(turn);
            }
        }
        drop(rows);
        drop(statement);
        let shapes: Vec<Turn> = self.walked.iter().map(|(_, id, parent, shares)| shape(id, parent, shares)).collect();
        let at: HashMap<String, usize> = (shapes.iter().enumerate()).map(|(at, turn)| (turn.id.clone(), at)).collect();
        let branch = Branch::walk(&shapes, &at, self.leaf.as_deref(), 0);
        let remembered = Remembered::new(&shapes, &at, &branch);
        let mut fetching =
            Fetching { remembered, connection: &self.connection, fetched: HashMap::new(), climbs: HashMap::new() };
        let mut joins = std::collections::BTreeMap::new();
        for (id, stretch) in links {
            if let Some(join) = walk::join(&stretch.first, &stretch.last, &mut fetching, self.total)? {
                joins.insert(id, join);
            }
        }
        self.joins = Some(Joins(joins));
        self.linked = true;
        Ok(found)
    }

    fn branch_turns(&mut self, count: usize) -> Done<usize> {
        let mut statement =
            self.connection.prepare(&format!("SELECT {TURN_COLUMNS} FROM turn WHERE seq > ?1 ORDER BY seq"))?;
        let mut rows = statement.query([self.after])?;
        let mut found = Vec::new();
        while found.len() < count
            && let Some(row) = rows.next()?
        {
            let (seq, id): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
            self.after = seq;
            if !self.seen.contains(&id) {
                found.push(read_turn(row)?);
            }
        }
        drop(rows);
        drop(statement);
        let turns = self.with_messages(found)?;
        let read = turns.len();
        self.branches.extend(turns);
        Ok(read)
    }
}

pub struct Database {
    path: PathBuf,
    connection: Connection,
    decoder: RefCell<Decoder>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Option<Database>> {
        if !path.is_file() {
            return Ok(None);
        }
        let connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|fault| fault.at(path))?;
        Ok(Some(Database { path: path.to_owned(), connection, decoder: RefCell::default() }))
    }

    fn done<T>(&self, done: Done<T>) -> Result<T> {
        done.map_err(|fault| fault.at(&self.path))
    }

    pub fn text(&self, hash: &str) -> Result<Option<String>> {
        if hash == EMPTY_HASH {
            return Ok(Some(String::new()));
        }
        let Some(key) = hash_bytes(hash) else {
            return Ok(None);
        };
        self.done((|| {
            let sql = "SELECT size, dictionary, data FROM text WHERE hash = ?1";
            let row = self.connection.query_row(sql, [&key[..]], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?, row.get::<_, Vec<u8>>(2)?))
            });
            let Some((size, dictionary, data)) = row.optional()? else {
                return Ok(None);
            };
            self.decoder.borrow_mut().text(&self.connection, dictionary, size, &data).map(Some)
        })())
    }

    pub fn items(&self, from: u64, to: u64) -> Result<Vec<(u64, Value)>> {
        self.done((|| {
            let sql = "SELECT seq, entry FROM item WHERE seq BETWEEN ?1 AND ?2 ORDER BY seq";
            let mut statement = self.connection.prepare(sql)?;
            let rows = statement.query_map([int(from)?, int(to)?], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)))?;
            let mut items = Vec::new();
            for row in rows {
                let (seq, entry): (i64, String) = row?;
                if let Ok(entry) = serde_json::from_str(&entry) {
                    items.push((count(Some(seq))?, entry));
                }
            }
            Ok(items)
        })())
    }

    pub fn record(&self, message_id: &str) -> Result<Option<Value>> {
        let Ok(id) = uuid(message_id) else {
            return Ok(None);
        };
        let sql = "SELECT r.data FROM message m JOIN record r ON r.id = m.record WHERE m.id = ?1";
        let data = self.connection.query_row(sql, [&id[..]], |row| row.get::<_, String>(0)).optional();
        let data = self.done(data.map_err(Fault::from))?;
        Ok(data.and_then(|data| serde_json::from_str(&data).ok()))
    }

    pub fn records(&self) -> Result<Vec<(i64, Value)>> {
        self.done((|| {
            let mut statement = self.connection.prepare("SELECT id, data FROM record ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
            let mut records = Vec::new();
            for row in rows {
                let (id, data) = row?;
                if let Ok(record) = serde_json::from_str(&data) {
                    records.push((id, record));
                }
            }
            Ok(records)
        })())
    }

    pub fn referenced(&self, id: i64, record: &Value) -> Result<bool> {
        self.done((|| {
            let made_for = record.get("message_id").and_then(Value::as_str).and_then(|message| uuid(message).ok());
            if let Some(message) = made_for {
                let sql = "SELECT 1 FROM message WHERE id = ?1 AND record = ?2";
                if self.connection.query_row(sql, params![&message[..], id], |_| Ok(())).optional()?.is_some() {
                    return Ok(true);
                }
            }
            let sql = "SELECT 1 FROM message WHERE record = ?1 LIMIT 1";
            Ok(self.connection.query_row(sql, [id], |_| Ok(())).optional()?.is_some())
        })())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::chat::{Chat, HumanMessage, ModelMessage, SettingsPatch};
    use crate::config::{Config, ProviderKey};
    use crate::context::{Plan, RequestType, Snapshot, Transcript, hash_context_content, sweep_chat_context};
    use crate::prompt::Inputs;

    const NOTHING: &str = "0 records, 0 items, 0 texts and 0 dictionaries";
    const ONE_TEXT: &str = "0 records, 0 items, 1 texts and 0 dictionaries";

    fn file(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/orphaning").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("chat.db")
    }

    fn saved(chat: &mut Chat, path: &Path, what: &str, expected: (bool, &str)) {
        let taken = chat.take_commit(path);
        let orphaning = commit(path, &taken).unwrap();
        chat.land_commit(&taken);
        let mut connection = Connection::open(path).unwrap();
        let tx = connection.transaction().unwrap();
        let swept = sweep_chat_context(&tx).unwrap().to_string();
        tx.commit().unwrap();
        assert_eq!((orphaning, swept.as_str()), expected, "{what}");
    }

    fn say(chat: &mut Chat, config: &Config, text: &str) -> String {
        let message = HumanMessage::new(chat, config, text.to_owned());
        let id = message.id.clone();
        chat.register_turn(Turn::new(Message::Human(message)));
        id
    }

    fn reply(chat: &mut Chat, config: &Config, text: &str) -> String {
        let prompt = prompt(chat, config);
        let mut message = ModelMessage::new(chat, config);
        message.content = Arc::new(text.into());
        let id = message.id.clone();
        chat.register_turn(Turn::new(Message::Model(message)));
        chat.keep_snapshot(&id, prompt);
        id
    }

    fn prompt(chat: &Chat, config: &Config) -> Snapshot {
        let inputs = Inputs::freeze(chat, config).unwrap();
        let transcript = Transcript::new(chat, None, None);
        let mut snapshot =
            Snapshot::frame((chat, &transcript), config, inputs, None, RequestType::Completion, None).unwrap();
        let mut candidates = std::mem::take(&mut snapshot.plan.candidates);
        candidates.extend((0..transcript.len()).map(|index| transcript.candidate(index)));
        snapshot.plan = Plan::new(candidates);
        snapshot
    }

    #[test]
    fn a_save_calls_for_a_scan_only_when_it_can_leave_rows_that_nothing_holds() {
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = SettingsPatch { connection_provider: Some(ProviderKey::all().next()), ..Default::default() };
        chat.update_settings(&mut config, &provider).unwrap();
        let path = file("changes");
        let hello = say(&mut chat, &config, "Hello.");
        let answer = reply(&mut chat, &config, "Hi.");
        saved(&mut chat, &path, "a new chat with a recorded reply", (false, NOTHING));
        let more = say(&mut chat, &config, "More.");
        saved(&mut chat, &path, "an appended turn", (false, NOTHING));
        assert!(chat.stamp_message(&hello, 2, hash_context_content("Hello.")));
        saved(&mut chat, &path, "a token stamp", (false, NOTHING));
        let turn = |chat: &Chat, message: &str| chat.message_turn(message).unwrap().id.clone();
        let (answered, added) = (turn(&chat, &answer), turn(&chat, &more));
        chat.edit_reasoning(&answered, &answer, "Hmm.".to_owned()).unwrap();
        saved(&mut chat, &path, "reasoning where there was none", (false, NOTHING));
        chat.edit_reasoning(&answered, &answer, "Aha.".to_owned()).unwrap();
        saved(&mut chat, &path, "reasoning replaced", (true, ONE_TEXT));
        chat.edit_message(&config, &added, &more, "Less.").unwrap();
        saved(&mut chat, &path, "a saved message edited", (true, ONE_TEXT));
        let other = Message::Human(HumanMessage::new(&chat, &config, "Other.".to_owned()));
        *chat.find_message_mut(&added, &more).unwrap().1 = other;
        saved(&mut chat, &path, "a saved message replaced", (true, ONE_TEXT));
        chat.keep_snapshot(&answer, prompt(&chat, &config));
        saved(&mut chat, &path, "a reply recorded again", (true, "1 records, 0 items, 0 texts and 0 dictionaries"));
        let draft = say(&mut chat, &config, "Draft.");
        reply(&mut chat, &config, "Noted.");
        let drafted = turn(&chat, &draft);
        chat.edit_message(&config, &drafted, &draft, "Final.").unwrap();
        saved(&mut chat, &path, "a prompt naming a message as it was before its first save", (true, ONE_TEXT));

        let mut long = Chat::new(None);
        let path = file("dictionary");
        let dictionaries = || -> i64 {
            Connection::open(&path).unwrap().query_row("SELECT count(*) FROM dictionary", [], |row| row.get(0)).unwrap()
        };
        for (seeds, trained, expected) in [(0..240, 1, (false, NOTHING)), (240..480, 2, (true, NOTHING))] {
            for seed in seeds {
                let words: Vec<String> =
                    (0..1200_u64).map(|n| (seed * 7919 + n * 104_729 % 1_000_003).to_string()).collect();
                say(&mut long, &config, &words.join(" "));
            }
            saved(&mut long, &path, &format!("a save that trains dictionary {trained}"), expected);
            assert_eq!(dictionaries(), trained);
        }
    }
}
