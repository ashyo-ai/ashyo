use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use uuid::Uuid;

use crate::chat::{self, Chat};
use crate::config::{Kind, Protocol, ProviderKey};
use crate::rules::Shown;
use crate::view::{self, ChatSettings, ChatStatus, ChatView, LibraryItem, LoadView, TreeView, TurnView};

use super::{CatalogEntry, Error, Result, Runtime};

type Stat = Result<(i64, i64, u64, u32), io::ErrorKind>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Checked {
    opening: u64,
    revision: u64,
    auth: Stat,
}

fn stat(path: &Path) -> Stat {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.kind())?;
    Ok((metadata.mtime(), metadata.mtime_nsec(), metadata.size(), metadata.mode()))
}

pub(super) fn view_turn(chat: &Chat, turn_id: Uuid) -> chat::Result<TurnView> {
    Ok(TurnView::new(chat.find_turn(turn_id)?, chat.turn_position(turn_id)?))
}

pub(super) fn changed<R>(
    chat: &mut Chat,
    turn_id: Uuid,
    change: impl FnOnce(&mut Chat) -> chat::Result<R>,
) -> chat::Result<(R, TurnView)> {
    let position = chat.position(chat.follow(turn_id));
    let changed = change(chat)?;
    let view = match position.and_then(|position| Some((position, chat.path_turn(position)?))) {
        Some((position, turn)) => {
            let was = (turn.id != turn_id).then_some(turn_id);
            TurnView { was, ..TurnView::new(turn, position) }
        }
        None => view_turn(chat, chat.follow(turn_id))?,
    };
    Ok((changed, view))
}

impl Runtime {
    pub fn chat_view(&self, id: &str) -> Result<ChatView> {
        let mut shared = self.lock();
        let temporary = shared.is_temporary(id);
        let config = shared.config.clone();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(ChatView::new(chat, &config, temporary))
    }

    pub fn load_view(&self, chat_id: &str, top: Option<Uuid>) -> Option<LoadView> {
        self.lock().open_chat(chat_id).map(|chat| LoadView::new(chat, top))
    }

    pub fn turn_view(&self, chat_id: &str, turn_id: Uuid) -> Result<TurnView> {
        Ok(self.with_chat(chat_id, |chat| view_turn(chat, turn_id))??)
    }

    pub fn tree_view(&self, id: &str) -> Result<TreeView> {
        self.with_chat(id, |chat| TreeView::new(chat))
    }

    pub fn tree_revision(&self, id: &str) -> Result<(u64, Option<Uuid>)> {
        self.with_chat(id, |chat| (chat.revision(), chat.leaf()))
    }

    pub fn chat_settings(&self, id: &str) -> Result<ChatSettings> {
        let settings = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
            ChatSettings::new(&chat.state, &config)?
        };
        self.with_credential(settings)
    }

    pub fn chat_status(&self, id: &str) -> Result<ChatStatus> {
        let auth = stat(&self.paths.credentials_file);
        let (checked, built) = {
            let shared = self.lock();
            let chat = shared.chat(id).ok_or(Error::ChatNotLoaded)?;
            let checked = Checked { opening: chat.opening, revision: shared.revision, auth };
            let status = || ChatStatus::new(&chat.state, &shared.config);
            if shared.checked.get(id) == Some(&checked) {
                return Ok(status()?);
            }
            (checked, ChatSettings::new(&chat.state, &shared.config).and_then(|settings| Ok((settings, status()?))))
        };
        let status = (built.map_err(Error::from)).and_then(|(settings, status)| {
            self.credential_row(settings.connection_provider, settings.connection_account())?;
            Ok(status)
        });
        let mut shared = self.lock();
        let shared = &mut *shared;
        match status {
            Ok(_) => shared.checked.insert(id.to_owned(), checked),
            Err(_) => shared.checked.remove(id),
        };
        let (chats, temporary) = (&shared.registered_chats, &shared.temporary_chat);
        shared.checked.retain(|id, _| chats.contains_key(id) || temporary.as_ref().is_some_and(|chat| chat.id == *id));
        status
    }

    pub fn shown_rules(&self, id: &str) -> Result<Shown> {
        let shared = self.lock();
        let chat = shared.chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(Shown::new(chat, &shared.config)?)
    }

    pub fn participants(&self, id: &str) -> Result<String> {
        let shared = self.lock();
        let chat = shared.chat(id).ok_or(Error::ChatNotLoaded)?;
        let (state, config) = (&chat.state, &shared.config);
        Ok(format!("{} / {}", state.persona(config)?.name, state.character(config)?.name))
    }

    pub fn default_settings(&self) -> Result<ChatSettings> {
        let settings = {
            let config = &self.lock().config;
            ChatSettings::new(&config.defaults, config)?
        };
        self.with_credential(settings)
    }

    fn with_credential(&self, mut settings: ChatSettings) -> Result<ChatSettings> {
        let provider = settings.connection_provider;
        let account = settings.connection_account().map(str::to_owned);
        settings.connection_credential = self.credential_row(provider, account.as_deref())?;
        Ok(settings)
    }

    pub fn list_chats(&self) -> Vec<CatalogEntry> {
        let shared = self.lock();
        view::list_chats(&shared.catalog, &shared.config.ui)
    }

    pub fn library_item(
        &self,
        kind: Kind,
        name: Option<&str>,
        provider: Option<Option<ProviderKey>>,
        protocol: Option<Protocol>,
    ) -> Result<LibraryItem> {
        let config = &self.lock().config;
        Ok(view::library_item(config, kind, name, provider, protocol)?)
    }
}
