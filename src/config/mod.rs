pub mod builtin;
mod card;
mod defaults;
mod error;
mod helpers;
mod item;
mod item_file;
mod load;
mod lore;
pub(crate) mod node;
mod refusal;
mod regex;
pub mod registry;
mod save;
mod schema;
mod sillytavern;
pub(crate) mod value;
mod world_info;

use std::env;
use std::path::PathBuf;

use crate::chat::State;

pub use error::{Error, Field, Result};
pub use helpers::{request_sampler_value, sampler_active};
pub use item::Kind;
pub use item_file::{ImportedItem, carried_scripts};
pub use lore::{LORE_BOOKS, join_keys, split_keys};
pub(crate) use lore::{REGEX_FLAGS, repoint};
pub use refusal::{Number, Refusal};
pub use regex::REGEX_SCRIPTS;
pub(crate) use registry::field_label;
pub use schema::*;

pub use crate::provider::ProviderKey;

pub const VERSION: i64 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub version: i64,
    pub ui: Ui,
    pub backend: Backend,
    pub providers: Vec<Provider>,
    pub connection_presets: Vec<ConnectionPreset>,
    pub sampler_globals: SamplerGlobals,
    pub sampler_defaults: SamplerDefaults,
    pub sampler_presets: SamplerPresets,
    pub context_templates: Vec<ContextTemplate>,
    pub instruct_templates: Vec<InstructTemplate>,
    pub system_prompts: Vec<SystemPrompt>,
    pub personas: Vec<Persona>,
    pub characters: Vec<Character>,
    pub lore_books: Vec<LoreBook>,
    pub regex_scripts: Vec<RegexScript>,
    pub defaults: State,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: VERSION,
            ui: Ui::default(),
            backend: Backend::default(),
            providers: builtin::providers(),
            connection_presets: Vec::new(),
            sampler_globals: SamplerGlobals::default(),
            sampler_defaults: SamplerDefaults::default(),
            sampler_presets: SamplerPresets::default(),
            context_templates: sorted_builtins(),
            instruct_templates: sorted_builtins(),
            system_prompts: sorted_builtins(),
            personas: sorted_builtins(),
            characters: sorted_builtins(),
            lore_books: Vec::new(),
            regex_scripts: Vec::new(),
            defaults: State::default(),
        }
    }
}

fn sorted_builtins<T: node::Shipped>() -> Vec<T> {
    let mut items = T::builtins();
    node::sort_by_name(&mut items);
    items
}

pub fn default_path() -> Result<PathBuf> {
    let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let base = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".config")))
        .ok_or(Error::NoConfigDir)?;
    Ok(base.join("ashyo").join("ashyo.json"))
}
