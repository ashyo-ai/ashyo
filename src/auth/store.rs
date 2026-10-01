use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use super::{API_KEY, Error, NO_CREDENTIAL, Result, VERSION};
use crate::chat::collapse_extra_whitespace;
use crate::files::{create_dir_with_mode, io_error, read_optional, write_atomic_with_mode};
use crate::provider::ProviderKey;

const ACCOUNTS: &str = "accounts";

#[derive(Debug, Clone, PartialEq)]
pub struct Sidecar {
    root: Map<String, Value>,
}

impl Default for Sidecar {
    fn default() -> Self {
        Sidecar {
            root: Map::from_iter([
                ("version".to_owned(), Value::from(VERSION)),
                (ACCOUNTS.to_owned(), Value::Object(Map::new())),
            ]),
        }
    }
}

impl Sidecar {
    fn providers(&self) -> Option<&Map<String, Value>> {
        self.root.get(ACCOUNTS).and_then(Value::as_object)
    }

    fn provider(&self, provider: &str) -> Option<&Map<String, Value>> {
        self.providers()?.get(provider).and_then(Value::as_object)
    }

    pub fn accounts(&self, provider: &str) -> Vec<String> {
        self.provider(provider).map(|accounts| accounts.keys().cloned().collect()).unwrap_or_default()
    }

    pub fn entry(&self, provider: &str, account: &str) -> Option<&Value> {
        self.provider(provider)?.get(account)
    }

    fn provider_mut(&mut self, provider: &str) -> &mut Map<String, Value> {
        let providers = self.root.entry(ACCOUNTS).or_insert_with(|| Value::Object(Map::new()));
        let providers = providers.as_object_mut().expect("a loaded envelope");
        providers
            .entry(provider)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("a loaded envelope")
    }

    fn to_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(&self.root).expect("a JSON value serializes");
        text.push('\n');
        text
    }
}

fn envelope(value: Value, path: &Path) -> Result<Sidecar> {
    let invalid = |at: &str| Error::Envelope { path: path.to_owned(), at: at.to_owned() };
    let Value::Object(root) = value else {
        return Err(invalid("the top level"));
    };
    if root.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(Error::Version { path: path.to_owned() });
    }
    if let Some(providers) = root.get(ACCOUNTS) {
        let providers = providers.as_object().ok_or_else(|| invalid(ACCOUNTS))?;
        for (provider, accounts) in providers {
            let at = format!("{ACCOUNTS}.{provider}");
            let accounts = accounts.as_object().ok_or_else(|| invalid(&at))?;
            for (account, entry) in accounts {
                if !is_credential(entry) {
                    return Err(invalid(&format!("{at}.{account}")));
                }
            }
        }
    }
    Ok(Sidecar { root })
}

fn is_credential(entry: &Value) -> bool {
    entry.as_object().is_some_and(|entry| entry.get("type").is_some_and(Value::is_string))
}

fn account_name(name: &str) -> Result<String> {
    let name = collapse_extra_whitespace(name);
    if name.is_empty() {
        return Err(Error::NameRequired);
    }
    Ok(name)
}

fn unknown(provider: ProviderKey, account: &str) -> Error {
    Error::UnknownAccount { provider, account: account.to_owned() }
}

type Generations = HashMap<(String, String), u64>;

pub struct Store {
    path: PathBuf,
    generations: Mutex<Generations>,
    refreshing: Mutex<()>,
}

