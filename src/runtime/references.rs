//! Every place a referent's name lives, and the one walk that renames or deletes it there.
//!
//! A preset's sites: the defaults, the temporary chat, the open chats, the catalogued closed chats,
//! and the parity deltas an instruct template keys. An account's: its provider's connection
//! presets, and the `account` overrides of the defaults and of every chat on its provider.

use log::{error, info};

use crate::auth;
use crate::chat::{self, State};
use crate::config::{self, Config, Kind, ProviderKey};
use crate::context::ParityDeltas;
use crate::report::Chain;

use super::{Catalog, Error, Result, Runtime, catalog};

/// What is named from elsewhere, and so renamed or deleted at every site naming it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Referent {
    /// The item of the kind with the name, named by the defaults' and chats' selections.
    Preset(Kind, String),
    /// The provider's account with the name, named by the provider's connection presets and the
    /// defaults' and chats' `account` overrides.
    Account(ProviderKey, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// To the name, trimmed as the config trims it.
    Rename(String),
    /// Each reference resolved as a load resolves one naming nothing.
    Delete,
}

impl Referent {
    fn noun(&self) -> String {
        match self {
            Referent::Preset(kind, _) => kind.to_string(),
            Referent::Account(..) => "account".to_owned(),
        }
    }

    fn name(&self) -> &str {
        match self {
            Referent::Preset(_, name) | Referent::Account(_, name) => name,
        }
    }

    /// Change the store, which an account lives in, before anything names the change; returns
    /// `op` with the name as the store took it. A failure changes nothing.
    fn store(&self, op: Op, store: &auth::Store) -> Result<Op> {
        let Referent::Account(provider, name) = self else {
            return Ok(op);
        };
        Ok(match op {
            Op::Rename(new_name) => Op::Rename(store.rename_account(*provider, name, &new_name)?),
            Op::Delete => {
                store.remove_account(*provider, name)?;
                Op::Delete
            }
        })
    }

    /// Change `config`'s item or the presets naming the account, returning `op` with the name as
    /// the config took it.
    fn land(&self, op: Op, config: &mut Config) -> config::Result<Op> {
        match (self, op) {
            (Referent::Preset(kind, name), Op::Rename(new_name)) => {
                Ok(Op::Rename(config.rename_item(*kind, name, &new_name)?))
            }
            (Referent::Preset(kind, name), Op::Delete) => {
                config.delete_item(*kind, name)?;
                Ok(Op::Delete)
            }
            (Referent::Account(provider, name), Op::Rename(new_name)) => {
                config.rename_account(*provider, name, &new_name);
                Ok(Op::Rename(new_name))
            }
            (Referent::Account(provider, name), Op::Delete) => {
                config.clear_account(*provider, name);
                Ok(Op::Delete)
            }
        }
    }

    /// Logs `op` as it landed; returns whether it changed the name anything holds.
    fn landed(&self, op: &Op) -> bool {
        let (what, name) = match self {
            Referent::Preset(kind, name) => (format!("library item {kind:?}"), name),
            Referent::Account(provider, name) => (format!("{:?} account", provider.label()), name),
        };
        match op {
            Op::Rename(new_name) if new_name == name => {
                info!("Updated {what} {name:?}");
                return false;
            }
            Op::Rename(new_name) => info!("Renamed {what} {name:?} to {new_name:?}"),
            Op::Delete => info!("Deleted {what} {name:?}"),
        }
        true
    }

    /// Rekey the parity deltas an instruct template rename names.
    fn rekey(&self, op: &Op, parity: &mut ParityDeltas) {
        if let (Referent::Preset(Kind::InstructTemplate, name), Op::Rename(new_name)) = (self, op) {
            parity.rename_instruct_template(name, new_name);
        }
    }

