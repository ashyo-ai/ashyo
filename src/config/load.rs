use std::path::Path;

use serde_json::{Map, Value};

use super::ProviderKey;
use super::node::{
    Item, Node, Shipped, as_array, as_object, check_keys, decode, field_path, invalid, load_node, sort_by_name,
};
use super::refusal::Refusal;
use super::schema::*;
use super::value::normalize_optional_string;
use super::{Config, Error, LORE_BOOK, Result, VERSION, builtin, defaults};
use crate::files::read_optional;
use crate::text::is_blank;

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
    "lore_books",
    "defaults",
];

const SAMPLER_PRESET_KEYS: &[&str] = &["text_completions", "chat_completions"];

fn singleton<T: Node>(root: &Map<String, Value>, key: &str) -> Result<T> {
    match root.get(key) {
        Some(value) => load_node(value, None, &format!("config.{key}")),
        None => Ok(T::default()),
    }
}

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
                return Err(Error::DuplicateName { name: item.name().to_owned(), path: field_path(&path, "name") });
            }
            items.push(item);
        }
    }
    let file_count = items.len();
    for builtin in builtins {
        if !items[..file_count].iter().any(|item| item.name() == builtin.name()) {
            items.push(builtin);
        }
    }
    sort_by_name(&mut items);
    Ok(items)
}

fn no_check(_: &Map<String, Value>, _: &str) -> Result<()> {
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldKey {
    pub(crate) holder: String,
    pub(crate) provider: ProviderKey,
    pub(crate) key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HeldKeys {
    pub(crate) presets: Vec<HeldKey>,
    pub(crate) defaults: Option<HeldKey>,
}

pub(crate) const API_KEY: &str = "api_key";

pub(super) fn check_preset_keys(
    object: &Map<String, Value>,
    path: &str,
    admits: impl Fn(&str, &Provider) -> bool,
) -> Result<()> {
    for key in ["name", "provider", "protocol"] {
        if !object.contains_key(key) {
            return Err(Error::MissingKey { path: field_path(path, key) });
        }
    }
    let key: ProviderKey = decode(&object["provider"], path, "provider")?;
    let provider = builtin::provider(key);
    check_keys(object, path, |key| admits(key, &provider))
}

fn check_connection_preset(object: &Map<String, Value>, path: &str) -> Result<()> {
    check_preset_keys(object, path, |key, provider| key == API_KEY || ConnectionPreset::persists(key, provider))
}

fn connection_presets(root: &Map<String, Value>) -> Result<(Vec<ConnectionPreset>, Vec<HeldKey>)> {
    const PATH: &str = "config.connection_presets";
    let mut value = root.get("connection_presets").cloned();
    let mut held = Vec::new();
    if let Some(Value::Array(presets)) = &mut value {
        for (index, element) in presets.iter_mut().enumerate() {
            let path = format!("{PATH}[{index}]");
            let Some(object) = element.as_object_mut() else {
                continue;
            };
            check_connection_preset(object, &path)?;
            let Some(key) = object.shift_remove(API_KEY) else {
                continue;
            };
            let key = normalize_optional_string(decode(&key, &path, API_KEY)?);
            let name: String = decode(&object["name"], &path, "name")?;
            let provider = decode(&object["provider"], &path, "provider")?;
            if let Some(key) = key {
                held.push(HeldKey { holder: name, provider, key });
            }
        }
    }
    let presets = items(value.as_ref(), PATH, Vec::new(), check_connection_preset)?;
    Ok((presets, held))
}

fn shipped<T: Shipped>(root: &Map<String, Value>) -> Result<Vec<T>> {
    let path = field_path("config", T::KEY);
    items(root.get(T::KEY), &path, T::builtins(), no_check)
}

fn characters(root: &Map<String, Value>, books: &[LoreBook]) -> Result<Vec<Character>> {
    let path = field_path("config", Character::KEY);
    items(root.get(Character::KEY), &path, Character::builtins(), |object, path| match object.get(LORE_BOOK) {
        Some(Value::String(name)) if !is_blank(name) && !books.iter().any(|book| book.name == *name) => {
            Err(invalid(field_path(path, LORE_BOOK), Refusal::WrongType))
        }
        _ => Ok(()),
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
    let text_completions =
        items(object.get("text_completions"), &field_path(PATH, "text_completions"), Vec::new(), no_check)?;
    let chat_completions =
        items(object.get("chat_completions"), &field_path(PATH, "chat_completions"), Vec::new(), no_check)?;
    Ok(SamplerPresets { text_completions, chat_completions })
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        Ok(Config::load_holding_keys(path)?.0)
    }

    pub(crate) fn load_holding_keys(path: &Path) -> Result<(Config, HeldKeys)> {
        match read_optional(path)? {
            Some(text) => {
                let value: Value = serde_json::from_str(&text).map_err(Error::Parse)?;
                Config::from_value_holding_keys(&value)
            }
            None => Ok((Config::default(), HeldKeys::default())),
        }
    }

    pub fn from_value(value: &Value) -> Result<Config> {
        Ok(Config::from_value_holding_keys(value)?.0)
    }

    fn from_value_holding_keys(value: &Value) -> Result<(Config, HeldKeys)> {
        let root = as_object(value, "config")?;
        check_keys(root, "config", |key| TOP_LEVEL_KEYS.contains(&key))?;
        let version = match root.get("version") {
            Some(value) => match decode(value, "config", "version")? {
                VERSION => VERSION,
                _ => return Err(invalid(field_path("config", "version"), Refusal::WrongType)),
            },
            None => VERSION,
        };
        let ui: Ui = singleton(root, "ui")?;
        let backend: Backend = singleton(root, "backend")?;
        let providers = builtin::providers();
        let (connection_presets, presets) = connection_presets(root)?;
        let sampler_globals: SamplerGlobals = singleton(root, "sampler_globals")?;
        let sampler_presets = sampler_presets(root)?;
        let lore_books = items(root.get("lore_books"), "config.lore_books", Vec::new(), no_check)?;
        let mut config = Config {
            version,
            ui,
            backend,
            providers,
            connection_presets,
            sampler_globals,
            sampler_defaults: SamplerDefaults::default(),
            sampler_presets,
            context_templates: shipped(root)?,
            instruct_templates: shipped(root)?,
            system_prompts: shipped(root)?,
            personas: shipped(root)?,
            characters: characters(root, &lore_books)?,
            lore_books,
            defaults: Default::default(),
        };
        let (defaults, key) = defaults::load(root, &config)?;
        config.defaults = defaults;
        let held = HeldKeys { presets, defaults: key };
        Ok((config, held))
    }
}
