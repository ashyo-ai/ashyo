mod error;
mod registry;
mod selection;
mod vocabulary;

use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use registry::Vocabularies;
pub use selection::{CANONICAL_VOCABULARIES, find_canonical_vocabulary};
pub use vocabulary::Vocabulary;

pub fn shipped_tokenizers_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("data").join("tokenizers")
}

pub fn resolve_tokenizer_file(shipped_dir: &Path, name: &str) -> Option<PathBuf> {
    Some(shipped_dir.join(format!("{name}.json"))).filter(|path| path.is_file())
}
