use log::{info, warn};
use serde_json::{Value, json};

use crate::auth::{API_KEY, OAUTH};
use crate::chat::Chat;
use crate::config::{Config, ProviderKey};
use crate::report::Chain;
use crate::text::is_blank;
use crate::view::CredentialRow;

use super::references::{Op, Referent};
use super::{Result, Runtime};

impl Runtime {
    pub fn accounts(&self, provider: ProviderKey) -> Result<Vec<String>> {
        Ok(self.auth.accounts(provider)?)
    }

    pub fn credential(&self, provider: ProviderKey, account: &str) -> Result<Option<Value>> {
        Ok(self.auth.credential(provider, account)?)
    }

    pub fn credential_generation(&self, provider: ProviderKey, account: &str) -> u64 {
        self.auth.generation(provider, account)
    }

    pub fn set_credential(&self, provider: ProviderKey, account: &str, credential: Value) -> Result<()> {
        self.auth.set_credential(provider, account, credential, None)?;
        info!("Saved the credential of {:?} account {account:?}", provider.label());
        Ok(())
    }

    pub fn remove_credential(&self, provider: ProviderKey, account: &str, generation: u64) -> Result<()> {
        self.auth.remove_credential(provider, account, generation)?;
        info!("Removed the credential of {:?} account {account:?}", provider.label());
        Ok(())
    }

    pub fn add_account(&self, provider: ProviderKey, name: &str) -> Result<String> {
        let name = self.auth.add_account(provider, name)?;
        info!("Added {:?} account {name:?}", provider.label());
        Ok(name)
    }

    pub fn rename_account(&self, provider: ProviderKey, from: &str, to: &str) -> Result<String> {
        let referent = Referent::Account(provider, from.to_owned());
        self.propagate(&referent, Op::Rename(to.to_owned()), |_, _| Ok(()))
    }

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
        self.propagate(&referent, Op::Delete, |_, _| Ok(())).map(drop)
    }

    pub(super) fn forget_unknown_account(&self, chat: &mut Chat, config: &Config) {
        let Some((provider, account)) = chat.state.account_override(config) else {
            return;
        };
        match self.accounts(provider) {
            Ok(accounts) if accounts.contains(&account) => {}
            Ok(_) => {
                if chat.state.clear_account_override(config, provider, &account) {
                    chat.unsaved.change_state_unless_fresh();
                }
            }
            Err(error) => warn!("Could not check the account of chat {}: {}", chat.id, Chain(&error)),
        }
    }

    pub fn api_key(&self, provider: ProviderKey, account: &str) -> Result<Option<String>> {
        let entry = self
            .credential(provider, account)?
            .ok_or_else(|| super::Error::UnknownAccount { provider, account: account.to_owned() })?;
        let key = (entry["type"] == API_KEY).then(|| entry[API_KEY].as_str()).flatten().filter(|key| !is_blank(key));
        Ok(key.map(str::to_owned))
    }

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
        let state = provider.adapter().credential_state(self, account);
        Ok(Some(CredentialRow::Known { account: account.to_owned(), state }))
    }

    pub fn save_api_key(&self, provider: ProviderKey, account: &str, key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            let generation = self.credential_generation(provider, account);
            return self.remove_credential(provider, account, generation);
        }
        self.set_credential(provider, account, json!({"type": API_KEY, API_KEY: key}))
    }
}
