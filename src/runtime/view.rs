//! Each view is read from the config and chats under the runtime's lock.

use crate::chat::{self, Chat};
use crate::config::{Kind, Protocol, ProviderKey};
use crate::view::{
    self, ChatList, ChatQuery, ChatSettings, ChatView, LibraryItem, TransportView, TreeView,
    TurnView,
};

use super::{Error, Result, Runtime};

/// On any branch, at its index on its branch.
pub(super) fn view_turn(chat: &Chat, turn_id: &str) -> chat::Result<TurnView> {
    Ok(TurnView::new(
        chat.find_turn(turn_id)?,
        chat.turn_position(turn_id)?,
    ))
}

impl Runtime {
    pub fn chat_view(&self, id: &str) -> Result<ChatView> {
        let mut shared = self.lock();
        let temporary = shared.is_temporary(id);
        let config = shared.config.clone();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(ChatView::new(chat, &config, temporary))
    }

    pub fn turn_view(&self, chat_id: &str, turn_id: &str) -> Result<TurnView> {
        Ok(self.with_chat(chat_id, |chat| view_turn(chat, turn_id))??)
    }

    pub fn tree_view(&self, id: &str) -> Result<TreeView> {
        self.with_chat(id, |chat| TreeView::new(chat))
    }

    /// With the credential row of its effective account, read from `auth.json` after the lock.
    pub fn chat_settings(&self, id: &str) -> Result<ChatSettings> {
        let settings = {
            let mut shared = self.lock();
            let config = shared.config.clone();
            let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
            ChatSettings::new(&chat.state, &config)?
        };
        self.with_credential(settings)
    }

    /// The same settings a chat's are, read from the defaults.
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

    pub fn list_chats(&self, query: &ChatQuery) -> ChatList {
        view::list_chats(&self.lock().catalog, query)
    }

    /// A connection preset shows `provider`'s fields in place of its own, and speaks `protocol`.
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

    pub fn transport_view(&self) -> TransportView {
        TransportView::from(&self.transport_status())
    }
}
