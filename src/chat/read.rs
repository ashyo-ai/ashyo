//! Reading: parse each file and validate it against its shape.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use super::domain::valid_label;
use super::{
    Bundle, Error, HumanMessage, Message, Meta, ModelMessage, Overrides, ParticipantSelection,
    Participants, Prompt, Result, Role, SamplerSelection, Samplers, Selection, State,
    TemplateSelection, Timestamp, Turn,
};

const META_KEYS: &[&str] = &[
    "kind",
    "id",
    "name",
    "time_created",
    "time_modified",
    "time_saved",
    "duration",
    "turn_count",
    "last_message_excerpt",
    "persona",
    "personas",
    "character",
    "characters",
];
/// The settings part of `state.json`, which is also the shape of the config's chat defaults.
const SETTINGS_KEYS: &[&str] = &["connection", "samplers", "prompt", "participants"];
const SELECTION_KEYS: &[&str] = &["preset", "overrides"];
const SAMPLERS_KEYS: &[&str] = &["chat_completions", "text_completions"];
const SAMPLER_SELECTION_KEYS: &[&str] = &["preset", "overrides", "hidden_groups"];
const PROMPT_KEYS: &[&str] = &["system_prompt", "context_template", "instruct_template"];
const TEMPLATE_SELECTION_KEYS: &[&str] = &["preset"];
const PARTICIPANTS_KEYS: &[&str] = &["persona", "character"];
const TURN_KEYS: &[&str] = &[
    "kind",
    "id",
    "parent",
    "label",
    "enabled",
    "time_created",
    "time_modified",
    "active_message",
    "alternates",
];
const MESSAGE_KEYS: &[&str] = &[
    "id",
    "role",
    "participant",
    "time_created",
    "time_modified",
    "content",
    "content_tokens",
    "content_hash",
    "generated",
];
const MODEL_KEYS: &[&str] = &[
    "provider",
    "model",
    "reasoning",
    "completion_tokens",
    "reasoning_tokens",
    "reasoning_hash",
    "content_duration",
    "reasoning_duration",
    "reply_received_time",
    "finish_reason",
];

fn invalid(path: String) -> Error {
    Error::InvalidValue { path }
}

/// A JSON object being read, with its path.
struct Object<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Object<'a> {
    /// `value` as an object; a key outside `known` is an error.
    fn new(value: &'a Value, path: String, known: &[&[&str]]) -> Result<Self> {
        let map = value.as_object().ok_or_else(|| invalid(path.clone()))?;
        let object = Object { map, path };
        if let Some(key) = map
            .keys()
            .find(|key| !known.iter().any(|keys| keys.contains(&key.as_str())))
        {
            return Err(Error::UnknownKey {
                path: object.path(key),
            });
        }
        Ok(object)
    }

    fn path(&self, key: &str) -> String {
        format!("{}.{key}", self.path)
    }

    fn get(&self, key: &str) -> Result<&'a Value> {
        self.map.get(key).ok_or_else(|| Error::MissingKey {
            path: self.path(key),
        })
    }

    /// The value at `key` through `decode`, which rejects a wrong type or value.
    fn decode<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<T> {
        decode(self.get(key)?).ok_or_else(|| invalid(self.path(key)))
    }

    /// The value at `key` through `decode`, or `None` for null.
    fn nullable<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Result<Option<T>> {
        match self.get(key)? {
            Value::Null => Ok(None),
            value => decode(value)
                .map(Some)
                .ok_or_else(|| invalid(self.path(key))),
        }
    }

    /// The value at `key` through `decode`, or `None` when the key is absent; a written value,
    /// null included, must decode.
    fn optional<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Result<Option<T>> {
        match self.map.get(key) {
            None => Ok(None),
            Some(value) => decode(value)
                .map(Some)
                .ok_or_else(|| invalid(self.path(key))),
        }
    }

    fn object(&self, key: &str, known: &[&str]) -> Result<Object<'a>> {
        Object::new(self.get(key)?, self.path(key), &[known])
    }

    fn array(&self, key: &str) -> Result<&'a Vec<Value>> {
        self.decode(key, Value::as_array)
    }

    fn kind(&self, kind: &str) -> Result<()> {
        self.decode("kind", |value| (value.as_str() == Some(kind)).then_some(()))
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn timestamp(value: &Value) -> Option<Timestamp> {
    value.as_str().and_then(Timestamp::parse)
}

fn overrides(value: &Value) -> Option<Overrides> {
    value.as_object().cloned()
}

/// An array of strings, each passing `valid`; the path names the offending element.
fn strings(object: &Object<'_>, key: &str, valid: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    object
        .array(key)?
        .iter()
        .enumerate()
        .map(|(index, element)| {
            element
                .as_str()
                .filter(|text| valid(text))
                .map(str::to_owned)
                .ok_or_else(|| invalid(format!("{}[{index}]", object.path(key))))
        })
        .collect()
}

fn parse_json(text: &str, path: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|source| Error::Parse {
        path: path.to_owned(),
        source,
    })
}