    /// Apply `op`, as it landed in `config`, to `state`; returns whether it changed.
    fn apply(&self, op: &Op, state: &mut State, config: &Config) -> bool {
        match (self, op) {
            (Referent::Preset(kind, name), Op::Rename(new_name)) => state.rename_selection(*kind, name, new_name),
            (Referent::Preset(kind, _), Op::Delete) => state.delete_selection(*kind, config),
            (Referent::Account(provider, name), Op::Rename(new_name)) => {
                state.rename_account_override(config, *provider, name, new_name)
            }
            (Referent::Account(provider, name), Op::Delete) => state.clear_account_override(config, *provider, name),
        }
    }
}

/// The catalog's name for the chat with `id`, else the id.
fn label(catalog: &Catalog, id: &str) -> String {
    catalog.get(id).map_or_else(|| id.to_owned(), |entry| entry.display_name.clone())
}

impl Runtime {
    /// Rename or delete `referent` at every site naming it, `amend` changing the config along
    /// with it under the name it ends with; returns that name. An account's store changes first,
    /// its failure failing the whole; then the config, the defaults, the parity, and the open
    /// chats under the lock; the closed chats after it, each one attempted, those left naming the
    /// old name reported together.
    pub(crate) fn propagate(
        &self,
        referent: Referent,
        op: Op,
        amend: impl FnOnce(&mut Config, &str) -> config::Result<()>,
    ) -> Result<String> {
        let op = referent.store(op, &self.auth)?;
        let mut guard = self.lock();
        let shared = &mut *guard;
        let op = self.commit_config(shared, |config| {
            let op = referent.land(op, config)?;
            amend(config, landed_name(referent.name(), &op))?;
            let mut defaults = config.defaults.clone();
            referent.apply(&op, &mut defaults, config);
            config.defaults = defaults;
            Ok::<_, config::Error>(op)
        })?;
        let saved = landed_name(referent.name(), &op).to_owned();
        if !referent.landed(&op) {
            return Ok(saved);
        }
        referent.rekey(&op, &mut shared.providers.parity);
        let config = &shared.config;
        if let Some(chat) = &mut shared.temporary_chat {
            referent.apply(&op, &mut chat.state, config);
        }
        let chats_dir = &self.paths.chats_dir;
        let mut failed = Vec::new();
        let mut fail = |id: &str, label: String, failure: Error| {
            error!("Chat {id} still names the old {} {:?}: {}", referent.noun(), referent.name(), Chain(&failure));
            failed.push(label);
        };
        let mut written = Vec::new();
        for chat in shared.registered_chats.values_mut() {
            if referent.apply(&op, &mut chat.state, config) {
                let dir = chats_dir.join(&chat.id);
                match chat::write_state(&dir, &chat.state).and_then(|()| chat::summarize_state(&dir, &chat.state)) {
                    Ok(()) => written.push(chat.id.clone()),
                    Err(failure) => fail(&chat.id, label(&shared.catalog, &chat.id), failure.into()),
                }
            }
        }
        let closed: Vec<(String, String)> = (shared.catalog.iter())
            .filter(|(id, _)| !shared.registered_chats.contains_key(*id))
            .map(|(id, entry)| (id.clone(), entry.display_name.clone()))
            .collect();
        let config = config.clone();
        drop(guard);
        for (id, label) in closed {
            let dir = chats_dir.join(&id);
            match chat::rewrite_state(&dir, |state| referent.apply(&op, state, &config)) {
                Ok(true) => written.push(id),
                Ok(false) => {}
                Err(failure) => fail(&id, label, failure.into()),
            }
        }
        let mut shared = self.lock();
        for id in written {
            if let Err(failure) = catalog::catalog_chat(chats_dir, &mut shared.catalog, &id) {
                fail(&id, label(&shared.catalog, &id), failure);
            }
        }
        if failed.is_empty() {
            Ok(saved)
        } else {
            Err(Error::PropagationIncomplete { noun: referent.noun(), chats: failed })
        }
    }
}

/// The referent's name once `op` landed.
fn landed_name<'a>(name: &'a str, op: &'a Op) -> &'a str {
    match op {
        Op::Rename(new_name) => new_name,
        Op::Delete => name,
    }
}
