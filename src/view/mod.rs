//! Plain data the TUI reads in-process.

mod appearance;
mod chat;
mod connection;
mod field;
mod library;
mod listing;
mod protocol;
mod sampler;
mod settings;
mod transport;

pub use appearance::{AppearanceField, appearance_fields};
pub use chat::{
    ChatView, ContextUsage, GreetingChange, MessageDeletion, MessageView, ModelView, TreeTurnView, TreeView, TurnView,
};
pub use connection::{ChatValue, ConnectionField, ConnectionFields, LibraryValue};
pub use field::{Control, Group, LabeledOption, NamedOption};
pub use library::{
    ContextRowView, ItemValue, LibraryConnection, LibraryField, LibraryFields, LibraryItem, LibraryKind,
    LibrarySamplers, library_kinds,
};
pub use listing::{ChatList, ChatQuery, ChatSort};
pub use sampler::{Related, SamplerChatValue, SamplerField, SamplerFields, SamplerLibraryValue};
pub use settings::{
    ChatSettings, ConnectionPresetOption, ContextTemplateOption, CredentialRow, ParticipantOption, SystemPromptOption,
};
pub use transport::{Direction, EndpointView, TransportView};

pub(crate) use library::library_item;
pub(crate) use listing::list_chats;

pub use crate::config::Number;
use crate::config::{Kind, Protocol};

/// The label a spec shows the field `key` of `kind` under; none for a field no spec shows.
pub(crate) fn field_label(kind: Kind, key: &str) -> Option<String> {
    let sampler = |protocol| sampler::sampler_field(protocol, key).map(|field| field.label);
    match kind {
        Kind::Connection => connection::field_label(key).map(str::to_owned),
        Kind::ChatCompletions => sampler(Protocol::ChatCompletions),
        Kind::TextCompletions => sampler(Protocol::TextCompletions),
        _ => {
            library::library_fields(kind).into_iter().find(|field| field.key == key).map(|field| field.label.to_owned())
        }
    }
}
