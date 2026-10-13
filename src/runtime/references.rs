use log::{error, info};

use crate::auth;
use crate::chat::{self, State};
use crate::config::{self, Config, Kind, ProviderKey};
use crate::context::ParityDeltas;
use crate::report::Chain;

use super::{Catalog, Error, Result, Runtime, catalog};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Referent {
    Preset(Kind, String),
    Account(ProviderKey, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Rename(String),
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

    fn rekey(&self, op: &Op, parity: &mut ParityDeltas) {
        if let (Referent::Preset(Kind::InstructTemplate, name), Op::Rename(new_name)) = (self, op) {
            parity.rename_instruct_template(name, new_name);
        }
    }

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

fn label(catalog: &Catalog, id: &str) -> String {
    catalog.get(id).map_or_else(|| id.to_owned(), |entry| entry.display_name.clone())
}

impl Runtime {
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
            let rewritten = self
                .migrate_chat(&id)
                .and_then(|path| Ok(chat::rewrite_state(&path, |state| referent.apply(&op, state, &config))?));
            match rewritten {
                Ok(true) => written.push(id),
                Ok(false) => {}
                Err(failure) => fail(&id, label, failure),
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

fn landed_name<'a>(name: &'a str, op: &'a Op) -> &'a str {
    match op {
        Op::Rename(new_name) => new_name,
        Op::Delete => name,
    }
}
