//! The config file: its typed model, shipped defaults and built-ins, loading, and sparse saving.
//!
//! In memory a [`Config`] is always fully populated. The file holds only customizations: a
//! scalar is written when it differs from its default or was present in the file when loaded,
//! and absent scalars take the current default at load. Keys without a default and `id` keys
//! always emit, and vectors are always written whole, each element sparsified against its
//! built-in (matched by `id`) or else the schema defaults. Load never rewrites the file.

pub mod builtin;
mod error;
mod load;
pub(crate) mod node;
mod save;
mod schema;
pub(crate) mod value;

use std::env;
use std::path::PathBuf;

pub use error::{Error, Result};
pub use node::Meta;
pub use schema::*;

/// The only valid config version until a release is published.
pub const VERSION: i64 = 0;

/// The whole config. `providers` and `sampler_defaults` are code-only: present in memory,
/// never written, and ignored in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub version: i64,
    pub backend: Backend,
    pub context: Context,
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
    /// Unknown top-level keys carried from the file; `customized` is unused.
    pub meta: Meta,
}

impl Default for Config {
    /// The shipped defaults, with named vectors sorted by name as a load would sort them.
    fn default() -> Self {
        let mut config = Config {
            version: VERSION,
            backend: Backend::default(),
            context: Context::default(),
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
            meta: Meta::default(),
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
