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
pub use field::{Control, Group, LabeledOption, NamedOption, Number};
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
pub(crate) use sampler::{check_sampler_value, sampler_field};
