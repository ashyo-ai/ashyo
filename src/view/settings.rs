use serde_json::{Map, Value};

use super::connection::{self, ChatValue, ConnectionFields};
use super::field::{Control, Group, LabeledOption, NamedOption, Valued, display, grouped, sections, step, valued};
use super::library::{self, ItemValue, LibraryField};
use super::sampler::{self, SamplerChatValue, SamplerFields};
use crate::chat::{Result, Setting, State};
use crate::config::node::fields;
use crate::config::registry::{Field, Lookup};
use crate::config::{Config, ConnectionPreset, Kind, LoreSettings, Number, Protocol, ProviderKey};
use crate::prompt::holds_original;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticipantOption {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionPresetOption {
    pub name: String,
    pub provider: ProviderKey,
    pub provider_label: &'static str,
    pub protocol: Protocol,
    pub protocol_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPromptOption {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoreField<V> {
    pub key: &'static str,
    pub label: String,
    pub control: Control,
    pub integer: bool,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub options: Vec<LabeledOption>,
    pub value: V,
}

valued! { LoreField { key, label, control, integer, min, max, step, options } }

fn lore_field(field: &Field) -> LoreField<()> {
    LoreField {
        key: field.key,
        label: field.label(),
        control: field.control,
        integer: field.integer,
        min: field.min,
        max: field.max,
        step: step(field),
        options: field.options(),
        value: (),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialRow {
    NoAccount,
    UnknownAccount(String),
    Key { account: String, present: bool },
    Login { account: String, logged_in: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatSettings {
    pub connection_preset: Option<String>,
    pub connection_provider: Option<ProviderKey>,
    pub connection_protocol: Option<Protocol>,
    pub prompt_serialized: bool,
    pub context_template: String,
    pub instruct_template: String,
    pub system_prompt_preset: Option<String>,
    pub system_prompt_default: String,
    pub system_prompt: Option<String>,
    pub card_system_prompt_inserts_own: Option<bool>,
    pub global_banned_tokens: ItemValue,
    pub persona: String,
    pub character: String,
    pub personas: Vec<ParticipantOption>,
    pub characters: Vec<ParticipantOption>,
    pub connection_presets: Vec<ConnectionPresetOption>,
    pub connection_providers: Vec<NamedOption<ProviderKey>>,
    pub connection_protocols: Vec<NamedOption<Protocol>>,
    pub context_templates: Vec<String>,
    pub context_template_fields: Vec<LibraryField<ItemValue>>,
    pub instruct_templates: Vec<String>,
    pub instruct_template_fields: Vec<LibraryField<ItemValue>>,
    pub system_prompts: Vec<SystemPromptOption>,
    pub connection: ConnectionFields<ChatValue>,
    pub connection_credential: Option<CredentialRow>,
    pub sampler_preset: Option<String>,
    pub sampler_presets: Vec<String>,
    pub samplers: SamplerFields<SamplerChatValue>,
    pub lore_books: ItemValue,
    pub lore_groups: Vec<Group>,
    pub lore_fields: Vec<LoreField<ItemValue>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatStatus {
    pub persona: String,
    pub character: String,
    pub provider: Option<ProviderKey>,
    pub model: Option<String>,
    pub can_continue: bool,
}

impl ChatStatus {
    pub(crate) fn new(state: &State, config: &Config) -> Result<ChatStatus> {
        let provider = state.provider(config);
        let model = match provider.is_some_and(|key| ConnectionPreset::persists("model", config.provider(key))) {
            true => state.setting(config, Kind::Connection, "model")?.value.as_str().map(str::to_owned),
            false => None,
        };
        Ok(ChatStatus {
            persona: state.persona(config)?.name.clone(),
            character: state.character(config)?.name.clone(),
            provider,
            model: model.filter(|model| !model.is_empty()),
            can_continue: state.protocol(config).is_some_and(Protocol::continues_message),
        })
    }
}

impl ChatSettings {
    pub fn connection_account(&self) -> Option<&str> {
        let fields = &self.connection.connection_fields;
        let field = fields.iter().find(|field| field.key == "account")?;
        field.value.value.as_str()
    }

    pub(crate) fn new(state: &State, config: &Config) -> Result<ChatSettings> {
        let provider_key = state.provider(config);
        let provider = provider_key.map(|key| config.provider(key));
        let protocol = state.protocol(config);
        let system_prompt = state.setting(config, Kind::SystemPrompt, "content")?;
        let template_fields = |kind: Kind, template: Map<String, Value>| -> Vec<LibraryField<ItemValue>> {
            (library::library_fields(kind).into_iter())
                .map(|field| {
                    let value = library::item_value(config, &template, &field);
                    field.with_value(value)
                })
                .collect()
        };
        let banned_tokens = Value::from(config.sampler_globals.banned_tokens.clone());
        let connection = connection::connection_fields(provider, |field| connection::chat_value(state, config, field))?;
        let (sampler_preset, sampler_presets, samplers) = match protocol {
            Some(protocol) => {
                let kind = Kind::samplers(protocol);
                let defaults = config.current_fields(kind, None)?;
                (
                    state.selection(kind).map(str::to_owned),
                    config.item_names(kind),
                    sampler::sampler_fields(protocol, |field| {
                        sampler::chat_value(state, config, protocol, &defaults, field)
                    })?,
                )
            }
            None => (None, Vec::new(), SamplerFields { sampler_groups: Vec::new(), sampler_fields: Vec::new() }),
        };
        let (lore_groups, lore_fields) = grouped(
            sections(LoreSettings::FIELDS, lore_field),
            |_| true,
            |field| {
                let value = state.lore.lookup(field.key).unwrap_or(Value::Null);
                let display = display(&value, field.control, &field.options, &[]);
                Ok(ItemValue { value, display, entries: Vec::new(), choices: None })
            },
        )?;
        Ok(ChatSettings {
            connection_preset: state
                .selection(Kind::Connection)
                .filter(|name| config.item_exists(Kind::Connection, name))
                .map(str::to_owned),
            connection_provider: provider_key,
            connection_protocol: protocol,
            prompt_serialized: protocol.is_some_and(Protocol::serializes_prompt),
            context_template: state.context_template(config)?.name.clone(),
            instruct_template: state.instruct_template(config)?.name.clone(),
            system_prompt_preset: state.selection(Kind::SystemPrompt).map(str::to_owned),
            system_prompt_default: system_prompt.base.as_str().unwrap_or_default().to_owned(),
            system_prompt: state
                .overrides(Kind::SystemPrompt)
                .and_then(|overrides| overrides.get("content"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            card_system_prompt_inserts_own: (state.preferred_card_text(config, "system_prompt")?)
                .map(|text| holds_original(&text)),
            global_banned_tokens: ItemValue {
                display: display(&banned_tokens, Control::BannedTokens, &[], &[]),
                value: banned_tokens,
                entries: Vec::new(),
                choices: None,
            },
            persona: state.persona(config)?.name.clone(),
            character: state.character(config)?.name.clone(),
            personas: (config.personas.iter())
                .map(|persona| ParticipantOption { name: persona.name.clone() })
                .collect(),
            characters: (config.characters.iter())
                .map(|character| ParticipantOption { name: character.name.clone() })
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
            context_templates: config.context_templates.iter().map(|template| template.name.clone()).collect(),
            context_template_fields: template_fields(Kind::ContextTemplate, fields(state.context_template(config)?)),
            instruct_templates: config.instruct_templates.iter().map(|template| template.name.clone()).collect(),
            instruct_template_fields: template_fields(Kind::InstructTemplate, fields(state.instruct_template(config)?)),
            system_prompts: (config.system_prompts.iter())
                .map(|prompt| SystemPromptOption { name: prompt.name.clone() })
                .collect(),
            connection,
            connection_credential: None,
            sampler_preset,
            sampler_presets,
            samplers,
            lore_books: library::lore_books_value(config, &state.lore.books),
            lore_groups,
            lore_fields,
        })
    }
}

pub fn setting_value(setting: Setting, control: Control) -> ChatValue {
    ChatValue {
        display: display(&setting.value, control, &[], &[]),
        inherited_display: display(&setting.base, control, &[], &[]),
        overridden: setting.value != setting.base,
        value: setting.value,
    }
}
