use std::path::Path;

use serde_json::{Map, Value};

use super::ProviderKey;
use super::node::{
    Item, Node, Shipped, as_array, as_object, check_keys, decode, field_path, invalid, load_node, sort_by_name,
};
use super::refusal::Refusal;
use super::schema::{
    Backend, ConnectionPreset, LoreBook, Provider, SamplerDefaults, SamplerGlobals, SamplerPresets, Ui,
};
use super::{Config, Error, Kind, Result, VERSION, builtin, defaults};
use crate::chat::State;
use crate::files::read_optional;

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
    "regex_scripts",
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

#[expect(clippy::unnecessary_wraps)]
fn no_check(_: &Map<String, Value>, _: &str) -> Result<()> {
    Ok(())
}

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

fn shipped<T: Shipped>(root: &Map<String, Value>) -> Result<Vec<T>> {
    let path = field_path("config", T::KEY);
    items(root.get(T::KEY), &path, T::builtins(), no_check)
}

fn with_lists<T: Shipped>(root: &Map<String, Value>, kind: Kind, listed: &Config) -> Result<Vec<T>> {
    let path = field_path("config", T::KEY);
    items(root.get(T::KEY), &path, T::builtins(), |object, path| {
        for &(list, of) in kind.lists() {
            let mut names = object.get(list).and_then(Value::as_array).into_iter().flatten();
            let missing = |name: &Value| name.as_str().is_some_and(|name| !listed.item_exists(of, name));
            if let Some(index) = names.position(missing) {
                return Err(invalid(format!("{}[{index}]", field_path(path, list)), Refusal::WrongType));
            }
        }
        Ok(())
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
        match read_optional(path)? {
            Some(text) => Config::from_value(&serde_json::from_str(&text).map_err(Error::Parse)?),
            None => Ok(Config::default()),
        }
    }

    pub fn from_value(value: &Value) -> Result<Config> {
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
        let connection_presets =
            items(root.get("connection_presets"), "config.connection_presets", Vec::new(), |object, path| {
                check_preset_keys(object, path, ConnectionPreset::persists)
            })?;
        let sampler_globals: SamplerGlobals = singleton(root, "sampler_globals")?;
        let sampler_presets = sampler_presets(root)?;
        let mut lore_books: Vec<LoreBook> = items(root.get("lore_books"), "config.lore_books", Vec::new(), no_check)?;
        lore_books.iter_mut().for_each(LoreBook::raise_next_uid);
        let regex_scripts = items(root.get("regex_scripts"), "config.regex_scripts", Vec::new(), no_check)?;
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
            personas: Vec::new(),
            characters: Vec::new(),
            lore_books,
            regex_scripts,
            defaults: State::default(),
        };
        config.personas = with_lists(root, Kind::Persona, &config)?;
        config.characters = with_lists(root, Kind::Character, &config)?;
        config.defaults = defaults::load(root, &config)?;
        Ok(config)
    }
}
