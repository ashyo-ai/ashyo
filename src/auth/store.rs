use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use super::{Error, NO_CREDENTIAL, Result, VERSION};
use crate::chat::collapse_extra_whitespace;
use crate::provider::ProviderKey;
use crate::storage::{Name, Storage};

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

pub struct Store {
    storage: Arc<dyn Storage>,
    writing: Mutex<()>,
}

impl Store {
    pub fn new(storage: Arc<dyn Storage>) -> Store {
        Store { storage, writing: Mutex::new(()) }
    }

    pub fn load(&self) -> Result<Sidecar> {
        let Some(text) = self.storage.read(Name::Credentials)? else {
            return Ok(Sidecar::default());
        };
        let path = self.storage.place(Name::Credentials);
        let value = serde_json::from_str(&text).map_err(|error| Error::Parse { path: path.clone(), error })?;
        envelope(value, &path)
    }

    pub fn write(&self, sidecar: &Sidecar) -> Result<()> {
        Ok(self.storage.write(Name::Credentials, &sidecar.to_text())?)
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<R>(&self, change: impl FnOnce(&mut Sidecar) -> Result<(R, bool)>) -> Result<R> {
        let _lock = self.lock();
        let mut sidecar = self.load()?;
        let (result, written) = change(&mut sidecar)?;
        if written {
            self.write(&sidecar)?;
        }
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

    pub(crate) fn set_credential(&self, provider: ProviderKey, account: &str, credential: Value) -> Result<()> {
        if !is_credential(&credential) {
            return Err(Error::InvalidCredential);
        }
        let account = account_name(account)?;
        self.change(|sidecar| {
            sidecar.provider_mut(provider.name()).insert(account, credential);
            Ok(((), true))
        })
    }

    pub(crate) fn remove_credential(&self, provider: ProviderKey, account: &str) -> Result<()> {
        self.change(|sidecar| {
            let entry =
                (sidecar.provider_mut(provider.name()).get_mut(account)).ok_or_else(|| unknown(provider, account))?;
            *entry = json!({"type": NO_CREDENTIAL});
            Ok(((), true))
        })
    }

    pub(crate) fn add_account(&self, provider: ProviderKey, name: &str) -> Result<String> {
        let name = account_name(name)?;
        self.change(|sidecar| {
            let accounts = sidecar.provider_mut(provider.name());
            if accounts.contains_key(&name) {
                return Err(Error::NameTaken { name });
            }
            accounts.insert(name.clone(), json!({"type": NO_CREDENTIAL}));
            Ok((name, true))
        })
    }

    pub(crate) fn rename_account(&self, provider: ProviderKey, from: &str, to: &str) -> Result<String> {
        let to = account_name(to)?;
        self.change(|sidecar| {
            let accounts = sidecar.provider_mut(provider.name());
            if !accounts.contains_key(from) {
                return Err(unknown(provider, from));
            }
            if to == from {
                return Ok((to, false));
            }
            if accounts.contains_key(&to) {
                return Err(Error::NameTaken { name: to });
            }
            let entries = std::mem::take(accounts);
            *accounts = (entries.into_iter())
                .map(|(name, entry)| if name == from { (to.clone(), entry) } else { (name, entry) })
                .collect();
            Ok((to, true))
        })
    }

    pub(crate) fn remove_account(&self, provider: ProviderKey, name: &str) -> Result<()> {
        self.change(|sidecar| {
            let accounts = sidecar.provider_mut(provider.name());
            accounts.shift_remove(name).ok_or_else(|| unknown(provider, name))?;
            if accounts.is_empty() {
                let providers = sidecar.root.get_mut(ACCOUNTS).and_then(Value::as_object_mut);
                providers.expect("a loaded envelope").shift_remove(provider.name());
            }
            Ok(((), true))
        })
    }
}
