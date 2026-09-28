//! Loading: parse, fill defaults, seed missing built-ins, validate.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use super::node::{
    Item, Node, as_array, as_object, check_keys, decode, field_path, load_node, sort_by_name,
};
use super::schema::*;
use super::value::version_valid;
use super::{Config, Error, Result, VERSION, builtin, defaults};

const TOP_LEVEL_KEYS: &[&str] = &[
    "version",
    "ui",
    "backend",
    "connection_presets",
    "sampler_globals",
    "sampler_presets",
    "context_templates",
    "instruct_templates",
    "system_prompts",
    "personas",
    "characters",
    "defaults",
];

const SAMPLER_PRESET_KEYS: &[&str] = &["text_completions", "chat_completions"];

fn singleton<T: Node + Default>(root: &Map<String, Value>, key: &str) -> Result<T> {
    match root.get(key) {
        Some(value) => load_node(value, None, &format!("config.{key}")),
        None => Ok(T::default()),
    }
}

/// Load a vector of items: each file element against the built-in sharing its name, then the
/// built-ins missing from the file, then a sort by name.
fn items<T: Item>(
    value: Option<&Value>,
    path: &str,
    builtins: Vec<T>,
    check: impl Fn(&Map<String, Value>, &str) -> Result<()>,
) -> Result<Vec<T>> {
    let mut items: Vec<T> = Vec::new();
    if let Some(value) = value {
        for (index, element) in as_array(value, path)?.iter().enumerate() {
            let path = format!("{path}[{index}]");
            let object = as_object(element, &path)?;
            check(object, &path)?;
            let name = object.get("name").and_then(Value::as_str);
            let base = builtins.iter().find(|builtin| Some(builtin.name()) == name);
            let item: T = load_node(element, base, &path)?;
            if items.iter().any(|other| other.name() == item.name()) {
                return Err(Error::DuplicateName {
                    name: item.name().to_owned(),
                    path: field_path(&path, "name"),
                });
            }
            items.push(item);
        }
    }
    let file_count = items.len();
    for builtin in builtins {
        if !items[..file_count]
            .iter()
            .any(|item| item.name() == builtin.name())
        {
            items.push(builtin);
        }
    }
    sort_by_name(&mut items);
    Ok(items)
}

fn no_check(_: &Map<String, Value>, _: &str) -> Result<()> {
    Ok(())
}

fn check_connection_preset(object: &Map<String, Value>, path: &str) -> Result<()> {
    for key in ["name", "provider", "protocol"] {
        if !object.contains_key(key) {
            return Err(Error::MissingKey {
                path: field_path(path, key),
            });
        }
    }
    let key: ProviderKey = decode(&object["provider"], path, "provider", |key| key, |_| true)?;
    let provider = builtin::provider(key);
    check_keys(object, path, |key| {
        ConnectionPreset::persists(key, &provider)
    })
}

fn sampler_presets(root: &Map<String, Value>) -> Result<SamplerPresets> {
    const PATH: &str = "config.sampler_presets";
    let empty = Map::new();
    let object = match root.get("sampler_presets") {
        Some(value) => as_object(value, PATH)?,
        None => &empty,
    };
    check_keys(object, PATH, |key| SAMPLER_PRESET_KEYS.contains(&key))?;
    let text_completions = items(
        object.get("text_completions"),
        &field_path(PATH, "text_completions"),
        Vec::new(),
        no_check,
    )?;
    let chat_completions = items(
        object.get("chat_completions"),
        &field_path(PATH, "chat_completions"),
        Vec::new(),
        no_check,
    )?;
    Ok(SamplerPresets {
        text_completions,
        chat_completions,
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
        check_keys(root, "config", |key| TOP_LEVEL_KEYS.contains(&key))?;
        let version = match root.get("version") {
            Some(value) => decode(value, "config", "version", |version| version, version_valid)?,
            None => VERSION,
        };
        let ui: Ui = singleton(root, "ui")?;
        let backend: Backend = singleton(root, "backend")?;
        let providers = builtin::providers();
        let connection_presets = items(
            root.get("connection_presets"),
            "config.connection_presets",
            Vec::new(),
            check_connection_preset,
        )?;
        let sampler_globals: SamplerGlobals = singleton(root, "sampler_globals")?;
        let sampler_presets = sampler_presets(root)?;
        let context_templates = items(
            root.get("context_templates"),
            "config.context_templates",
            builtin::context_templates(),
            no_check,
        )?;
        let instruct_templates = items(
            root.get("instruct_templates"),
            "config.instruct_templates",
            builtin::instruct_templates(),
            no_check,
        )?;
        let system_prompts = items(
            root.get("system_prompts"),
            "config.system_prompts",
            builtin::system_prompts(),
            no_check,
        )?;
        let personas = items(
            root.get("personas"),
            "config.personas",
            builtin::personas(),
            no_check,
        )?;
        let characters = items(
            root.get("characters"),
            "config.characters",
            builtin::characters(),
            no_check,
        )?;
        let mut config = Config {
            version,
            ui,
            backend,
            providers,
            connection_presets,
            sampler_globals,
            sampler_defaults: SamplerDefaults::default(),
            sampler_presets,
            context_templates,
            instruct_templates,
            system_prompts,
            personas,
            characters,
            defaults: Default::default(),
        };
        config.defaults = defaults::load(root, &config)?;
        Ok(config)
    }
}
