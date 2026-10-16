mod appearance;
mod chat;
mod connection;
mod field;
mod library;
mod listing;
mod protocol;
mod sampler;
mod settings;

pub use appearance::{AppearanceField, appearance_fields, appearance_values};
pub use chat::{
    BranchView, ChatView, ContextUsage, GreetingChange, LoadView, Loading, MessageView, ModelView, TreeLink,
    TreeTurnView, TreeView, TurnView,
};
pub use connection::{ChatValue, ConnectionField, ConnectionFields, LibraryValue};
pub use field::{Control, EntryAction, Group, LabeledOption, ListEntry, NamedOption, display};
pub use library::{
    ItemValue, LibraryConnection, LibraryField, LibraryFields, LibraryItem, LibraryKind, LibrarySamplers, NEW_ENTRY,
    NEW_EXAMPLE, library_kinds, lore_entry_fields,
};
pub use sampler::{SamplerChatValue, SamplerField, SamplerFields, SamplerLibraryValue};
pub use settings::{
    ChatSettings, ChatStatus, ConnectionPresetOption, CredentialRow, ParticipantOption, SystemPromptOption,
    setting_value,
};

pub(crate) use library::library_item;
pub(crate) use listing::list_chats;

pub use crate::config::Number;
use crate::config::{Field, Kind, Protocol};

pub(crate) fn field_label(field: &Field) -> Option<String> {
    let (kind, key) = match field {
        Field::Item(kind, key) => (*kind, key.as_str()),
        Field::Ui(key) => {
            return appearance_fields().iter().find(|field| field.key == key).map(|field| field.label.to_owned());
        }
    };
    let sampler = |protocol| sampler::sampler_field(protocol, key).map(|field| field.label);
    match kind {
        Kind::Connection => match key {
            "provider" => Some("Provider".to_owned()),
            "protocol" => Some("Protocol".to_owned()),
            _ => connection::field_label(key).map(str::to_owned),
        },
        Kind::ChatCompletions => sampler(Protocol::ChatCompletions),
        Kind::TextCompletions => sampler(Protocol::TextCompletions),
        Kind::LoreBook => (library::library_fields(kind).into_iter().chain(library::lore_entry_spec()))
            .find(|field| field.key == key)
            .map(|field| field.label.to_owned()),
        _ => {
            library::library_fields(kind).into_iter().find(|field| field.key == key).map(|field| field.label.to_owned())
        }
    }
}
