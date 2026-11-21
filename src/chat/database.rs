use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use log::{info, warn};
use rusqlite::types::{FromSql, Value as Column};
use rusqlite::{Connection, OptionalExtension, Params, Row, Statement, Transaction, params, params_from_iter};
use serde_json::Value;
use uuid::Uuid;
use xxhash_rust::xxh3::xxh3_128;
use zstd::bulk::{Compressor, Decompressor};

use super::records::{self, RecordRows, write_record};
use super::unsaved::Commit;
use super::{
    Bundle, Error, Hash, Message, Meta, ModelReply, Result, Role, SWIPE_LIMIT, State, Text, Timestamp, Timing, Turn,
    parse_state, state_to_string, token_count,
};
use crate::storage::{Name, Stamp, Storage};

const SCHEMA: &str = "
CREATE TABLE chat (
    id BLOB NOT NULL,
    name TEXT,
    time_created INTEGER NOT NULL,
    time_modified INTEGER,
    duration INTEGER NOT NULL,
    turn_count INTEGER NOT NULL,
    excerpt TEXT NOT NULL,
    persona TEXT NOT NULL,
    character TEXT NOT NULL,
    state TEXT NOT NULL,
    text_size INTEGER NOT NULL,
    draft TEXT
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
    id BLOB PRIMARY KEY,
    position INTEGER NOT NULL,
    hidden INTEGER NOT NULL,
    time_created INTEGER NOT NULL,
    time_modified INTEGER,
    active INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX turn_position ON turn (position);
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
    generation_duration REAL,
    reply_received_time INTEGER,
    record INTEGER,
    greeting INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX message_turn ON message (turn);
CREATE TABLE record (id INTEGER PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE item (seq INTEGER PRIMARY KEY, key BLOB NOT NULL, entry TEXT NOT NULL);
CREATE INDEX item_key ON item (key);
CREATE TABLE input (seq INTEGER PRIMARY KEY, text INTEGER NOT NULL UNIQUE);
";

const CHAT_COLUMNS: &str =
    "id, name, time_created, time_modified, duration, turn_count, excerpt, persona, character, state";

const MESSAGE_COLUMNS: &str = "id, turn, position, generated, role, participant, time_created, time_modified, \
                               content, content_tokens, content_hash, moved, provider, model, reasoning, \
                               completion_tokens, reasoning_tokens, reasoning_hash, generation_duration, \
                               reply_received_time, greeting";

pub(crate) const VERSION: i64 = 12;

const LEVEL: i32 = 3;
pub(crate) const FIRST_DICTIONARY: i64 = 2 * 1024 * 1024;
const DICTIONARY_SIZE: usize = 112 * 1024;
const SAMPLES: i64 = 20_000;
const EMPTY_HASH: &str = "99aa06d3014798d86001c324468d497f";

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Chat(#[from] Error),
}

pub(crate) type Done<T> = std::result::Result<T, Fault>;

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

pub(crate) fn default_name(time_created: Timestamp, id: &str) -> String {
    let group = id.split('-').next().unwrap_or(id);
    format!("{}_{group}", time_created.jiff().strftime("%Y-%m-%d_%H-%M-%SZ"))
}

pub(crate) fn uuid(id: &str) -> Done<[u8; 16]> {
    match Uuid::try_parse(id) {
        Ok(uuid) if uuid.to_string() == id => Ok(uuid.into_bytes()),
        _ => Err(Error::InvalidId { id: id.to_owned() }.into()),
    }
}

fn required_id(row: &Row, column: usize, what: &str) -> Done<Uuid> {
    let bytes = row.get_ref(column)?.as_blob().map_err(|_| corrupt(what))?;
    Uuid::from_slice(bytes).map_err(|_| corrupt(what))
}

fn time(micros: i64) -> Done<Timestamp> {
    Timestamp::from_microsecond(micros).ok_or_else(|| corrupt("a time"))
}

fn int(value: u64) -> Done<i64> {
    i64::try_from(value).map_err(|_| corrupt("a count"))
}

fn count(value: Option<i64>) -> Done<u64> {
    u64::try_from(value.unwrap_or(0)).map_err(|_| corrupt("a count"))
}

fn tokens(value: Option<i64>) -> Done<u32> {
    count(value).map(token_count)
}

pub(super) fn each_row(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    mut each: impl FnMut(&Row) -> Done<()>,
) -> Done<()> {
    let mut statement = connection.prepare(sql)?;
    let mut found = statement.query(params)?;
    while let Some(row) = found.next()? {
        each(row)?;
    }
    Ok(())
}

fn rows<T>(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    mut read: impl FnMut(&Row) -> Done<T>,
) -> Done<Vec<T>> {
    let mut found = Vec::new();
    each_row(connection, sql, params, |row| {
        found.push(read(row)?);
        Ok(())
    })?;
    Ok(found)
}

pub(super) fn pairs<T: FromSql>(connection: &Connection, sql: &str, params: impl Params) -> Done<Vec<(i64, T)>> {
    rows(connection, sql, params, |row| Ok((row.get(0)?, row.get(1)?)))
}

fn query_one<T>(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    read: impl FnOnce(&Row) -> Done<T>,
) -> Done<Option<T>> {
    let mut statement = connection.prepare(sql)?;
    let mut found = statement.query(params)?;
    found.next()?.map(read).transpose()
}

pub fn hash(text: &str) -> Hash {
    xxh3_128(text.as_bytes()).to_be_bytes()
}

pub(crate) fn hash_bytes(hex: impl AsRef<str>) -> Option<Hash> {
    let hex = hex.as_ref();
    let lowercase = hex.len() == 32 && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    lowercase.then(|| u128::from_str_radix(hex, 16).ok()).flatten().map(u128::to_be_bytes)
}

pub(crate) fn hex(hash: &Hash) -> String {
    format!("{:032x}", u128::from_be_bytes(*hash))
}

fn hash_column(hash: Option<Hash>) -> Column {
    hash.map_or(Column::Null, |bytes| Column::Blob(bytes.to_vec()))
}

fn stored_hash(column: Column) -> Done<Option<Hash>> {
    match column {
        Column::Null => Ok(None),
        Column::Blob(bytes) => Hash::try_from(bytes).map(Some).map_err(|_| corrupt("a hash")),
        Column::Text(_) | Column::Integer(_) | Column::Real(_) => Err(corrupt("a hash")),
    }
}

fn role(number: i64) -> Done<Role> {
    u8::try_from(number).ok().and_then(Role::from_repr).ok_or_else(|| corrupt("a role"))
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

fn taken() -> Fault {
    Fault::Io(io::Error::new(io::ErrorKind::AlreadyExists, "another chat's file has this name"))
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
        let mut index = 0;
        each_row(connection, "SELECT size, dictionary, data FROM text ORDER BY id", [], |row| {
            if index % stride == 0 {
                let data: Vec<u8> = row.get(2)?;
                samples.push(decoder.decompress(connection, row.get(1)?, row.get(0)?, &data)?);
            }
            index += 1;
            Ok(())
        })?;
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
}

fn chat_values(meta: &Meta, state: &State) -> Done<Vec<Column>> {
    let optional = |time: Option<Timestamp>| time.map_or(Column::Null, |time| Column::Integer(time.as_microsecond()));
    Ok(vec![
        Column::Blob(uuid(&meta.id)?.to_vec()),
        meta.name.clone().map_or(Column::Null, Column::Text),
        Column::Integer(meta.time_created.as_microsecond()),
        optional(meta.time_modified),
        Column::Integer(int(meta.duration)?),
        Column::Integer(int(meta.turn_count)?),
        Column::Text(meta.last_message_excerpt.clone()),
        Column::Text(meta.persona.clone()),
        Column::Text(meta.character.clone()),
        Column::Text(state_to_string(state)),
    ])
}

fn read_draft(connection: &Connection) -> Done<String> {
    let draft: Option<String> = connection.query_row("SELECT draft FROM chat", [], |row| row.get(0))?;
    Ok(draft.unwrap_or_default())
}

fn read_inputs(connection: &Connection) -> Done<Vec<String>> {
    let mut decoder = Decoder::default();
    let sql = "SELECT t.size, t.dictionary, t.data FROM input i JOIN text t ON t.id = i.text ORDER BY i.seq DESC";
    rows(connection, sql, [], |row| {
        let data: Vec<u8> = row.get(2)?;
        decoder.text(connection, row.get(1)?, row.get(0)?, &data)
    })
}

fn read_chat(connection: &Connection) -> Done<(Meta, State)> {
    let read = |row: &Row| {
        let meta = Meta {
            id: required_id(row, 0, "an id")?.to_string(),
            name: row.get(1)?,
            time_created: time(row.get(2)?)?,
            time_modified: row.get::<_, Option<i64>>(3)?.map(time).transpose()?,
            duration: count(row.get(4)?)?,
            turn_count: count(row.get(5)?)?,
            last_message_excerpt: row.get(6)?,
            persona: row.get(7)?,
            character: row.get(8)?,
        };
        Ok((meta, parse_state(&row.get::<_, String>(9)?)?))
    };
    query_one(connection, &format!("SELECT {CHAT_COLUMNS} FROM chat"), [], read)?.ok_or_else(|| corrupt("the chat"))
}

static INSERT_TURN: LazyLock<String> =
    LazyLock::new(|| format!("INSERT OR REPLACE INTO turn ({TURN_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"));

const UPDATE_TURN: &str =
    "UPDATE turn SET hidden = ?2, time_created = ?3, time_modified = ?4, active = ?5 WHERE id = ?1";

static UPSERT_MESSAGE: LazyLock<String> = LazyLock::new(|| {
    let numbered = (1..=21).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
    let updates: Vec<String> =
        MESSAGE_COLUMNS.split(", ").skip(1).map(|column| format!("{column} = excluded.{column}")).collect();
    format!(
        "INSERT INTO message ({MESSAGE_COLUMNS}) VALUES ({numbered}) ON CONFLICT (id) DO UPDATE SET {}",
        updates.join(", ")
    )
});

fn turn_values(turn: &Turn) -> Vec<Column> {
    vec![
        Column::Blob(turn.id.as_bytes().to_vec()),
        Column::Integer(i64::from(turn.hidden)),
        Column::Integer(turn.time_created.as_microsecond()),
        turn.time_modified.map_or(Column::Null, |time| Column::Integer(time.as_microsecond())),
        Column::Integer(i64::from(turn.active_message)),
    ]
}

fn positions(tx: &Transaction, placed: Vec<Uuid>, whole: bool) -> Done<HashMap<Uuid, i64>> {
    let mut held = Vec::with_capacity(placed.len());
    let mut next = 0;
    if !whole {
        let mut stored = tx.prepare_cached("SELECT position FROM turn WHERE id = ?1")?;
        for id in &placed {
            held.extend(stored.query_row([id.as_bytes()], |row| row.get::<_, i64>(0)).optional()?);
        }
        next = tx.query_row("SELECT coalesce(max(position) + 1, 0) FROM turn", [], |row| row.get(0))?;
    }
    let fresh = i64::try_from(placed.len() - held.len()).map_err(|_| corrupt("a count"))?;
    held.extend(next..next + fresh);
    held.sort_unstable();
    Ok(placed.into_iter().zip(held).collect())
}

fn write_messages(connection: &Connection, texts: &mut Texts, turn: &Turn, existing: bool) -> Done<bool> {
    let turn_id = *turn.id.as_bytes();
    let mut kept = Vec::new();
    let mut orphaning = false;
    for (position, message) in turn.alternates.iter().enumerate() {
        let id = *message.id.as_bytes();
        let content = texts.put_hashed(connection, &message.content, message.content.hash())?;
        let model = message.reply.as_deref();
        let reasoning = model.map(|model| texts.put_hashed(connection, &model.reasoning, model.reasoning.hash()));
        let reasoning = reasoning.transpose()?.flatten();
        if existing {
            let stored = connection
                .prepare_cached("SELECT content, reasoning FROM message WHERE id = ?1")?
                .query_row([&id[..]], |row| Ok([row.get(0)?, row.get(1)?]))
                .optional()?;
            let replaced = |was: Option<i64>, now: Option<i64>| was.is_some_and(|was| Some(was) != now);
            orphaning |= stored.is_some_and(|[content_was, reasoning_was]| {
                replaced(content_was, content) || replaced(reasoning_was, reasoning)
            });
        }
        let model_tokens = |tokens: fn(&ModelReply) -> u32| model.map(|model| i64::from(tokens(model)));
        connection.prepare_cached(&UPSERT_MESSAGE)?.execute(params![
            &id[..],
            &turn_id[..],
            position as i64,
            model.is_some(),
            message.role as i64,
            message.participant,
            message.time_created.as_microsecond(),
            message.time_modified.map(Timestamp::as_microsecond),
            content,
            message.content_tokens.map(i64::from),
            hash_column(message.content_hash),
            message.moved,
            model.and_then(|model| model.provider.clone()),
            model.and_then(|model| model.model.clone()),
            reasoning,
            model_tokens(|model| model.completion_tokens),
            model_tokens(|model| model.reasoning_tokens),
            model.map_or(Column::Null, |model| hash_column(model.reasoning_hash)),
            model.map(|model| model.timing.generation_duration),
            model.and_then(|model| model.timing.reply_received_time).map(Timestamp::as_microsecond),
            message.greeting,
        ])?;
        kept.push(id);
    }
    if existing {
        let mut messages_of = connection.prepare_cached("SELECT id FROM message WHERE turn = ?1")?;
        let stored = messages_of.query_map([&turn_id[..]], |row| row.get::<_, Vec<u8>>(0))?;
        let stale: Vec<Vec<u8>> = stored
            .filter(|id| match id {
                Ok(id) => !kept.iter().any(|kept| kept[..] == id[..]),
                Err(_) => true,
            })
            .collect::<rusqlite::Result<_>>()?;
        orphaning |= !stale.is_empty();
        for id in stale {
            connection.prepare_cached("DELETE FROM message WHERE id = ?1")?.execute([id])?;
        }
    }
    Ok(orphaning)
}

fn write_commit(
    tx: &Transaction,
    commit: &Commit,
    copied: impl Iterator<Item = Done<(Uuid, RecordRows)>>,
) -> Done<bool> {
    let whole = commit.whole;
    if whole {
        let sql =
            format!("INSERT INTO chat ({CHAT_COLUMNS}, text_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)");
        tx.execute(&sql, params_from_iter(chat_values(&commit.meta, &commit.state)?))?;
    } else if tx.query_row("SELECT id FROM chat", [], |row| row.get::<_, Vec<u8>>(0))? != uuid(&commit.meta.id)? {
        return Err(taken());
    }
    let mut texts = Texts::load(tx)?;
    let placed = commit.turns.iter().filter(|turn| whole || commit.unsaved.is_placed(turn.id));
    let positions = positions(tx, placed.map(|turn| turn.id).collect(), whole)?;
    let mut orphaning = false;
    for turn in commit.turns.iter() {
        match positions.get(&turn.id) {
            Some(&position) => {
                let values = std::iter::once(Column::Integer(position)).chain(turn_values(turn));
                tx.prepare_cached(&INSERT_TURN)?.execute(params_from_iter(values))?
            }
            None => tx.prepare_cached(UPDATE_TURN)?.execute(params_from_iter(turn_values(turn)))?,
        };
        orphaning |= write_messages(tx, &mut texts, turn, !whole)?;
    }
    let mut records = tx.prepare("SELECT record FROM message WHERE id = ?1")?;
    let held = commit.records.iter().map(|(message, snapshot)| Ok((*message, snapshot.record_rows(*message))));
    for recorded in held.chain(copied) {
        let (message, rows) = recorded?;
        let record = write_record(tx, &mut texts, rows)?;
        let id = message.as_bytes();
        let stored: Option<Option<i64>> = records.query_row([id], |row| row.get(0)).optional()?;
        orphaning |= stored != Some(None);
        tx.execute("UPDATE message SET record = ?1 WHERE id = ?2", params![record, &id[..]])?;
    }
    for &id in commit.unsaved.removed() {
        orphaning |= tx.prepare_cached("DELETE FROM message WHERE turn = ?1")?.execute([id.as_bytes()])? > 0;
        tx.prepare_cached("DELETE FROM turn WHERE id = ?1")?.execute([id.as_bytes()])?;
    }
    if !whole {
        let assignments: Vec<String> =
            CHAT_COLUMNS.split(", ").enumerate().map(|(index, column)| format!("{column} = ?{}", index + 1)).collect();
        let sql = format!("UPDATE chat SET {}", assignments.join(", "));
        tx.execute(&sql, params_from_iter(chat_values(&commit.meta, &commit.state)?))?;
    }
    for input in commit.inputs.iter().rev() {
        let text = texts.put_hashed(tx, input, hash(input))?;
        tx.execute("INSERT OR REPLACE INTO input (text) VALUES (?1)", [text])?;
    }
    let past = "DELETE FROM input WHERE seq <= (SELECT seq FROM input ORDER BY seq DESC LIMIT 1 OFFSET ?1)";
    orphaning |= tx.execute(past, [commit.input_count as i64])? > 0;
    let draft = Some(commit.draft.as_str()).filter(|draft| !draft.is_empty());
    tx.execute("UPDATE chat SET text_size = ?1, draft = ?2", params![texts.size, draft])?;
    Ok(orphaning || texts.orphaning)
}

fn free_pages(connection: &Connection) -> Done<()> {
    let mut vacuum = connection.prepare("PRAGMA incremental_vacuum")?;
    let mut freed = vacuum.query([])?;
    while freed.next()?.is_some() {}
    Ok(())
}

#[derive(Clone)]
pub struct Store {
    storage: Arc<dyn Storage>,
    name: String,
}

impl Store {
    pub fn new(storage: &Arc<dyn Storage>, name: &str) -> Store {
        Store { storage: Arc::clone(storage), name: name.to_owned() }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn stored(&self) -> bool {
        self.storage.exists(Name::Chat(&self.name))
    }

    pub(crate) fn stamp(&self) -> Stamp {
        self.storage.stamp(Name::Chat(&self.name))
    }

    fn path(&self) -> PathBuf {
        self.storage.place(Name::Chat(&self.name))
    }

    fn done<T>(&self, done: Done<T>) -> Result<T> {
        done.map_err(|fault| fault.at(&self.path()))
    }

    fn connect(&self) -> Done<Connection> {
        let connection = self.storage.connect(Name::Chat(&self.name))?;
        connection.busy_timeout(Duration::from_secs(5))?;
        Ok(connection)
    }

    fn create<T>(&self, write: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
        if self.stored() {
            return Err(taken());
        }
        let mut value = None;
        self.storage.publish(
            Name::Chat(&self.name),
            Box::new(|mut connection| {
                connection.pragma_update(None, "auto_vacuum", 2)?;
                connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
                let tx = connection.transaction()?;
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "user_version", VERSION)?;
                value = Some(write(&tx)?);
                tx.commit()?;
                close(connection)
            }),
        )?;
        Ok(value.expect("a published chat was built"))
    }

    fn update<T>(&self, write: impl FnOnce(&Transaction) -> Done<T>) -> Done<T> {
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        let value = write(&tx)?;
        tx.commit()?;
        close(connection)?;
        Ok(value)
    }

    pub(crate) fn commit(&self, commit: &Commit) -> Result<bool> {
        self.done(if commit.whole {
            self.create(|tx| write_commit(tx, commit, std::iter::empty()))
        } else {
            self.update(|tx| write_commit(tx, commit, std::iter::empty()))
        })
    }

    pub(crate) fn fork(&self, commit: &Commit, from: &Store) -> Result<()> {
        let records = from.records()?;
        if let Some(records) = &records {
            from.done(records.connection.execute_batch("BEGIN").map_err(Fault::from))?;
        }
        let held: HashSet<Uuid> = commit.records.iter().map(|(message, _)| *message).collect();
        let replies = (commit.turns.iter().flat_map(|turn| &turn.alternates))
            .filter(|message| message.reply.is_some() && !held.contains(&message.id));
        let copied = records.as_ref().map(|records| {
            replies.filter_map(|message| {
                let rows = records.rows(message.id).transpose()?;
                Some(rows.map(|rows| (message.id, rows)).map_err(Fault::from))
            })
        });
        self.done(self.create(|tx| write_commit(tx, commit, copied.into_iter().flatten()))).map(drop)
    }

    fn read<T>(&self, read: impl FnOnce(&Connection) -> Done<T>) -> Result<T> {
        self.done((|| {
            let connection = self.connect()?;
            check_version(&connection, &self.path())?;
            let value = read(&connection)?;
            close(connection)?;
            Ok(value)
        })())
    }

    pub(crate) fn listing(&self) -> Result<Meta> {
        self.read(|connection| Ok(read_chat(connection)?.0))
    }

    pub(crate) fn rename(&self, name: &str) -> Result<Meta> {
        self.done(self.update(|tx| {
            check_version(tx, &self.path())?;
            tx.execute("UPDATE chat SET name = ?1", [name])?;
            Ok(read_chat(tx)?.0)
        }))
    }

    pub fn sweep(&self, id: &str) -> Result<()> {
        let swept = self.done((|| {
            let mut connection = self.connect()?;
            let tx = connection.transaction()?;
            let swept = records::sweep(&tx)?;
            tx.commit()?;
            free_pages(&connection)?;
            close(connection)?;
            Ok(swept)
        })())?;
        info!("Swept the context store of chat {id}: removed {swept}");
        Ok(())
    }

    pub(crate) fn vacuum(&self) -> Result<()> {
        self.done((|| {
            let connection = self.connect()?;
            free_pages(&connection)?;
            close(connection)
        })())
    }

    fn check_stored(&self) -> Result<()> {
        if self.stored() { Ok(()) } else { Err(Error::NotAChat { dir: self.path() }) }
    }

    pub fn open(&self) -> Result<Bundle> {
        self.check_stored()?;
        self.read(read_bundle)
    }

    pub(crate) fn reader(&self, rows: usize) -> Result<(Bundle, Reader)> {
        self.check_stored()?;
        self.done((|| {
            let connection = self.connect()?;
            connection.pragma_update(None, "cache_size", READER_CACHE)?;
            connection.execute_batch("BEGIN")?;
            check_version(&connection, &self.path())?;
            let (meta, state) = read_chat(&connection)?;
            let draft = read_draft(&connection)?;
            let inputs = read_inputs(&connection)?;
            let total: i64 = connection.query_row("SELECT count(*) FROM turn", [], |row| row.get(0))?;
            let mut reader = Reader {
                store: self.clone(),
                connection,
                messages: Messages::default(),
                before: i64::MAX,
                read: 0,
                total: usize::try_from(total).map_err(|_| corrupt("a count"))?,
            };
            let turns = if reader.total > 0 { reader.turns(rows)? } else { Vec::new() };
            Ok((Bundle { meta, state, turns, draft, inputs }, reader))
        })())
    }

    pub fn records(&self) -> Result<Option<Records>> {
        if !self.stored() {
            return Ok(None);
        }
        let connection = self.done(self.connect())?;
        Ok(Some(Records { store: self.clone(), connection, decoder: RefCell::default() }))
    }
}

const TURN_COLUMNS: &str = "position, id, hidden, time_created, time_modified, active";

fn read_turn(row: &Row) -> Done<(i64, Turn)> {
    let active = u16::try_from(row.get::<_, i64>(5)?).map_err(|_| corrupt("an active message"))?;
    let turn = Turn {
        id: required_id(row, 1, "an id")?,
        hidden: row.get(2)?,
        time_created: time(row.get(3)?)?,
        time_modified: row.get::<_, Option<i64>>(4)?.map(time).transpose()?,
        active_message: active,
        alternates: Vec::new(),
    };
    Ok((row.get(0)?, turn))
}

fn messages_sql(filter: &str) -> String {
    format!(
        "SELECT {}, r.size, r.dictionary, r.data, r.hash FROM message m LEFT JOIN text r ON r.id = m.reasoning{filter}",
        MESSAGE_COLUMNS.split(", ").map(|column| format!("m.{column}")).collect::<Vec<_>>().join(", ")
    )
}

fn each_listed<P: rusqlite::ToSql>(
    connection: &Connection,
    sql: impl Fn(&str) -> String,
    keys: &[P],
    mut each: impl FnMut(&Row) -> Done<()>,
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

fn stored_text(decoder: &mut Decoder, connection: &Connection, row: &Row, size: usize) -> Done<Arc<Text>> {
    let data: Vec<u8> = row.get(size + 2)?;
    let text = decoder.text(connection, row.get(size + 1)?, row.get(size)?, &data)?;
    let hash = row.get::<_, Vec<u8>>(size + 3)?.try_into().map_err(|_| corrupt("a hash"))?;
    Ok(Arc::new(Text::hashed(text, hash)))
}

#[derive(Default)]
struct Messages {
    decoder: Decoder,
    shared: HashMap<i64, Arc<Text>>,
    names: hashbrown::HashSet<Arc<str>>,
    unread: Vec<(usize, usize, i64)>,
    pending: Arc<Text>,
    read: usize,
}

impl Messages {
    fn gather(&mut self, connection: &Connection, row: &Row, placed: &mut Placed, slot: usize) -> Done<()> {
        let content = match row.get::<_, Option<i64>>(8)? {
            None => Arc::default(),
            Some(id) => {
                if let Some(content) = self.shared.get(&id) {
                    Arc::clone(content)
                } else {
                    self.unread.push((slot, placed[slot].len(), id));
                    Arc::clone(&self.pending)
                }
            }
        };
        let message = self.read(connection, row, content)?;
        placed[slot].push(message);
        Ok(())
    }

    fn fill(&mut self, connection: &Connection, placed: &mut Placed) -> Done<()> {
        let mut ids: Vec<i64> = self.unread.iter().map(|&(.., id)| id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|id| !self.shared.contains_key(id));
        let (decoder, shared) = (&mut self.decoder, &mut self.shared);
        let sql = |marks: &str| format!("SELECT id, size, dictionary, data, hash FROM text WHERE id IN ({marks})");
        each_listed(connection, sql, &ids, |row| {
            shared.insert(row.get(0)?, stored_text(decoder, connection, row, 1)?);
            Ok(())
        })?;
        for (slot, at, id) in self.unread.drain(..) {
            let content = self.shared.get(&id).ok_or_else(|| corrupt("a message's text"))?;
            placed[slot][at].1.content = Arc::clone(content);
        }
        Ok(())
    }

    fn name(&mut self, name: &str) -> Arc<str> {
        Arc::clone(self.names.get_or_insert_with(name, |name| Arc::from(name)))
    }

    fn optional_name(&mut self, row: &Row, column: usize) -> Done<Option<Arc<str>>> {
        let name = row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)?;
        Ok(name.map(|name| self.name(name)))
    }

    fn reasoning(&mut self, connection: &Connection, row: &Row) -> Done<Arc<Text>> {
        let Some(id) = row.get::<_, Option<i64>>(14)? else {
            return Ok(Text::empty());
        };
        if let Some(reasoning) = self.shared.get(&id) {
            return Ok(Arc::clone(reasoning));
        }
        let reasoning = stored_text(&mut self.decoder, connection, row, 21)?;
        self.shared.insert(id, Arc::clone(&reasoning));
        Ok(reasoning)
    }

    fn read(&mut self, connection: &Connection, row: &Row, content: Arc<Text>) -> Done<(i64, Message)> {
        self.read += 1;
        let message = Message {
            id: required_id(row, 0, "an id")?,
            role: role(row.get(4)?)?,
            participant: self.name(row.get_ref(5)?.as_str().map_err(rusqlite::Error::from)?),
            time_created: time(row.get(6)?)?,
            time_modified: row.get::<_, Option<i64>>(7)?.map(time).transpose()?,
            content,
            content_tokens: row.get::<_, Option<i64>>(9)?.map(|count| tokens(Some(count))).transpose()?,
            content_hash: stored_hash(row.get(10)?)?,
            moved: row.get(11)?,
            greeting: row.get(20)?,
            reply: if row.get(3)? {
                Some(Box::new(ModelReply {
                    provider: self.optional_name(row, 12)?,
                    model: self.optional_name(row, 13)?,
                    reasoning: self.reasoning(connection, row)?,
                    completion_tokens: tokens(row.get(15)?)?,
                    reasoning_tokens: tokens(row.get(16)?)?,
                    reasoning_hash: stored_hash(row.get(17)?)?,
                    timing: Timing {
                        generation_duration: row.get::<_, Option<f64>>(18)?.unwrap_or_default(),
                        reply_received_time: row.get::<_, Option<i64>>(19)?.map(time).transpose()?,
                    },
                }))
            } else {
                None
            },
        };
        Ok((row.get(2)?, message))
    }
}

fn place_messages(turn: &mut Turn, mut messages: Vec<(i64, Message)>) -> Done<()> {
    if messages.len() > SWIPE_LIMIT {
        return Err(corrupt("a turn's message count"));
    }
    messages.sort_by_key(|(position, _)| *position);
    let mut alternates = Vec::with_capacity(messages.len());
    alternates.extend(messages.into_iter().map(|(_, message)| message));
    turn.alternates = alternates;
    if usize::from(turn.active_message) >= turn.alternates.len() {
        return Err(corrupt("an active message"));
    }
    Ok(())
}

fn read_bundle(connection: &Connection) -> Done<Bundle> {
    let (meta, state) = read_chat(connection)?;
    let mut turns = Vec::new();
    let mut at: HashMap<Uuid, usize> = HashMap::new();
    each_row(connection, &format!("SELECT {TURN_COLUMNS} FROM turn ORDER BY position"), [], |row| {
        let (_, turn) = read_turn(row)?;
        at.insert(turn.id, turns.len());
        turns.push(turn);
        Ok(())
    })?;
    let mut placed: Placed = (0..turns.len()).map(|_| Vec::with_capacity(1)).collect();
    let mut messages = Messages::default();
    each_row(connection, &messages_sql(""), [], |row| {
        let turn = required_id(row, 1, "a message's turn")?;
        let index = *at.get(&turn).ok_or_else(|| corrupt("a message's turn"))?;
        messages.gather(connection, row, &mut placed, index)
    })?;
    messages.fill(connection, &mut placed)?;
    for (turn, messages) in turns.iter_mut().zip(placed) {
        place_messages(turn, messages)?;
    }
    let turns = turns.into_iter().map(Arc::new).collect();
    Ok(Bundle { meta, state, turns, draft: read_draft(connection)?, inputs: read_inputs(connection)? })
}

const CHUNK: usize = 8192;

const READER_CACHE: i64 = -65536;

pub(crate) struct Reader {
    store: Store,
    connection: Connection,
    messages: Messages,
    before: i64,
    read: usize,
    pub(crate) total: usize,
}

impl Reader {
    pub(crate) fn read(&self) -> usize {
        self.read
    }

    pub(crate) fn next(&mut self, count: usize) -> Result<Option<Vec<Arc<Turn>>>> {
        if self.read >= self.total {
            return Ok(None);
        }
        let turns = self.turns(count);
        self.store.done(turns).map(Some)
    }

    pub(crate) fn finish(self) -> Result<()> {
        let Reader { store, connection, messages, .. } = self;
        store.done((|| {
            let count: i64 = connection.query_row("SELECT count(*) FROM message", [], |row| row.get(0))?;
            if usize::try_from(count).ok() != Some(messages.read) {
                return Err(corrupt("a message's turn"));
            }
            Ok(())
        })())
    }

    fn turns(&mut self, count: usize) -> Done<Vec<Arc<Turn>>> {
        let sql = format!("SELECT {TURN_COLUMNS} FROM turn WHERE position < ?1 ORDER BY position DESC LIMIT ?2");
        let limit = i64::try_from(count).unwrap_or(i64::MAX);
        let mut found = rows(&self.connection, &sql, params![self.before, limit], read_turn)?;
        self.before = found.last().ok_or_else(|| corrupt("a turn's position"))?.0;
        found.reverse();
        let mut placed: Placed = found.iter().map(|_| Vec::with_capacity(1)).collect();
        let ids: Vec<&[u8]> = found.iter().map(|(_, turn)| &turn.id.as_bytes()[..]).collect();
        let slots: HashMap<Uuid, usize> = found.iter().enumerate().map(|(slot, (_, turn))| (turn.id, slot)).collect();
        let (connection, messages) = (&self.connection, &mut self.messages);
        let sql = |marks: &str| messages_sql(&format!(" WHERE m.turn IN ({marks})"));
        each_listed(connection, sql, &ids, |row| {
            let turn = required_id(row, 1, "a message's turn")?;
            let slot = *slots.get(&turn).ok_or_else(|| corrupt("a message's turn"))?;
            messages.gather(connection, row, &mut placed, slot)
        })?;
        messages.fill(connection, &mut placed)?;
        let mut turns = Vec::with_capacity(found.len());
        for ((_, mut turn), messages) in found.into_iter().zip(placed) {
            place_messages(&mut turn, messages)?;
            turns.push(Arc::new(turn));
        }
        self.read += turns.len();
        Ok(turns)
    }
}

pub struct Records {
    store: Store,
    connection: Connection,
    decoder: RefCell<Decoder>,
}

impl Records {
    pub fn text(&self, hash: &str) -> Result<Option<String>> {
        if hash == EMPTY_HASH {
            return Ok(Some(String::new()));
        }
        let Some(key) = hash_bytes(hash) else {
            return Ok(None);
        };
        let sql = "SELECT size, dictionary, data FROM text WHERE hash = ?1";
        self.store.done(query_one(&self.connection, sql, [&key[..]], |row| {
            let data: Vec<u8> = row.get(2)?;
            self.decoder.borrow_mut().text(&self.connection, row.get(1)?, row.get(0)?, &data)
        }))
    }

    pub fn items(&self, from: u64, to: u64) -> Result<Vec<(u64, Value)>> {
        let sql = "SELECT seq, entry FROM item WHERE seq BETWEEN ?1 AND ?2 ORDER BY seq";
        let found = self.store.done((|| pairs::<String>(&self.connection, sql, [int(from)?, int(to)?]))())?;
        let parsed = found.into_iter().filter_map(|(seq, entry)| Some((seq, serde_json::from_str(&entry).ok()?)));
        self.store.done(parsed.map(|(seq, entry)| Ok((count(Some(seq))?, entry))).collect())
    }

    pub fn record(&self, message_id: Uuid) -> Result<Option<Value>> {
        let sql = "SELECT r.data FROM message m JOIN record r ON r.id = m.record WHERE m.id = ?1";
        let data = self.connection.query_row(sql, [message_id.as_bytes()], |row| row.get::<_, String>(0)).optional();
        let data = self.store.done(data.map_err(Fault::from))?;
        Ok(data.and_then(|data| serde_json::from_str(&data).ok()))
    }

    pub fn recorded_messages(&self) -> Result<HashSet<Uuid>> {
        let sql = "SELECT id FROM message WHERE record IS NOT NULL";
        let ids = rows(&self.connection, sql, [], |row| required_id(row, 0, "a message id"));
        self.store.done(ids.map(HashSet::from_iter))
    }

    pub fn records(&self) -> Result<Vec<(i64, Value)>> {
        let found =
            self.store.done(pairs::<String>(&self.connection, "SELECT id, data FROM record ORDER BY id", []))?;
        Ok(found.into_iter().filter_map(|(id, data)| Some((id, serde_json::from_str(&data).ok()?))).collect())
    }

    pub fn referenced(&self, id: i64, record: &Value) -> Result<bool> {
        self.store.done((|| {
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
    use super::*;
    use crate::chat::{Chat, Message, Patch, SettingsPatch};
    use crate::config::{Config, GenerationType, ProviderKey};
    use crate::context::{LoreRolls, Plan, Snapshot, Transcript};
    use crate::prompt::{Inputs, Macros};

    const NOTHING: &str = "0 records, 0 items, 0 texts and 0 dictionaries";
    const ONE_TEXT: &str = "0 records, 0 items, 1 texts and 0 dictionaries";

    #[test]
    fn a_save_calls_for_a_scan_only_when_a_change_can_leave_rows_that_nothing_holds() {
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider =
            SettingsPatch { connection_provider: Patch::from(ProviderKey::all().next()), ..Default::default() };
        chat.update_settings(&mut config, &provider).unwrap();
        let (memory, store) = crate::support::scratch::stored();
        let saved = |chat: &mut Chat, what: &str, expected: (bool, &str)| {
            let taken = chat.take_commit(&store);
            let orphaning = store.commit(&taken).unwrap();
            chat.land_commit(&taken);
            let mut connection = memory.connection(store.name());
            let tx = connection.transaction().unwrap();
            let swept = records::sweep(&tx).unwrap().to_string();
            tx.commit().unwrap();
            assert_eq!((orphaning, swept.as_str()), expected, "{what}");
        };
        let say = |chat: &mut Chat, text: &str| {
            let message = Message::human(chat, &config, text.to_owned());
            let id = message.id;
            chat.register_turn(Turn::new(message));
            id
        };
        let prompt = |chat: &Chat| {
            let inputs = Inputs::freeze(chat, &config).unwrap();
            let transcript = Transcript::new(chat, None, None);
            let macros = Macros::new(&inputs.persona, &inputs.character);
            let framed = (chat, &transcript, &macros);
            let rolls = LoreRolls::default();
            let mut snapshot =
                Snapshot::frame(framed, &config, inputs, None, (GenerationType::Send, None), rolls).unwrap();
            let mut candidates = std::mem::take(&mut snapshot.plan.candidates);
            candidates.extend((0..transcript.len()).map(|index| transcript.candidate(index)));
            snapshot.plan = Plan::new(candidates);
            snapshot
        };
        let reply = |chat: &mut Chat, text: &str| {
            let prompt = prompt(chat);
            let mut message = Message::model(chat, &config);
            message.content = Arc::new(text.into());
            let id = message.id;
            chat.register_turn(Turn::new(message));
            chat.keep_snapshot(id, prompt);
            id
        };
        let hello = say(&mut chat, "Hello.");
        let answer = reply(&mut chat, "Hi.");
        saved(&mut chat, "a new chat with a recorded reply", (false, NOTHING));
        let more = say(&mut chat, "More.");
        saved(&mut chat, "an appended turn", (false, NOTHING));
        let turn = |chat: &Chat, message: Uuid| chat.message_turn(message).unwrap().id;
        let stamp = HashMap::from([((turn(&chat, hello), hello), (2, hash("Hello.")))]);
        assert!(chat.stamp_content_tokens(&stamp));
        saved(&mut chat, "a token stamp", (false, NOTHING));
        let (answered, added) = (turn(&chat, answer), turn(&chat, more));
        let rewrite = |chat: &mut Chat, turn: Uuid, change: &mut dyn FnMut(&mut Message)| {
            let index = chat.turns.iter().position(|said| said.id == turn).unwrap();
            change(&mut chat.turn_mut(index).alternates[0]);
            chat.unsaved.change(turn);
        };
        let think = |chat: &mut Chat, text: &str| {
            rewrite(chat, answered, &mut |message| message.reply_mut().reasoning = Arc::new(text.into()));
        };
        think(&mut chat, "Hmm.");
        saved(&mut chat, "reasoning where there was none", (false, NOTHING));
        think(&mut chat, "Aha.");
        saved(&mut chat, "reasoning replaced", (true, ONE_TEXT));
        chat.edit_message(&config, added, more, "Less.").unwrap();
        saved(&mut chat, "a saved message edited", (true, ONE_TEXT));
        let other = Message::human(&chat, &config, "Other.".to_owned());
        rewrite(&mut chat, added, &mut |message| *message = other.clone());
        saved(&mut chat, "a saved message replaced", (true, ONE_TEXT));
        chat.keep_snapshot(answer, prompt(&chat));
        saved(&mut chat, "a reply recorded again", (true, "1 records, 0 items, 0 texts and 0 dictionaries"));
        let draft = say(&mut chat, "Draft.");
        reply(&mut chat, "Noted.");
        let drafted = turn(&chat, draft);
        chat.edit_message(&config, drafted, draft, "Final.").unwrap();
        saved(&mut chat, "a prompt naming a message as it was before its first save", (true, ONE_TEXT));
        chat.keep_input("Typed.", 1);
        saved(&mut chat, "an input kept", (false, NOTHING));
        chat.keep_input("Retyped.", 1);
        saved(&mut chat, "an input past the limit", (true, ONE_TEXT));
    }
}
