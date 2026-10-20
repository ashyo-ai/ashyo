use std::fs;
use std::path::Path;

use log::info;
use serde_json::{Map, Value};

use super::node::{DISPLAY_NAME, Item, Shipped, allow_all, save_node};
use super::schema::ConnectionPreset;
use super::{Config, Result, builtin, defaults};
use crate::files::{io_error, write_atomic};

fn items<T: Item>(items: &[T], builtins: &[T]) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| {
            let base = builtins.iter().find(|builtin| builtin.name() == item.name());
            let mut object = save_node(item, base, &allow_all);
            if object.get(DISPLAY_NAME) == object.get("name") {
                object.shift_remove(DISPLAY_NAME);
            }
            (base.is_none() || object.len() > 1).then_some(Value::Object(object))
        })
        .collect()
}

fn connection_presets(presets: &[ConnectionPreset]) -> Vec<Value> {
    presets
        .iter()
        .map(|preset| {
            let provider = builtin::provider(preset.provider);
            Value::Object(save_node(preset, None, &|key| ConnectionPreset::persists(key, &provider)))
        })
        .collect()
}

fn insert_object(out: &mut Map<String, Value>, key: &str, object: Map<String, Value>) {
    if !object.is_empty() {
        out.insert(key.to_owned(), Value::Object(object));
    }
}

fn insert_array(out: &mut Map<String, Value>, key: &str, array: Vec<Value>) {
    if !array.is_empty() {
        out.insert(key.to_owned(), Value::Array(array));
    }
}

fn insert_shipped<T: Shipped>(out: &mut Map<String, Value>, shipped: &[T]) {
    insert_array(out, T::KEY, items(shipped, &T::builtins()));
}

impl Config {
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("version".to_owned(), Value::from(self.version));
        insert_object(&mut out, "ui", save_node(&self.ui, None, &allow_all));
        insert_object(&mut out, "backend", save_node(&self.backend, None, &allow_all));
        insert_array(&mut out, "connection_presets", connection_presets(&self.connection_presets));
        insert_object(&mut out, "sampler_globals", save_node(&self.sampler_globals, None, &allow_all));
        let mut presets = Map::new();
        insert_array(&mut presets, "text_completions", items(&self.sampler_presets.text_completions, &[]));
        insert_array(&mut presets, "chat_completions", items(&self.sampler_presets.chat_completions, &[]));
        insert_object(&mut out, "sampler_presets", presets);
        insert_shipped(&mut out, &self.context_templates);
        insert_shipped(&mut out, &self.instruct_templates);
        insert_shipped(&mut out, &self.system_prompts);
        insert_shipped(&mut out, &self.personas);
        insert_shipped(&mut out, &self.characters);
        insert_array(&mut out, "lore_books", items(&self.lore_books, &[]));
        insert_array(&mut out, "regex_scripts", items(&self.regex_scripts, &[]));
        insert_object(&mut out, "defaults", defaults::save(&self.defaults));
        Value::Object(out)
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).expect("a JSON value serializes")
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(io_error(path))?;
        }
        write_atomic(path, &self.to_json_string())?;
        info!("Saved the config to {}", path.display());
        Ok(())
    }
}
