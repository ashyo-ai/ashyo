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
use crate::config::{Field, Kind, LoreEntry, Ui, registry};

pub(crate) fn field_label(field: &Field) -> Option<String> {
    let (kind, key) = match field {
        Field::Item(kind, key) => (Some(*kind), key.as_str()),
        Field::Ui(key) => (None, key.as_str()),
    };
    let entries = if kind == Some(Kind::LoreBook) { LoreEntry::FIELDS } else { &[] };
    let labeled = |row: &&registry::Field| row.shown() || (kind == Some(Kind::Connection) && row.key != "name");
    (kind.map_or(Ui::FIELDS, Kind::fields).iter().chain(entries))
        .filter(labeled)
        .find(|row| row.key == key)
        .map(registry::Field::label)
}
