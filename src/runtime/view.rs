//! The views the runtime hands a frontend, each read from its config and chats under its lock.

use crate::chat::{self, Chat};
use crate::config::{Kind, Protocol, ProviderKey};
use crate::view::{
    self, ChatList, ChatQuery, ChatSettings, ChatView, LibraryItem, TransportView, TreeView,
    TurnView,
};

use super::{Error, Result, Runtime};

/// The turn with `turn_id` of `chat`, on any branch, as a frontend shows it, at its index on its
/// branch.
pub(super) fn view_turn(chat: &Chat, turn_id: &str) -> chat::Result<TurnView> {
    Ok(TurnView::new(
        chat.find_turn(turn_id)?,
        chat.turn_position(turn_id)?,
    ))
}

impl Runtime {
    /// The open chat with `id` as a frontend shows it.
    pub fn chat_view(&self, id: &str) -> Result<ChatView> {
        let mut shared = self.lock();
        let temporary = shared.is_temporary(id);
        let config = shared.config.clone();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(ChatView::new(chat, &config, temporary))
    }

    /// The turn with `turn_id` of the open chat with `chat_id` as a frontend shows it.
    pub fn turn_view(&self, chat_id: &str, turn_id: &str) -> Result<TurnView> {
        Ok(self.with_chat(chat_id, |chat| view_turn(chat, turn_id))??)
    }

    /// The turn tree of the open chat with `id` as a frontend draws it.
    pub fn tree_view(&self, id: &str) -> Result<TreeView> {
        self.with_chat(id, |chat| TreeView::new(chat))
    }

    /// The settings of the open chat with `id` as a frontend edits them.
    pub fn chat_settings(&self, id: &str) -> Result<ChatSettings> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(id).ok_or(Error::ChatNotLoaded)?;
        Ok(ChatSettings::new(&chat.state, &config)?)
    }

    /// The config's chat defaults as a frontend edits them with no chat open: the same settings
    /// a chat's are, read from the defaults.
    pub fn default_settings(&self) -> Result<ChatSettings> {
        let config = &self.lock().config;
        Ok(ChatSettings::new(&config.defaults, config)?)
    }

    /// The page of the chat catalog `query` asks for.
    pub fn list_chats(&self, query: &ChatQuery) -> ChatList {
        view::list_chats(&self.lock().catalog, query)
    }

    /// The item of `kind` named `name`, or the kind's default without one, as the library edits
    /// it. A connection preset shows the fields of `provider` in place of its own, none when that
    /// is none, and speaks `protocol` if that provider does.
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

    /// Every endpoint as a frontend shows it, reported as [`Runtime::transport_status`] reports
    /// it.
    pub fn transport_view(&self) -> TransportView {
        TransportView::from(&self.transport_status())
    }
}
