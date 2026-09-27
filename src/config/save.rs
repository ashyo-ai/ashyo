//! Saving: the sparse form, written atomically.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::process;

use serde_json::{Map, Value};

use super::node::{Item, allow_all, save_node};
use super::schema::*;
use super::{Config, Error, Result, builtin};

/// Each item against the built-in sharing its id, or else the schema defaults.
fn items<T: Item>(items: &[T], builtins: &[T]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|item| {
                let base = builtins.iter().find(|builtin| builtin.id() == item.id());
                save_node(item, base, &allow_all)
            })
            .collect(),
    )
}

fn connection_presets(presets: &[ConnectionPreset], providers: &[Provider]) -> Value {
    Value::Array(
        presets
            .iter()
            .map(|preset| {
                let provider = providers
                    .iter()
                    .find(|provider| provider.id == preset.provider);
                save_node(preset, None, &|key| {
                    ConnectionPreset::persists(key, provider)
                })
            })
            .collect(),
    )
}

fn append_unknown(out: &mut Map<String, Value>, unknown: &Map<String, Value>) {
    for (key, value) in unknown {
        if !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
}

impl Config {
    /// The sparse form of the config file.
    pub fn to_value(&self) -> Value {
        let mut presets = Map::new();
        presets.insert(
            "text_completions".to_owned(),
            items(&self.sampler_presets.text_completions, &[]),
        );
        presets.insert(
            "chat_completions".to_owned(),
            items(&self.sampler_presets.chat_completions, &[]),
        );
        append_unknown(&mut presets, &self.sampler_presets.meta.unknown);
        let fields = [
            ("version", Value::from(self.version)),
            ("backend", save_node(&self.backend, None, &allow_all)),
            ("context", save_node(&self.context, None, &allow_all)),
            (
                "connection_presets",
                connection_presets(&self.connection_presets, &builtin::providers()),
            ),
            (
                "sampler_globals",
                save_node(&self.sampler_globals, None, &allow_all),
            ),
            ("sampler_presets", Value::Object(presets)),
            (
                "context_templates",
                items(&self.context_templates, &builtin::context_templates()),
            ),
            (
                "instruct_templates",
                items(&self.instruct_templates, &builtin::instruct_templates()),
            ),
            (
                "system_prompts",
                items(&self.system_prompts, &builtin::system_prompts()),
            ),
            ("personas", items(&self.personas, &builtin::personas())),
            (
                "characters",
                items(&self.characters, &builtin::characters()),
            ),
        ];
        let mut out: Map<String, Value> = fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        append_unknown(&mut out, &self.meta.unknown);
        Value::Object(out)
    }

    /// The sparse form as file text: two-space indentation and a final newline.
    pub fn to_json_string(&self) -> String {
        let mut text =
            serde_json::to_string_pretty(&self.to_value()).expect("a JSON value serializes");
        text.push('\n');
        text
    }

    /// Write the sparse form to `path`, creating its directory, through a temporary file beside
    /// it renamed into place.
    pub fn save(&self, path: &Path) -> Result<()> {
        let error = |source| Error::Io {
            path: path.to_owned(),
            source,
        };
        let file_name = path
            .file_name()
            .ok_or_else(|| error(io::Error::new(io::ErrorKind::InvalidInput, "no file name")))?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(error)?;
        }
        let mut temp_name = OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(".{}.tmp", process::id()));
        let temp = path.with_file_name(temp_name);
        let text = self.to_json_string();
        let result = File::create(&temp)
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(error)
    }
}
