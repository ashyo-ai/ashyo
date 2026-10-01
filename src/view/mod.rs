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

pub use appearance::{AppearanceField, appearance_fields, appearance_values};
pub use chat::{
    ChatView, ContextUsage, GreetingChange, MessageDeletion, MessageView, ModelView, TreeTurnView, TreeView, TurnView,
};
pub use connection::{ChatValue, ConnectionField, ConnectionFields, LibraryValue};
pub use field::{Control, EntryAction, Group, LabeledOption, ListEntry, NamedOption, display};
pub use library::{
    ContextRowView, ItemValue, LibraryConnection, LibraryField, LibraryFields, LibraryItem, LibraryKind,
    LibrarySamplers, library_kinds,
};
pub use listing::{ChatList, ChatQuery, ChatSort};
pub use sampler::{Related, SamplerChatValue, SamplerField, SamplerFields, SamplerLibraryValue};
pub use settings::{
    ChatSettings, ConnectionPresetOption, ContextTemplateOption, CredentialRow, ParticipantOption, SystemPromptOption,
    setting_value,
};
pub use transport::{Direction, EndpointView, TransportView};

pub(crate) use library::library_item;
pub(crate) use listing::list_chats;

pub use crate::config::Number;
use crate::config::{Field, Kind, Protocol};

/// The label a spec shows the field under; none for a field no spec shows.
pub(crate) fn field_label(field: &Field) -> Option<String> {
    let (kind, key) = match field {
        Field::Item(kind, key) => (*kind, key.as_str()),
        Field::Ui(key) => {
            return appearance_fields().iter().find(|field| field.key == key).map(|field| field.label.to_owned());
        }
    };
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
