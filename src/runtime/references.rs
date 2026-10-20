use std::sync::Arc;

use log::info;

use crate::auth;
use crate::chat::State;
use crate::config::{self, Config, Kind, ProviderKey};
use crate::context::ParityDeltas;

use super::writer::{Apply, Rewrite};
use super::{Result, Runtime};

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

impl Runtime {
    pub(crate) fn propagate(
        &self,
        referent: &Referent,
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
        for chat in shared.registered_chats.values_mut().chain(shared.closed.values_mut()) {
            if referent.apply(&op, &mut chat.state, config) {
                chat.unsaved.change_state_unless_fresh();
            }
        }
        let config = config.clone();
        let (applied, op) = (referent.clone(), op.clone());
        let apply: Apply = Arc::new(move |state: &mut State| applied.apply(&op, state, &config));
        let closed: Vec<Rewrite> = (shared.catalog.iter())
            .filter(|(id, _)| !shared.registered_chats.contains_key(*id) && !shared.closed.contains_key(*id))
            .map(|(id, entry)| Rewrite {
                id: id.clone(),
                label: entry.display_name.clone(),
                noun: referent.noun(),
                name: referent.name().to_owned(),
                apply: Arc::clone(&apply),
                failed: false,
            })
            .collect();
        shared.rewrites.extend(closed);
        Ok(saved)
    }
}

fn landed_name<'a>(name: &'a str, op: &'a Op) -> &'a str {
    match op {
        Op::Rename(new_name) => new_name,
        Op::Delete => name,
    }
}
