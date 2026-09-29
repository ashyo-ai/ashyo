//! The encoder is the HuggingFace `tokenizers` crate, loaded lazily.

mod error;
mod registry;
mod selection;
mod vocabulary;

use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use registry::Vocabularies;
pub use selection::{
    ModelSlugs, canonicalize_model_name, find_canonical_vocabulary, select_tokenizer_vocabulary,
};
pub use vocabulary::{AddedToken, Vocabulary};

/// The repository's `data/tokenizers`, located from the build-time manifest directory.
pub fn shipped_tokenizers_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("data")
        .join("tokenizers")
}

/// `<shipped_dir>/<name>.json` if it exists.
pub fn resolve_tokenizer_file(shipped_dir: &Path, name: &str) -> Option<PathBuf> {
    Some(shipped_dir.join(format!("{name}.json"))).filter(|path| path.is_file())
}
