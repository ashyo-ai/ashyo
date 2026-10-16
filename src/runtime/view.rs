use crate::chat::{self, Chat};
use crate::config::{Kind, Protocol, ProviderKey};
use crate::view::{self, ChatSettings, ChatView, LibraryItem, LoadView, TreeView, TurnView};

use super::{CatalogEntry, Error, Result, Runtime};

pub(super) fn view_turn(chat: &Chat, turn_id: &str) -> chat::Result<TurnView> {
    Ok(TurnView::new(chat.find_turn(turn_id)?, chat.turn_position(turn_id)?))
}

pub(super) fn changed<R>(
    chat: &mut Chat,
    turn_id: &str,
    change: impl FnOnce(&mut Chat) -> chat::Result<R>,
) -> chat::Result<(R, TurnView)> {
    let position = chat.position(&chat.follow(turn_id));
    let changed = change(chat)?;
    let view = match position.and_then(|position| Some((position, chat.path_turn(position)?))) {
        Some((position, turn)) => {
            let was = (turn.id != turn_id).then(|| turn_id.to_owned());
            TurnView { was, ..TurnView::new(turn, position) }
        }
        None => view_turn(chat, &chat.follow(turn_id))?,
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

    pub fn load_view(&self, chat_id: &str, top: Option<&str>) -> Option<LoadView> {
        self.lock().open_chat(chat_id).map(|chat| LoadView::new(chat, top))
    }

    pub fn turn_view(&self, chat_id: &str, turn_id: &str) -> Result<TurnView> {
        Ok(self.with_chat(chat_id, |chat| view_turn(chat, turn_id))??)
    }

    pub fn tree_view(&self, id: &str) -> Result<TreeView> {
        self.with_chat(id, |chat| TreeView::new(chat))
    }

    pub fn tree_revision(&self, id: &str) -> Result<(u64, Option<String>)> {
        self.with_chat(id, |chat| (chat.revision(), chat.leaf().map(str::to_owned)))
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

    pub fn participants(&self, id: &str) -> Result<String> {
        let shared = self.lock();
        let chat = match &shared.temporary_chat {
            Some(chat) if chat.id == id => chat,
            _ => shared.registered_chats.get(id).ok_or(Error::ChatNotLoaded)?,
        };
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
