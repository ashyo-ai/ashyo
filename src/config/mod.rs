//! The config file: its typed model, shipped defaults and built-ins, loading, sparse saving, and
//! character card import.
//!
//! In memory a [`Config`] is always fully populated; absent values take their default at load,
//! and missing built-ins are seeded. The file holds only what differs from the defaults: a
//! built-in item against its shipped values (matched by `name`), anything else against the schema
//! defaults. Load never rewrites the file.

pub mod builtin;
mod card;
mod defaults;
mod error;
mod helpers;
mod item;
mod load;
pub(crate) mod node;
mod save;
mod schema;
pub(crate) mod value;

use std::env;
use std::path::PathBuf;

use crate::chat::State;

pub use error::{Error, Result};
pub use helpers::{request_sampler_value, sampler_active};
pub use item::Kind;
pub use schema::*;

/// The only valid config version until a release is published.
pub const VERSION: i64 = 0;

/// The whole config. `providers` and `sampler_defaults` are code-owned: populated from
/// [`builtin`] and never in the config file.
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
    /// The chat defaults: the selections and overrides a new chat copies into its state, never
    /// read by a chat afterwards. Its leaf is always none.
    pub defaults: State,
}

impl Default for Config {
    /// The shipped defaults, with named vectors sorted by name as a load would sort them.
    fn default() -> Self {
        let mut config = Config {
            version: VERSION,
            ui: Ui::default(),
            backend: Backend::default(),
            providers: builtin::providers(),
            connection_presets: Vec::new(),
            sampler_globals: SamplerGlobals::default(),
            sampler_defaults: SamplerDefaults::default(),
            sampler_presets: SamplerPresets::default(),
            context_templates: builtin::context_templates(),
            instruct_templates: builtin::instruct_templates(),
            system_prompts: builtin::system_prompts(),
            personas: builtin::personas(),
            characters: builtin::characters(),
            defaults: State::default(),
        };
        node::sort_by_name(&mut config.context_templates);
        node::sort_by_name(&mut config.instruct_templates);
        node::sort_by_name(&mut config.system_prompts);
        node::sort_by_name(&mut config.personas);
        node::sort_by_name(&mut config.characters);
        config
    }
}

/// `$XDG_CONFIG_HOME/ashyo/ashyo.json`, else `$HOME/.config/ashyo/ashyo.json`.
pub fn default_path() -> Result<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".config")))
        .ok_or(Error::NoConfigDir)?;
    Ok(base.join("ashyo").join("ashyo.json"))
}
