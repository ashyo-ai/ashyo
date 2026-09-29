//! Every place a referent's name lives, and the one walk that renames or deletes it there.

use log::{error, info};

use crate::chat::{self, State};
use crate::config::{self, Config, Kind};
use crate::context::ParityDeltas;
use crate::report::Chain;

use super::{Catalog, Error, Result, Runtime};

/// What is named from elsewhere, and so renamed or deleted at every site naming it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Referent {
    /// The item of the kind with the name, named by the defaults' and chats' selections.
    Preset(Kind, String),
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
        }
    }

    fn name(&self) -> &str {
        match self {
            Referent::Preset(_, name) => name,
        }
    }

    /// Change `config`'s item, returning `op` with the name as the config took it.
    fn land(&self, op: Op, config: &mut Config) -> config::Result<Op> {
        let Referent::Preset(kind, name) = self;
        match op {
            Op::Rename(new_name) => Ok(Op::Rename(config.rename_item(*kind, name, &new_name)?)),
            Op::Delete => {
                config.delete_item(*kind, name)?;
                Ok(Op::Delete)
            }
        }
    }

    /// Logs `op` as it landed; returns whether it changed the name anything holds.
    fn landed(&self, op: &Op) -> bool {
        let Referent::Preset(kind, name) = self;
        match op {
            Op::Rename(new_name) if new_name == name => {
                info!("Updated library item {kind:?} {name:?}");
                return false;
            }
            Op::Rename(new_name) => info!("Renamed library item {kind:?} {name:?} to {new_name:?}"),
            Op::Delete => info!("Deleted library item {kind:?} {name:?}"),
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
            (Referent::Preset(kind, name), Op::Rename(new_name)) => {
                state.rename_selection(*kind, name, new_name)
            }
            (Referent::Preset(kind, _), Op::Delete) => state.delete_selection(*kind, config),
        }
    }
}

/// The catalog's name for the chat with `id`, else the id.
fn label(catalog: &Catalog, id: &str) -> String {
    catalog
        .get(id)
        .map_or_else(|| id.to_owned(), |entry| entry.display_name.clone())
}

impl Runtime {
    /// Rename or delete `referent` at every site naming it, `amend` changing the config along
    /// with it under the name it ends with; returns that name. The config, the defaults, the
    /// parity, and the open chats change under the lock; the closed chats after it, each one
    /// attempted, those left naming the old name reported together.
    pub(crate) fn propagate(
        &self,
        referent: Referent,
        op: Op,
        amend: impl FnOnce(&mut Config, &str) -> config::Result<()>,
    ) -> Result<String> {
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
        let mut fail = |id: &str, label: String, failure: chat::Error| {
            error!(
                "Chat {id} still names the old {} {:?}: {}",
                referent.noun(),
                referent.name(),
                Chain(&failure)
            );
            failed.push(label);
        };
        for chat in shared.registered_chats.values_mut() {
            if referent.apply(&op, &mut chat.state, config)
                && let Err(failure) = chat::write_state(&chats_dir.join(&chat.id), &chat.state)
            {
                fail(&chat.id, label(&shared.catalog, &chat.id), failure);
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
            if let Err(failure) =
                chat::rewrite_state(&dir, |state| referent.apply(&op, state, &config))
            {
                fail(&id, label, failure);
            }
        }
        if failed.is_empty() {
            Ok(saved)
        } else {
            Err(Error::PropagationIncomplete {
                noun: referent.noun(),
                chats: failed,
            })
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
