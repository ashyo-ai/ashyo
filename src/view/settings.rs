//! A chat's settings as the TUI reads them.

use serde::Serialize;
use serde_json::{Map, Value};

use super::connection::{self, ChatValue, ConnectionFields};
use super::field::NamedOption;
use super::library::{self, ContextRowView, LibraryField};
use super::sampler::{self, SamplerChatValue, SamplerFields};
use crate::chat::{Result, State};
use crate::config::node::fields;
use crate::config::{Config, Kind, Protocol, ProviderKey};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParticipantOption {
    pub name: String,
    pub description: String,
    /// Whether it is the kind's shipped default.
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionPresetOption {
    pub name: String,
    pub provider: ProviderKey,
    pub provider_label: &'static str,
    pub protocol: Protocol,
    pub protocol_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SystemPromptOption {
    pub name: String,
    pub prompt: String,
}

/// Its rows carry their sections' labels.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContextTemplateOption {
    #[serde(flatten)]
    pub fields: Map<String, Value>,
    pub rows: Vec<ContextRowView>,
}

/// What the connection's credential row shows for its effective account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialRow {
    /// The connection names no account.
    NoAccount,
    /// The connection names an account its provider does not have.
    UnknownAccount(String),
    /// The account holds an API key, or not.
    Key { account: String, present: bool },
    /// The account is logged in, or not.
    Login { account: String, logged_in: bool },
}

/// Without a protocol there are no samplers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatSettings {
    /// If it exists.
    pub connection_preset: Option<String>,
    pub connection_provider: Option<ProviderKey>,
    pub connection_protocol: Option<Protocol>,
    /// Whether the prompt is sent as one serialized text.
    pub prompt_serialized: bool,
    pub can_continue: bool,
    pub context_template: String,
    pub instruct_template: String,
    pub system_prompt_preset: Option<String>,
    pub system_prompt_default: String,
    pub system_prompt: Option<String>,
    /// Applied under every text-completions sampler preset.
    pub global_banned_tokens: Vec<String>,
    pub persona: String,
    pub character: String,
    pub personas: Vec<ParticipantOption>,
    pub characters: Vec<ParticipantOption>,
    pub connection_presets: Vec<ConnectionPresetOption>,
    pub connection_providers: Vec<NamedOption<ProviderKey>>,
    /// The protocols the connection's provider speaks.
    pub connection_protocols: Vec<NamedOption<Protocol>>,
    pub context_templates: Vec<ContextTemplateOption>,
    pub context_template_fields: Vec<LibraryField<()>>,
    pub instruct_templates: Vec<Map<String, Value>>,
    pub instruct_template_fields: Vec<LibraryField<()>>,
    pub system_prompts: Vec<SystemPromptOption>,
    #[serde(flatten)]
    pub connection: ConnectionFields<ChatValue>,
    /// None without a provider; read from `auth.json` by the runtime, which builds the view.
    pub connection_credential: Option<CredentialRow>,
    pub sampler_preset: Option<String>,
    pub sampler_hidden_groups: Vec<String>,
    pub sampler_presets: Vec<String>,
    #[serde(flatten)]
    pub samplers: SamplerFields<SamplerChatValue>,
}

impl ChatSettings {
    /// The effective account, if the connection names one.
    pub fn connection_account(&self) -> Option<&str> {
        let fields = &self.connection.connection_fields;
        let field = fields.iter().find(|field| field.key == "account")?;
        field.value.value.as_str()
    }

    /// A chat's, or the chat defaults; the credential row is left to the runtime.
    pub(crate) fn new(state: &State, config: &Config) -> Result<ChatSettings> {
        let provider_key = state.provider(config);
        let provider = provider_key.map(|key| config.provider(key));
        let protocol = state.protocol(config);
        let participant = |kind: Kind, name: &str, description: &str| ParticipantOption {
            name: name.to_owned(),
            description: description.to_owned(),
            default: kind.default_name() == Some(name),
        };
        let system_prompt = state.setting(config, Kind::SystemPrompt, "content")?;
        let connection = connection::connection_fields(provider, |field| {
            connection::chat_value(state, config, field)
        })?;
        let (sampler_preset, sampler_hidden_groups, sampler_presets, samplers) = match protocol {
            Some(protocol) => {
                let kind = Kind::samplers(protocol);
                let hidden_groups = match protocol {
                    Protocol::ChatCompletions => &state.samplers.chat_completions.hidden_groups,
                    Protocol::TextCompletions => &state.samplers.text_completions.hidden_groups,
                };
                let defaults = config.current_fields(kind, None)?;
                (
                    state.selection(kind).map(str::to_owned),
                    hidden_groups.clone(),
                    config.item_names(kind),
                    sampler::sampler_fields(protocol, |field| {
                        sampler::chat_value(state, config, protocol, &defaults, field)
                    })?,
                )
            }
            None => (
                None,
                Vec::new(),
                Vec::new(),
                SamplerFields {
                    sampler_groups: Vec::new(),
                    sampler_fields: Vec::new(),
                },
            ),
        };
        Ok(ChatSettings {
            connection_preset: state
                .selection(Kind::Connection)
                .filter(|name| config.item_exists(Kind::Connection, name))
                .map(str::to_owned),
            connection_provider: provider_key,
            connection_protocol: protocol,
            prompt_serialized: protocol.is_some_and(Protocol::serializes_prompt),
            can_continue: protocol.is_some_and(Protocol::continues_message),
            context_template: state.context_template(config)?.name.clone(),
            instruct_template: state.instruct_template(config)?.name.clone(),
            system_prompt_preset: state.selection(Kind::SystemPrompt).map(str::to_owned),
            system_prompt_default: system_prompt.base.as_str().unwrap_or_default().to_owned(),
            system_prompt: state
                .overrides(Kind::SystemPrompt)
                .and_then(|overrides| overrides.get("content"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            global_banned_tokens: config.sampler_globals.banned_tokens.clone(),
            persona: state.persona(config)?.name.clone(),
            character: state.character(config)?.name.clone(),
            personas: (config.personas.iter())
                .map(|persona| participant(Kind::Persona, &persona.name, &persona.description))
                .collect(),
            characters: (config.characters.iter())
                .map(|character| {
                    participant(Kind::Character, &character.name, &character.description)
                })
                .collect(),
            connection_presets: (config.connection_presets.iter())
                .map(|preset| ConnectionPresetOption {
                    name: preset.name.clone(),
                    provider: preset.provider,
                    provider_label: preset.provider.label(),
                    protocol: preset.protocol,
                    protocol_label: preset.protocol.label(),
                })
                .collect(),
            connection_providers: library::provider_options(config),
            connection_protocols: library::protocol_options(provider),
            context_templates: (config.context_templates.iter())
                .map(|template| {
                    let mut fields = fields(template);
                    fields.remove("rows");
                    ContextTemplateOption {
                        fields,
                        rows: library::context_rows(&template.rows),
                    }
                })
                .collect(),
            context_template_fields: library::library_fields(Kind::ContextTemplate),
            instruct_templates: config.instruct_templates.iter().map(fields).collect(),
            instruct_template_fields: library::library_fields(Kind::InstructTemplate),
            system_prompts: (config.system_prompts.iter())
                .map(|prompt| SystemPromptOption {
                    name: prompt.name.clone(),
                    prompt: prompt.content.clone(),
                })
                .collect(),
            connection,
            connection_credential: None,
            sampler_preset,
            sampler_hidden_groups,
            sampler_presets,
            samplers,
        })
    }
}
