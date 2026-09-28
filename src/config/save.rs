//! Saving: the sparse form, written atomically, and logged at `info` once written.

use std::fs;
use std::path::Path;

use log::info;
use serde_json::{Map, Value};

use super::node::{Item, allow_all, save_node};
use super::schema::*;
use super::{Config, Error, Result, builtin, defaults};

/// Each item against the built-in sharing its name, or else the schema defaults. A built-in with
/// nothing but its name to write is omitted.
fn items<T: Item>(items: &[T], builtins: &[T]) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| {
            let base = builtins
                .iter()
                .find(|builtin| builtin.name() == item.name());
            let object = save_node(item, base, &allow_all);
            (base.is_none() || object.len() > 1).then_some(Value::Object(object))
        })
        .collect()
}

fn connection_presets(presets: &[ConnectionPreset]) -> Vec<Value> {
    presets
        .iter()
        .map(|preset| {
            let provider = builtin::provider(preset.provider);
            Value::Object(save_node(preset, None, &|key| {
                ConnectionPreset::persists(key, &provider)
            }))
        })
        .collect()
}

/// Insert `key` unless there is nothing to write under it.
fn insert_object(out: &mut Map<String, Value>, key: &str, object: Map<String, Value>) {
    if !object.is_empty() {
        out.insert(key.to_owned(), Value::Object(object));
    }
}

/// Insert `key` unless the vector is empty.
fn insert_array(out: &mut Map<String, Value>, key: &str, array: Vec<Value>) {
    if !array.is_empty() {
        out.insert(key.to_owned(), Value::Array(array));
    }
}

impl Config {
    /// The sparse form of the config file: `version`, then only what differs from the defaults.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("version".to_owned(), Value::from(self.version));
        insert_object(&mut out, "ui", save_node(&self.ui, None, &allow_all));
        insert_object(
            &mut out,
            "backend",
            save_node(&self.backend, None, &allow_all),
        );
        insert_array(
            &mut out,
            "connection_presets",
            connection_presets(&self.connection_presets),
        );
        insert_object(
            &mut out,
            "sampler_globals",
            save_node(&self.sampler_globals, None, &allow_all),
        );
        let mut presets = Map::new();
        insert_array(
            &mut presets,
            "text_completions",
            items(&self.sampler_presets.text_completions, &[]),
        );
        insert_array(
            &mut presets,
            "chat_completions",
            items(&self.sampler_presets.chat_completions, &[]),
        );
        insert_object(&mut out, "sampler_presets", presets);
        insert_array(
            &mut out,
            "context_templates",
            items(&self.context_templates, &builtin::context_templates()),
        );
        insert_array(
            &mut out,
            "instruct_templates",
            items(&self.instruct_templates, &builtin::instruct_templates()),
        );
        insert_array(
            &mut out,
            "system_prompts",
            items(&self.system_prompts, &builtin::system_prompts()),
        );
        insert_array(
            &mut out,
            "personas",
            items(&self.personas, &builtin::personas()),
        );
        insert_array(
            &mut out,
            "characters",
            items(&self.characters, &builtin::characters()),
        );
        insert_object(&mut out, "defaults", defaults::save(&self.defaults));
        Value::Object(out)
    }

    /// The sparse form as file text, with two-space indentation.
    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).expect("a JSON value serializes")
    }

    /// Write the sparse form to `path`, creating its directory, through a temporary file beside
    /// it with the extension `tmp`, renamed into place.
    pub fn save(&self, path: &Path) -> Result<()> {
        let error = |source| Error::Io {
            path: path.to_owned(),
            source,
        };
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(error)?;
        }
        let temp = path.with_extension("tmp");
        let result = fs::write(&temp, self.to_json_string()).and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(error)?;
        info!("Saved the config to {}", path.display());
        Ok(())
    }
}