fn meta(value: &Value) -> Result<Meta> {
    let object = Object::new(value, "meta".to_owned(), &[META_KEYS])?;
    object.kind("meta")?;
    Ok(Meta {
        id: object.decode("id", string)?,
        name: object.nullable("name", string)?,
        time_created: object.decode("time_created", timestamp)?,
        time_modified: object.nullable("time_modified", timestamp)?,
        time_saved: object.nullable("time_saved", timestamp)?,
        duration: object.decode("duration", Value::as_u64)?,
        turn_count: object.decode("turn_count", Value::as_u64)?,
        last_message_excerpt: object.decode("last_message_excerpt", string)?,
        persona: object.decode("persona", string)?,
        personas: strings(&object, "personas", |_| true)?,
        character: object.decode("character", string)?,
        characters: strings(&object, "characters", |_| true)?,
    })
}

fn selection(object: &Object<'_>, key: &str) -> Result<Selection> {
    let object = object.object(key, SELECTION_KEYS)?;
    Ok(Selection {
        preset: object.nullable("preset", string)?,
        overrides: object.decode("overrides", overrides)?,
    })
}

fn sampler_selection(object: &Object<'_>, key: &str) -> Result<SamplerSelection> {
    let object = object.object(key, SAMPLER_SELECTION_KEYS)?;
    Ok(SamplerSelection {
        preset: object.nullable("preset", string)?,
        overrides: object.decode("overrides", overrides)?,
        hidden_groups: strings(&object, "hidden_groups", |group| !group.is_empty())?,
    })
}

fn template_selection(object: &Object<'_>, key: &str) -> Result<TemplateSelection> {
    let object = object.object(key, TEMPLATE_SELECTION_KEYS)?;
    Ok(TemplateSelection {
        preset: object.nullable("preset", string)?,
    })
}

fn participant_selection(object: &Object<'_>, key: &str) -> Result<ParticipantSelection> {
    let object = object.object(key, SELECTION_KEYS)?;
    Ok(ParticipantSelection {
        preset: object.decode("preset", string)?,
        overrides: object.decode("overrides", overrides)?,
    })
}

fn state(value: &Value) -> Result<State> {
    let object = Object::new(
        value,
        "state".to_owned(),
        &[&["kind"], SETTINGS_KEYS, &["leaf"]],
    )?;
    object.kind("state")?;
    let leaf = object.optional("leaf", string)?;
    settings(&object, leaf)
}

/// The settings `object` holds, its selections and their overrides, with `leaf`.
fn settings(object: &Object<'_>, leaf: Option<String>) -> Result<State> {
    let connection = selection(object, "connection")?;
    let samplers = object.object("samplers", SAMPLERS_KEYS)?;
    let samplers = Samplers {
        chat_completions: sampler_selection(&samplers, "chat_completions")?,
        text_completions: sampler_selection(&samplers, "text_completions")?,
    };
    let prompt = object.object("prompt", PROMPT_KEYS)?;
    let prompt = Prompt {
        system_prompt: selection(&prompt, "system_prompt")?,
        context_template: template_selection(&prompt, "context_template")?,
        instruct_template: template_selection(&prompt, "instruct_template")?,
    };
    let participants = object.object("participants", PARTICIPANTS_KEYS)?;
    let participants = Participants {
        persona: participant_selection(&participants, "persona")?,
        character: participant_selection(&participants, "character")?,
    };
    Ok(State {
        connection,
        samplers,
        prompt,
        participants,
        leaf,
    })
}

/// Read `value` as the settings part of a state, at `path`: its selections and their
/// overrides, every key required and none other allowed, validated as `state.json` is. The
/// state has no leaf.
pub(crate) fn parse_settings(value: &Value, path: &str) -> Result<State> {
    settings(
        &Object::new(value, path.to_owned(), &[SETTINGS_KEYS])?,
        None,
    )
}

fn role(value: &Value) -> Option<Role> {
    match value.as_str()? {
        "user" => Some(Role::User),
        "assistant" => Some(Role::Assistant),
        _ => None,
    }
}

