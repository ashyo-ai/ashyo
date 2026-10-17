use serde_json::{Map, Value};
use uuid::Uuid;

use super::{
    Error, Overrides, ParticipantSelection, Participants, Prompt, Result, SamplerSelection, Samplers, Selection, State,
    TemplateSelection, TreeViewKind,
};
use crate::config::Refusal;

const SETTINGS_KEYS: &[&str] = &["connection", "samplers", "prompt", "participants"];
const SELECTION_KEYS: &[&str] = &["preset", "overrides"];
const SAMPLERS_KEYS: &[&str] = &["chat_completions", "text_completions"];
const PROMPT_KEYS: &[&str] = &["system_prompt", "context_template", "instruct_template"];
const TEMPLATE_SELECTION_KEYS: &[&str] = &["preset"];
const PARTICIPANTS_KEYS: &[&str] = &["persona", "character"];

fn invalid(path: String) -> Error {
    Error::InvalidValue { path, reason: Refusal::WrongType }
}

struct Object<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Object<'a> {
    fn new(value: &'a Value, path: String, known: &[&[&str]]) -> Result<Self> {
        let map = value.as_object().ok_or_else(|| invalid(path.clone()))?;
        let object = Object { map, path };
        if let Some(key) = map.keys().find(|key| !known.iter().any(|keys| keys.contains(&key.as_str()))) {
            return Err(Error::UnknownKey { path: object.path(key) });
        }
        Ok(object)
    }

    fn path(&self, key: &str) -> String {
        format!("{}.{key}", self.path)
    }

    fn get(&self, key: &str) -> Result<&'a Value> {
        self.map.get(key).ok_or_else(|| Error::MissingKey { path: self.path(key) })
    }

    fn decode<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<T> {
        decode(self.get(key)?).ok_or_else(|| invalid(self.path(key)))
    }

    fn nullable<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>> {
        match self.get(key)? {
            Value::Null => Ok(None),
            value => decode(value).map(Some).ok_or_else(|| invalid(self.path(key))),
        }
    }

    fn optional<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>> {
        match self.map.get(key) {
            None => Ok(None),
            Some(value) => decode(value).map(Some).ok_or_else(|| invalid(self.path(key))),
        }
    }

    fn object(&self, key: &str, known: &[&str]) -> Result<Object<'a>> {
        Object::new(self.get(key)?, self.path(key), &[known])
    }

    fn kind(&self, kind: &str) -> Result<()> {
        self.decode("kind", |value| (value.as_str() == Some(kind)).then_some(()))
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn leaf(value: &Value) -> Option<Uuid> {
    super::database::uuid(value.as_str()?).ok().map(Uuid::from_bytes)
}

fn overrides(value: &Value) -> Option<Overrides> {
    value.as_object().cloned()
}

fn parse_json(text: &str, path: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| Error::Parse { path: path.to_owned(), error })
}

fn selection(object: &Object<'_>, key: &str) -> Result<Selection> {
    let object = object.object(key, SELECTION_KEYS)?;
    Ok(Selection { preset: object.nullable("preset", string)?, overrides: object.decode("overrides", overrides)? })
}

fn sampler_selection(object: &Object<'_>, key: &str) -> Result<SamplerSelection> {
    let Selection { preset, overrides } = selection(object, key)?;
    Ok(SamplerSelection { preset, overrides })
}

fn template_selection(object: &Object<'_>, key: &str) -> Result<TemplateSelection> {
    let object = object.object(key, TEMPLATE_SELECTION_KEYS)?;
    Ok(TemplateSelection { preset: object.nullable("preset", string)? })
}

fn participant_selection(object: &Object<'_>, key: &str) -> Result<ParticipantSelection> {
    let object = object.object(key, SELECTION_KEYS)?;
    Ok(ParticipantSelection {
        preset: object.decode("preset", string)?,
        overrides: object.decode("overrides", overrides)?,
    })
}

fn tree_view(value: &Value) -> Option<TreeViewKind> {
    match value.as_str()? {
        "all" => Some(TreeViewKind::All),
        "active_branch" => Some(TreeViewKind::ActiveBranch),
        _ => None,
    }
}

fn state(value: &Value) -> Result<State> {
    let object = Object::new(value, "state".to_owned(), &[&["kind"], SETTINGS_KEYS, &["leaf", "tree_view"]])?;
    object.kind("state")?;
    let leaf = object.optional("leaf", leaf)?;
    let tree_view = object.optional("tree_view", tree_view)?.unwrap_or_default();
    Ok(State { leaf, tree_view, ..settings(&object)? })
}

fn settings(object: &Object<'_>) -> Result<State> {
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
    Ok(State { connection, samplers, prompt, participants, leaf: None, tree_view: TreeViewKind::All })
}

pub(crate) fn parse_settings(value: &Value, path: &str) -> Result<State> {
    settings(&Object::new(value, path.to_owned(), &[SETTINGS_KEYS])?)
}

pub fn parse_state(text: &str) -> Result<State> {
    state(&parse_json(text, "state")?)
}
