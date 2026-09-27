//! The tokenizer: the shipped vocabularies, selecting one for a model, resolving its file, and
//! loading it lazily to encode and count text. The encoder is the HuggingFace `tokenizers` crate.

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

/// The shipped vocabularies: the repository's `data/tokenizers`, located from the build-time
/// manifest directory.
pub fn shipped_tokenizers_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("data")
        .join("tokenizers")
}

/// The file of the vocabulary `name`: `<dir>/<name>.json` if it exists, else
/// `<shipped_dir>/<name>.json` if it exists, else none.
pub fn resolve_tokenizer_file(dir: &Path, shipped_dir: &Path, name: &str) -> Option<PathBuf> {
    let file = format!("{name}.json");
    [dir.join(&file), shipped_dir.join(&file)]
        .into_iter()
        .find(|path| path.is_file())
}
