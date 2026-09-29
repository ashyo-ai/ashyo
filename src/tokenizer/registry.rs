use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use log::debug;

use super::{Result, Vocabulary, resolve_tokenizer_file};

/// Caches rejections too, so a vocabulary is read at most once.
#[derive(Debug)]
pub struct Vocabularies {
    shipped_dir: PathBuf,
    cache: Mutex<HashMap<String, Result<Arc<Vocabulary>>>>,
}

impl Vocabularies {
    pub fn new(shipped_dir: PathBuf) -> Vocabularies {
        Vocabularies {
            shipped_dir,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Later requests get the same vocabulary or rejection; the cache stays locked while loading.
    pub fn get(&self, name: &str) -> Result<Arc<Vocabulary>> {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .entry(name.to_owned())
            .or_insert_with(|| {
                let file = resolve_tokenizer_file(&self.shipped_dir, name);
                let loaded = Vocabulary::load(name, file.as_deref()).map(Arc::new);
                if loaded.is_ok() {
                    debug!("Loaded vocabulary {name} from {file:?}");
                }
                loaded
            })
            .clone()
    }
}
