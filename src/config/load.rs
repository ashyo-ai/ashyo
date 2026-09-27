//! Loading: parse, fill defaults, seed missing built-ins, validate.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use super::node::{Item, Node, as_array, as_object, decode, field_path, load_node, sort_by_name};
use super::schema::*;
use super::value::{valid_uuid, version_valid};
use super::{Config, Error, Meta, Result, VERSION, builtin};

const TOP_LEVEL_KEYS: &[&str] = &[
    "version",
    "backend",
    "context",
    "providers",
    "connection_presets",
    "sampler_globals",
    "sampler_defaults",
    "sampler_presets",
    "context_templates",
    "instruct_templates",
    "system_prompts",
    "personas",
    "characters",
];

const SAMPLER_PRESET_KEYS: &[&str] = &["text_completions", "chat_completions"];

/// Values that must be unique, each with the file path it came from, or `None` for values from
/// code. A collision is reported at the later file path, or at the file path if one side is code.
#[derive(Default)]
struct Unique(Vec<(String, Option<String>)>);

impl Unique {
    fn add(&mut self, value: &str, path: Option<String>) {
        self.0.push((value.to_owned(), path));
    }

    fn check(&self, error: impl Fn(String, String) -> Error) -> Result<()> {
        let mut seen: HashMap<&str, Option<&str>> = HashMap::new();
        for (value, path) in &self.0 {
            if let Some(previous) = seen.insert(value, path.as_deref()) {
                let path = path.as_deref().or(previous).unwrap_or("config");
                return Err(error(value.clone(), path.to_owned()));
            }
        }
        Ok(())
    }
}

fn duplicate_id(id: String, path: String) -> Error {
    Error::DuplicateId { id, path }
}

fn duplicate_name(name: String, path: String) -> Error {
    Error::DuplicateName { name, path }
}

fn unknown_keys(object: &Map<String, Value>, known: &[&str]) -> Map<String, Value> {
    object
        .iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn singleton<T: Node + Default>(object: &Map<String, Value>, path: &str, key: &str) -> Result<T> {
    match object.get(key) {
        Some(value) => load_node(value, None, &field_path(path, key)),
        None => Ok(T::default()),
    }
}

/// An object field that is not itself a node: absent means empty.
fn object<'a>(
    root: &'a Map<String, Value>,
    key: &str,
    empty: &'a Map<String, Value>,
) -> Result<&'a Map<String, Value>> {
    match root.get(key) {
        Some(value) => as_object(value, &field_path("config", key)),
        None => Ok(empty),
    }
}

/// Load a vector of items: each file element against its built-in when its id matches one, then
/// the built-ins missing from the file, then a sort by name.
fn items<T: Item>(
    value: Option<&Value>,
    path: &str,
    builtins: Vec<T>,
    ids: &mut Unique,
    check: impl Fn(&Map<String, Value>, &str) -> Result<()>,
) -> Result<Vec<T>> {
    let mut items: Vec<T> = Vec::new();
    let mut names = Unique::default();
    if let Some(value) = value {
        for (index, element) in as_array(value, path)?.iter().enumerate() {
            let path = format!("{path}[{index}]");
            let object = as_object(element, &path)?;
            check(object, &path)?;
            let id = object.get("id").and_then(Value::as_str);
            let base = builtins.iter().find(|builtin| Some(builtin.id()) == id);
            let item: T = load_node(element, base, &path)?;
            ids.add(item.id(), Some(field_path(&path, "id")));
            if let Some(name) = item.name() {
                names.add(name, Some(field_path(&path, "name")));
            }
            items.push(item);
        }
    }
    let file_count = items.len();
    for builtin in builtins {
        if !items[..file_count]
            .iter()
            .any(|item| item.id() == builtin.id())
        {
            ids.add(builtin.id(), None);
            if let Some(name) = builtin.name() {
                names.add(name, None);
            }
            items.push(builtin);
        }
    }
    names.check(duplicate_name)?;
    sort_by_name(&mut items);
    Ok(items)
}

fn no_check(_: &Map<String, Value>, _: &str) -> Result<()> {
    Ok(())
}

fn check_connection_preset(
    providers: &[Provider],
) -> impl Fn(&Map<String, Value>, &str) -> Result<()> {
    move |object, path| {
        for key in ["id", "name", "provider", "protocol"] {
            if !object.contains_key(key) {
                return Err(Error::MissingKey {
                    path: field_path(path, key),
                });
            }
        }
        let id: String = decode(
            &object["provider"],
            path,
            "provider",
            |id| id,
            |id: &String| valid_uuid(id),
        )?;
        let provider = providers
            .iter()
            .find(|provider| provider.id == id)
            .ok_or_else(|| Error::UnknownProvider {
                id: id.clone(),
                path: field_path(path, "provider"),
            })?;
        for key in object.keys() {
            if ConnectionPreset::is_known(key) && !ConnectionPreset::persists(key, Some(provider)) {
                return Err(Error::UnknownKey {
                    path: field_path(path, key),
                });
            }
        }
        Ok(())
    }
}