/// A message: a model message when `generated` is true, whose fields are known keys only then,
/// else a human message.
fn message(value: &Value, path: String) -> Result<Message> {
    let object = Object::new(value, path, &[MESSAGE_KEYS, MODEL_KEYS])?;
    let generated = object.decode("generated", Value::as_bool)?;
    let object = if generated {
        object
    } else {
        Object::new(value, object.path, &[MESSAGE_KEYS])?
    };
    let id = object.decode("id", string)?;
    let role = object.decode("role", role)?;
    let participant = object.decode("participant", string)?;
    let time_created = object.decode("time_created", timestamp)?;
    let time_modified = object.nullable("time_modified", timestamp)?;
    let content = object.decode("content", string)?;
    let content_tokens = object.nullable("content_tokens", Value::as_u64)?;
    let content_hash = object.nullable("content_hash", string)?;
    if !generated {
        return Ok(Message::Human(HumanMessage {
            id,
            role,
            participant,
            time_created,
            time_modified,
            content,
            content_tokens,
            content_hash,
        }));
    }
    Ok(Message::Model(ModelMessage {
        id,
        role,
        participant,
        time_created,
        time_modified,
        content,
        content_tokens,
        content_hash,
        provider: object.nullable("provider", string)?,
        model: object.nullable("model", string)?,
        reasoning: object.decode("reasoning", string)?,
        completion_tokens: object.decode("completion_tokens", Value::as_u64)?,
        reasoning_tokens: object.decode("reasoning_tokens", Value::as_u64)?,
        reasoning_hash: object.nullable("reasoning_hash", string)?,
        content_duration: object.decode("content_duration", Value::as_f64)?,
        reasoning_duration: object.decode("reasoning_duration", Value::as_f64)?,
        reply_received_time: object.nullable("reply_received_time", timestamp)?,
        finish_reason: object.nullable("finish_reason", string)?,
    }))
}

fn turn(value: &Value, path: String) -> Result<Turn> {
    let object = Object::new(value, path, &[TURN_KEYS])?;
    object.kind("turn")?;
    let id = object.decode("id", string)?;
    let parent = object.optional("parent", string)?;
    let label = object.optional("label", |value| {
        value
            .as_str()
            .filter(|label| valid_label(label))
            .map(str::to_owned)
    })?;
    let enabled = object.decode("enabled", Value::as_bool)?;
    let time_created = object.decode("time_created", timestamp)?;
    let time_modified = object.nullable("time_modified", timestamp)?;
    let active_message = object.get("active_message")?;
    let alternates_path = object.path("alternates");
    let alternates = object
        .array("alternates")?
        .iter()
        .enumerate()
        .map(|(index, element)| message(element, format!("{alternates_path}[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    let active_message = match active_message {
        Value::Null if alternates.is_empty() => None,
        value => Some(
            value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|&index| index < alternates.len())
                .ok_or_else(|| invalid(object.path("active_message")))?,
        ),
    };
    Ok(Turn {
        id,
        parent,
        label,
        enabled,
        time_created,
        time_modified,
        active_message,
        alternates,
    })
}

/// Parse the text of `meta.json`.
pub fn parse_meta(text: &str) -> Result<Meta> {
    meta(&parse_json(text, "meta")?)
}

/// Parse the text of `state.json`.
pub fn parse_state(text: &str) -> Result<State> {
    state(&parse_json(text, "state")?)
}

/// Parse the text of `messages.jsonl`, one turn per line. Every parent must name a turn of the
/// file, and no turn may hang below itself.
pub fn parse_messages(text: &str) -> Result<Vec<Turn>> {
    let turns = text
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let path = format!("messages[{index}]");
            turn(&parse_json(line, &path)?, path)
        })
        .collect::<Result<Vec<_>>>()?;
    check_tree(&turns)?;
    Ok(turns)
}

/// Refuse a parent naming no turn of `turns`, or one whose ancestors lead back to its turn.
fn check_tree(turns: &[Turn]) -> Result<()> {
    let parents: HashMap<&str, Option<&str>> = (turns.iter())
        .map(|turn| (turn.id.as_str(), turn.parent.as_deref()))
        .collect();
    let mut rooted: HashSet<&str> = HashSet::new();
    for (index, turn) in turns.iter().enumerate() {
        let mut chain = vec![turn.id.as_str()];
        let mut parent = turn.parent.as_deref();
        while let Some(id) = parent.filter(|id| !rooted.contains(id)) {
            match parents.get(id) {
                Some(&next) if chain.len() <= turns.len() => {
                    chain.push(id);
                    parent = next;
                }
                _ => return Err(invalid(format!("messages[{index}].parent"))),
            }
        }
        rooted.extend(chain);
    }
    Ok(())
}

fn read_file(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

impl Bundle {
    /// Read the bundle in `dir`.
    pub fn read(dir: &Path) -> Result<Bundle> {
        let meta = read_file(&dir.join("meta.json"))?.ok_or_else(|| Error::NotAChat {
            dir: dir.to_owned(),
        })?;
        let required = |name: &str| {
            let path = dir.join(name);
            read_file(&path)?.ok_or(Error::MissingFile { path })
        };
        let state = required("state.json")?;
        let messages = required("messages.jsonl")?;
        let bundle = Bundle {
            meta: parse_meta(&meta)?,
            state: parse_state(&state)?,
            turns: parse_messages(&messages)?,
        };
        if let Some(leaf) = &bundle.state.leaf
            && !bundle.turns.iter().any(|turn| &turn.id == leaf)
        {
            return Err(invalid("state.leaf".to_owned()));
        }
        Ok(bundle)
    }
}
