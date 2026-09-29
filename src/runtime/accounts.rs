//! The accounts in `auth.json`, each operation under the store's own lock, never the state's.

use log::{info, warn};
use serde_json::{Value, json};

use crate::auth::{self, API_KEY, OAUTH};
use crate::chat::Chat;
use crate::config::{Config, HeldKey, HeldKeys, ProviderKey};
use crate::provider::CredentialState;
use crate::report::Chain;
use crate::text::is_blank;
use crate::view::CredentialRow;

use super::references::{Op, Referent};
use super::{Result, Runtime};

/// The account holding `held`'s key, made when none does; logged when one is made or named.
fn adopt(store: &auth::Store, held: &HeldKey) -> Result<String> {
    let account = store.adopt_key(held.provider, &held.holder, &held.key)?;
    info!(
        "Moved the API key of {:?} to {:?} account {account:?}",
        held.holder,
        held.provider.label()
    );
    Ok(account)
}

/// Each preset and the defaults name the account their API key moved to.
pub(super) fn adopt_config_keys(
    store: &auth::Store,
    config: &mut Config,
    held: HeldKeys,
) -> Result<()> {
    for held in &held.presets {
        let account = adopt(store, held)?;
        let preset = (config.connection_presets.iter_mut())
            .find(|preset| preset.name == held.holder)
            .expect("a held key's preset is loaded");
        preset.account = Some(account);
    }
    if let Some(held) = &held.defaults {
        let account = adopt(store, held)?;
        let mut defaults = config.defaults.clone();
        defaults.set_account(config, Some(&account));
        config.defaults = defaults;
    }
    Ok(())
}

/// The chat's connection names the account its API key moved to.
pub(super) fn adopt_chat_key(store: &auth::Store, chat: &mut Chat, config: &Config) -> Result<()> {
    if let Some(held) = chat.take_held_key(config) {
        let account = adopt(store, &held)?;
        chat.state.set_account(config, Some(&account));
    }
    Ok(())
}

impl Runtime {
    /// The provider's accounts, by name.
    pub fn accounts(&self, provider: ProviderKey) -> Result<Vec<String>> {
        Ok(self.auth.accounts(provider)?)
    }

    /// The account's entry, none when the provider has no such account.
    pub fn credential(&self, provider: ProviderKey, account: &str) -> Result<Option<Value>> {
        Ok(self.auth.credential(provider, account)?)
    }

    /// The count of the entry's writes this process made, which a conditional write is checked
    /// against.
    pub fn credential_generation(&self, provider: ProviderKey, account: &str) -> u64 {
        self.auth.generation(provider, account)
    }

    /// Creates the account when the provider has none by that name.
    pub fn set_credential(
        &self,
        provider: ProviderKey,
        account: &str,
        credential: Value,
    ) -> Result<()> {
        self.auth
            .set_credential(provider, account, credential, None)?;
        info!(
            "Saved the credential of {:?} account {account:?}",
            provider.label()
        );
        Ok(())
    }

    /// Refused with [`super::Error::CredentialSuperseded`] if the entry changed since
    /// `generation`.
    pub fn replace_credential(
        &self,
        provider: ProviderKey,
        account: &str,
        credential: Value,
        generation: u64,
    ) -> Result<()> {
        (self.auth).set_credential(provider, account, credential, Some(generation))?;
        info!(
            "Replaced the credential of {:?} account {account:?}",
            provider.label()
        );
        Ok(())
    }

    /// The account stays, holding nothing; refused as [`Runtime::replace_credential`] is.
    pub fn remove_credential(
        &self,
        provider: ProviderKey,
        account: &str,
        generation: u64,
    ) -> Result<()> {
        self.auth.remove_credential(provider, account, generation)?;
        info!(
            "Removed the credential of {:?} account {account:?}",
            provider.label()
        );
        Ok(())
    }

    /// An account holding nothing yet; returns its name, trimmed and its whitespace collapsed.
    pub fn add_account(&self, provider: ProviderKey, name: &str) -> Result<String> {
        let name = self.auth.add_account(provider, name)?;
        info!("Added {:?} account {name:?}", provider.label());
        Ok(name)
    }

    /// Every preset, the defaults, and every chat naming it follow, through
    /// `Runtime::propagate`; returns the name as taken.
    pub fn rename_account(&self, provider: ProviderKey, from: &str, to: &str) -> Result<String> {
        let referent = Referent::Account(provider, from.to_owned());
        self.propagate(referent, Op::Rename(to.to_owned()), |_, _| Ok(()))
    }

    /// Its entry goes, and every preset, the defaults, and every chat naming it name none,
    /// through `Runtime::propagate`. A login it holds is revoked first on a worker, from the entry
    /// read before it goes, which nothing waits on; a failed revoke is logged and ignored.
    pub fn remove_account(&self, provider: ProviderKey, name: &str) -> Result<()> {
        let entry = self.credential(provider, name)?;
        if let Some(entry) = entry.filter(|entry| entry["type"] == OAUTH) {
            let account = name.to_owned();
            let revoke = move |runtime: &Runtime| {
                if let Err(error) = provider.adapter().revoke(runtime, &entry) {
                    warn!(
                        "Revoking the login of removed {:?} account {account:?} failed, so the \
                         issuer may keep it: {}",
                        provider.label(),
                        Chain(&error)
                    );
                }
            };
            self.spawn_worker("revoke", revoke, |_, _| {});
        }
        let referent = Referent::Account(provider, name.to_owned());
        self.propagate(referent, Op::Delete, |_, _| Ok(()))
            .map(drop)
    }

    /// The API key the account holds, none when it holds none; an account the provider lacks is
    /// refused.
    pub fn api_key(&self, provider: ProviderKey, account: &str) -> Result<Option<String>> {
        let entry =
            self.credential(provider, account)?
                .ok_or_else(|| super::Error::UnknownAccount {
                    provider,
                    account: account.to_owned(),
                })?;
        let key = (entry["type"] == API_KEY)
            .then(|| entry[API_KEY].as_str())
            .flatten()
            .filter(|key| !is_blank(key));
        Ok(key.map(str::to_owned))
    }

    /// The credential row of `account` at `provider`; none without a provider.
    pub(super) fn credential_row(
        &self,
        provider: Option<ProviderKey>,
        account: Option<&str>,
    ) -> Result<Option<CredentialRow>> {
        let Some(provider) = provider else {
            return Ok(None);
        };
        let Some(account) = account else {
            return Ok(Some(CredentialRow::NoAccount));
        };
        if !self.accounts(provider)?.iter().any(|name| name == account) {
            return Ok(Some(CredentialRow::UnknownAccount(account.to_owned())));
        }
        let account = account.to_owned();
        Ok(Some(
            match provider.adapter().credential_state(self, &account) {
                CredentialState::Key { present } => CredentialRow::Key { account, present },
                CredentialState::Login { logged_in } => CredentialRow::Login { account, logged_in },
            },
        ))
    }

    /// Saves `key` to the account, or with a blank one leaves it holding nothing.
    pub fn save_api_key(&self, provider: ProviderKey, account: &str, key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            let generation = self.credential_generation(provider, account);
            return self.remove_credential(provider, account, generation);
        }
        self.set_credential(provider, account, json!({"type": API_KEY, API_KEY: key}))
    }
}