fn sampler_defaults(root: &Map<String, Value>, ids: &mut Unique) -> Result<SamplerDefaults> {
    const PATH: &str = "config.sampler_defaults";
    let empty = Map::new();
    let object = object(root, "sampler_defaults", &empty)?;
    let text_completions: TextCompletionsDefaults = singleton(object, PATH, "text_completions")?;
    ids.add(
        &text_completions.id,
        Some(format!("{PATH}.text_completions.id")),
    );
    let chat_completions: ChatCompletionsDefaults = singleton(object, PATH, "chat_completions")?;
    ids.add(
        &chat_completions.id,
        Some(format!("{PATH}.chat_completions.id")),
    );
    Ok(SamplerDefaults {
        text_completions,
        chat_completions,
    })
}

fn sampler_presets(root: &Map<String, Value>, ids: &mut Unique) -> Result<SamplerPresets> {
    const PATH: &str = "config.sampler_presets";
    let empty = Map::new();
    let object = object(root, "sampler_presets", &empty)?;
    let text_completions = items(
        object.get("text_completions"),
        &field_path(PATH, "text_completions"),
        Vec::new(),
        ids,
        no_check,
    )?;
    let chat_completions = items(
        object.get("chat_completions"),
        &field_path(PATH, "chat_completions"),
        Vec::new(),
        ids,
        no_check,
    )?;
    Ok(SamplerPresets {
        text_completions,
        chat_completions,
        meta: Meta {
            unknown: unknown_keys(object, SAMPLER_PRESET_KEYS),
            ..Meta::default()
        },
    })
}

impl Config {
    /// Load the config file at `path`. A missing file yields the defaults and writes nothing;
    /// the file is never rewritten.
    pub fn load(path: &Path) -> Result<Config> {
        match fs::read_to_string(path) {
            Ok(text) => Config::parse(&text),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(source) => Err(Error::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// Load a config from the text of a config file.
    pub fn parse(text: &str) -> Result<Config> {
        let value: Value = serde_json::from_str(text).map_err(Error::Parse)?;
        Config::from_value(&value)
    }

    /// Load a config from a parsed config file.
    pub fn from_value(value: &Value) -> Result<Config> {
        let root = as_object(value, "config")?;
        let version = match root.get("version") {
            Some(value) => decode(value, "config", "version", |version| version, version_valid)?,
            None => VERSION,
        };
        let mut ids = Unique::default();
        let backend: Backend = singleton(root, "config", "backend")?;
        ids.add(&backend.id, Some("config.backend.id".to_owned()));
        let context: Context = singleton(root, "config", "context")?;
        ids.add(&context.id, Some("config.context.id".to_owned()));
        let providers = items(
            root.get("providers"),
            "config.providers",
            builtin::providers(),
            &mut ids,
            no_check,
        )?;
        let connection_presets = items(
            root.get("connection_presets"),
            "config.connection_presets",
            Vec::new(),
            &mut ids,
            check_connection_preset(&providers),
        )?;
        let sampler_globals: SamplerGlobals = singleton(root, "config", "sampler_globals")?;
        ids.add(
            &sampler_globals.id,
            Some("config.sampler_globals.id".to_owned()),
        );
        let sampler_defaults = sampler_defaults(root, &mut ids)?;
        let sampler_presets = sampler_presets(root, &mut ids)?;
        let context_templates = items(
            root.get("context_templates"),
            "config.context_templates",
            builtin::context_templates(),
            &mut ids,
            no_check,
        )?;
        let instruct_templates = items(
            root.get("instruct_templates"),
            "config.instruct_templates",
            builtin::instruct_templates(),
            &mut ids,
            no_check,
        )?;
        let system_prompts = items(
            root.get("system_prompts"),
            "config.system_prompts",
            builtin::system_prompts(),
            &mut ids,
            no_check,
        )?;
        let personas = items(
            root.get("personas"),
            "config.personas",
            builtin::personas(),
            &mut ids,
            no_check,
        )?;
        let characters = items(
            root.get("characters"),
            "config.characters",
            builtin::characters(),
            &mut ids,
            no_check,
        )?;
        ids.check(duplicate_id)?;
        Ok(Config {
            version,
            backend,
            context,
            providers,
            connection_presets,
            sampler_globals,
            sampler_defaults,
            sampler_presets,
            context_templates,
            instruct_templates,
            system_prompts,
            personas,
            characters,
            meta: Meta {
                unknown: unknown_keys(root, TOP_LEVEL_KEYS),
                ..Meta::default()
            },
        })
    }
}
