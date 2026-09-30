use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use log::debug;

use super::{Result, Vocabulary, resolve_tokenizer_file};

/// A name's vocabulary or rejection, set once by whichever request loads it first.
type Slot = Arc<OnceLock<Result<Arc<Vocabulary>>>>;

/// Caches rejections too, so a vocabulary is read at most once.
#[derive(Debug)]
pub struct Vocabularies {
    shipped_dir: PathBuf,
    /// Locked only to find or add a name's slot, so different names load in parallel.
    cache: Mutex<HashMap<String, Slot>>,
}

impl Vocabularies {
    pub fn new(shipped_dir: PathBuf) -> Vocabularies {
        Vocabularies { shipped_dir, cache: Mutex::new(HashMap::new()) }
    }

    /// Later requests get the same vocabulary or rejection; a second request for a name still
    /// loading waits for it.
    pub fn get(&self, name: &str) -> Result<Arc<Vocabulary>> {
        let slot = {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(cache.entry(name.to_owned()).or_default())
        };
        slot.get_or_init(|| {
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
