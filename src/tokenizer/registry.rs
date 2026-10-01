use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use log::debug;

use super::{Result, Vocabulary, resolve_tokenizer_file};

type Slot = Arc<OnceLock<Result<Arc<Vocabulary>>>>;

#[derive(Debug)]
pub struct Vocabularies {
    shipped_dir: PathBuf,
    cache: Mutex<HashMap<String, Slot>>,
}

impl Vocabularies {
    pub fn new(shipped_dir: PathBuf) -> Vocabularies {
        Vocabularies { shipped_dir, cache: Mutex::new(HashMap::new()) }
    }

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