impl Store {
    pub fn new(path: PathBuf) -> Store {
        Store { path, generations: Mutex::new(HashMap::new()), refreshing: Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Sidecar> {
        let path = &self.path;
        let metadata = match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Sidecar::default());
            }
            result => result.map_err(io_error(path))?,
        };
        if !metadata.file_type().is_file() {
            return Err(Error::NotRegular { path: path.to_owned() });
        }
        let mode = metadata.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(Error::Permissions { path: path.to_owned(), mode });
        }
        let Some(text) = read_optional(path)? else {
            return Ok(Sidecar::default());
        };
        let value = serde_json::from_str(&text).map_err(|source| Error::Parse { path: path.to_owned(), source })?;
        envelope(value, path)
    }

    pub fn write(&self, sidecar: &Sidecar) -> Result<()> {
        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            create_dir_with_mode(dir, 0o700)?;
        }
        Ok(write_atomic_with_mode(&self.path, &sidecar.to_text(), 0o600)?)
    }

    fn lock(&self) -> MutexGuard<'_, Generations> {
        self.generations.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<R>(
        &self,
        change: impl FnOnce(&mut Sidecar, &Generations) -> Result<(R, Vec<(String, String)>)>,
    ) -> Result<R> {
        let mut generations = self.lock();
        let mut sidecar = self.load()?;
        let (result, written) = change(&mut sidecar, &generations)?;
        if written.is_empty() {
            return Ok(result);
        }
        for entry in written {
            *generations.entry(entry).or_default() += 1;
        }
        self.write(&sidecar)?;
        Ok(result)
    }

    pub(crate) fn accounts(&self, provider: ProviderKey) -> Result<Vec<String>> {
        let _lock = self.lock();
        let mut accounts = self.load()?.accounts(provider.name());
        accounts.sort_by_cached_key(|name| name.to_lowercase());
        Ok(accounts)
    }

    pub(crate) fn credential(&self, provider: ProviderKey, account: &str) -> Result<Option<Value>> {
        let _lock = self.lock();
        Ok(self.load()?.entry(provider.name(), account).cloned())
    }

    pub(crate) fn credential_generation(&self, provider: ProviderKey, account: &str) -> Result<(Option<Value>, u64)> {
        let generations = self.lock();
        let entry = self.load()?.entry(provider.name(), account).cloned();
        let key = (provider.name().to_owned(), account.to_owned());
        Ok((entry, generations.get(&key).copied().unwrap_or(0)))
    }

    pub(crate) fn refresh_slot(&self) -> MutexGuard<'_, ()> {
        self.refreshing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn generation(&self, provider: ProviderKey, account: &str) -> u64 {
        let key = (provider.name().to_owned(), account.to_owned());
        self.lock().get(&key).copied().unwrap_or(0)
    }

    pub(crate) fn set_credential(
        &self,
        provider: ProviderKey,
        account: &str,
        credential: Value,
        generation: Option<u64>,
    ) -> Result<()> {
        if !is_credential(&credential) {
            return Err(Error::InvalidCredential);
        }
        let account = account_name(account)?;
        let key = (provider.name().to_owned(), account.clone());
        self.change(|sidecar, generations| {
            check_generation(generations, &key, generation)?;
            sidecar.provider_mut(provider.name()).insert(account, credential);
            Ok(((), vec![key]))
        })
    }

    pub(crate) fn remove_credential(&self, provider: ProviderKey, account: &str, generation: u64) -> Result<()> {
        let key = (provider.name().to_owned(), account.to_owned());
        self.change(|sidecar, generations| {
            check_generation(generations, &key, Some(generation))?;
            let entry =
                (sidecar.provider_mut(provider.name()).get_mut(account)).ok_or_else(|| unknown(provider, account))?;
            *entry = json!({"type": NO_CREDENTIAL});
            Ok(((), vec![key]))
        })
    }

    pub(crate) fn add_account(&self, provider: ProviderKey, name: &str) -> Result<String> {
        let name = account_name(name)?;
        self.change(|sidecar, _| {
            let accounts = sidecar.provider_mut(provider.name());
            if accounts.contains_key(&name) {
                return Err(Error::NameTaken { name });
            }
            accounts.insert(name.clone(), json!({"type": NO_CREDENTIAL}));
            let key = (provider.name().to_owned(), name.clone());
            Ok((name, vec![key]))
        })
    }

    pub(crate) fn rename_account(&self, provider: ProviderKey, from: &str, to: &str) -> Result<String> {
        let to = account_name(to)?;
        self.change(|sidecar, _| {
            let accounts = sidecar.provider_mut(provider.name());
            if !accounts.contains_key(from) {
                return Err(unknown(provider, from));
            }
            if to == from {
                return Ok((to, Vec::new()));
            }
            if accounts.contains_key(&to) {
                return Err(Error::NameTaken { name: to });
            }
            let entries = std::mem::take(accounts);
            *accounts = (entries.into_iter())
                .map(|(name, entry)| match name == from {
                    true => (to.clone(), entry),
                    false => (name, entry),
                })
                .collect();
            let key = |name: &str| (provider.name().to_owned(), name.to_owned());
            Ok((to.clone(), vec![key(from), key(&to)]))
        })
    }

    pub(crate) fn remove_account(&self, provider: ProviderKey, name: &str) -> Result<()> {
        self.change(|sidecar, _| {
            let accounts = sidecar.provider_mut(provider.name());
            accounts.shift_remove(name).ok_or_else(|| unknown(provider, name))?;
            if accounts.is_empty() {
                let providers = sidecar.root.get_mut(ACCOUNTS).and_then(Value::as_object_mut);
                providers.expect("a loaded envelope").shift_remove(provider.name());
            }
            Ok(((), vec![(provider.name().to_owned(), name.to_owned())]))
        })
    }

    pub(crate) fn adopt_key(&self, provider: ProviderKey, name: &str, key: &str) -> Result<String> {
        let base = account_name(name).unwrap_or_else(|_| "Account".to_owned());
        self.change(|sidecar, _| {
            let accounts = sidecar.provider_mut(provider.name());
            let holding =
                accounts.iter().find(|(_, entry)| entry["type"] == API_KEY && entry[API_KEY].as_str() == Some(key));
            if let Some((name, _)) = holding {
                return Ok((name.clone(), Vec::new()));
            }
            let name = (1..)
                .map(|n| match n {
                    1 => base.clone(),
                    n => format!("{base}-{n}"),
                })
                .find(|name| !accounts.contains_key(name))
                .expect("some suffix is free");
            accounts.insert(name.clone(), json!({"type": API_KEY, API_KEY: key}));
            let written = (provider.name().to_owned(), name.clone());
            Ok((name, vec![written]))
        })
    }
}

fn check_generation(generations: &Generations, key: &(String, String), generation: Option<u64>) -> Result<()> {
    match generation {
        Some(generation) if generations.get(key).copied().unwrap_or(0) != generation => Err(Error::Superseded),
        _ => Ok(()),
    }
}
