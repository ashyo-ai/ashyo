use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoStaticStr;

use super::node::{Node, field_path, fields, is_known, load_vec, nodes, sparse_elements};
use super::value as v;
use crate::provider::ProviderKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[strum(serialize = "Chat Completions")]
    ChatCompletions,
    #[strum(serialize = "Text Completions")]
    TextCompletions,
}

/// When an instruct template prefixes messages with speaker names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncludeNames {
    Always,
    Never,
    PastParticipants,
}

/// A section of the story string a context-template row renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum ContextSection {
    #[strum(serialize = "System prompt")]
    SystemPrompt,
    #[strum(serialize = "Lore (early)")]
    LoreEarly,
    Persona,
    Character,
    Scenario,
    #[strum(serialize = "Lore (late)")]
    LoreLate,
}

/// What a provider endpoint is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointIntent {
    ChatCompletions,
    TextCompletions,
    ModelList,
    ModelProviderList,
    CurrentModel,
    TokenCount,
    Abort,
    MaxContext,
    /// An OAuth issuer's authorization page, which a browser login opens.
    Authorize,
    /// An OAuth issuer's token endpoint, exchanging a code or a refresh token.
    Token,
    /// An OAuth issuer's revocation endpoint.
    Revoke,
    /// An OAuth issuer's device-code request.
    DeviceUserCode,
    /// An OAuth issuer's device-code poll.
    DeviceToken,
}

/// A provider category, which decides the connection-preset fields that apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    SelfHosted,
    Subscription,
    /// A subscription reached through an OAuth login rather than an API key.
    OauthSubscription,
}

/// How a context template post-processes the chat-completions message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptPostProcessing {
    #[default]
    None,
    MergeConsecutive,
    SemiStrict,
    Strict,
    SingleUser,
}

/// The chat-completions `reasoning_effort` sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

/// The chat-completions `verbosity` sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verbosity {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    BlueGraphite,
    BlueMist,
    RoseGraphite,
    RoseMist,
    VioletGraphite,
    VioletMist,
    Graphite,
    Mist,
}

/// Which reasoning blocks open expanded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningDisplay {
    AlwaysExpanded,
    AlwaysCollapsed,
    LastExpanded,
}

/// Where a message's timing lines are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageTimingDisplay {
    Hidden,
    UnderHeader,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StopSequence {
    Text(String),
    List(Vec<String>),
}

fn s(text: &str) -> String {
    text.to_owned()
}

/// The appearance preferences, applied the moment one changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ui {
    pub color_scheme: ColorScheme,
    pub highlight_code_syntax: bool,
    pub highlight_dialogue: bool,
    pub message_timing_display: MessageTimingDisplay,
    pub reasoning_display: ReasoningDisplay,
    pub render_markdown: bool,
    pub show_message_duration: bool,
    pub show_message_indices: bool,
    pub show_message_timestamps: bool,
    pub show_message_token_count: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            color_scheme: ColorScheme::BlueGraphite,
            highlight_code_syntax: true,
            highlight_dialogue: true,
            message_timing_display: MessageTimingDisplay::Hidden,
            reasoning_display: ReasoningDisplay::AlwaysCollapsed,
            render_markdown: true,
            show_message_duration: false,
            show_message_indices: true,
            show_message_timestamps: true,
            show_message_token_count: false,
        }
    }
}

/// HTTP timeouts, in seconds, for backend requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backend {
    #[serde(deserialize_with = "v::positive_integer")]
    pub connect_timeout: i64,
    #[serde(deserialize_with = "v::positive_integer")]
    pub read_timeout: i64,
}

impl Default for Backend {
    fn default() -> Self {
        Backend { connect_timeout: 30, read_timeout: 300 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderEndpoint {
    pub intent: EndpointIntent,
    pub path: String,
    /// The host, and port if any, serving it in place of the provider's address and port.
    pub host: Option<String>,
}

/// Code-owned: never in the config file.
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub key: ProviderKey,
    pub category: ProviderCategory,
    pub address: String,
    pub port: Option<i64>,
    pub ssl: bool,
    pub endpoints: Vec<ProviderEndpoint>,
}

/// Only universal, category, and provider-specific fields are read from or written to the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionPreset {
    pub name: String,
    pub provider: ProviderKey,
    pub protocol: Protocol,
    /// One of the provider's accounts in `auth.json`, by name; none sends no credential.
    #[serde(deserialize_with = "v::optional_string")]
    pub account: Option<String>,
    pub address: Option<String>,
    #[serde(deserialize_with = "v::port_or_null")]
    pub port: Option<i64>,
    #[serde(deserialize_with = "v::optional_string")]
    pub model: Option<String>,
    #[serde(deserialize_with = "v::positive_integer_or_null")]
    pub context_size: Option<i64>,
    pub context_size_auto_update: bool,
    pub model_providers: Vec<String>,
    pub model_quantizations: Vec<String>,
    pub allow_fallback_providers: bool,
}

impl Default for ConnectionPreset {
    /// The name, provider, and protocol are placeholders: a load requires them.
    fn default() -> Self {
        ConnectionPreset {
            name: String::new(),
            provider: ProviderKey::all().next().expect("a provider is registered"),
            protocol: Protocol::TextCompletions,
            account: None,
            address: None,
            port: None,
            model: None,
            context_size: None,
            context_size_auto_update: false,
            model_providers: Vec::new(),
            model_quantizations: Vec::new(),
            allow_fallback_providers: true,
        }
    }
}

/// Samplers applied under every preset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SamplerGlobals {
    pub banned_tokens: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextCompletionsSamplers {
    #[serde(deserialize_with = "v::unit_interval")]
    pub adaptive_decay: f64,
    #[serde(deserialize_with = "v::adaptive_target")]
    pub adaptive_target: f64,
    pub add_bos_token: bool,
    pub ban_eos_token: bool,
    pub banned_tokens: Vec<String>,
    pub do_sample: bool,
    #[serde(deserialize_with = "v::dry_allowed_length")]
    pub dry_allowed_length: i64,
    #[serde(deserialize_with = "v::zero_to_four")]
    pub dry_base: f64,
    #[serde(deserialize_with = "v::zero_to_five")]
    pub dry_multiplier: f64,
    #[serde(deserialize_with = "v::dry_penalty_last_n")]
    pub dry_penalty_last_n: i64,
    pub dry_sequence_breakers: Vec<String>,
    pub dynamic_temperature: bool,
    #[serde(deserialize_with = "v::dynamic_temperature_exponent")]
    pub dynamic_temperature_exponent: f64,
    #[serde(deserialize_with = "v::zero_to_five")]
    pub dynamic_temperature_max: f64,
    #[serde(deserialize_with = "v::zero_to_five")]
    pub dynamic_temperature_min: f64,
    #[serde(deserialize_with = "v::zero_to_nine")]
    pub epsilon_cutoff: f64,
    #[serde(deserialize_with = "v::zero_to_twenty")]
    pub eta_cutoff: f64,
    #[serde(deserialize_with = "v::openai_penalty")]
    pub frequency_penalty: f64,
    pub grammar_retain_state: bool,
    pub grammar_string: String,
    pub ignore_eos_token: bool,
    pub logit_bias: Vec<Value>,
    #[serde(deserialize_with = "v::positive_integer")]
    pub max_tokens: i64,
    #[serde(deserialize_with = "v::min_keep")]
    pub min_keep: i64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub min_p: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub mirostat_eta: f64,
    #[serde(deserialize_with = "v::mirostat_mode")]
    pub mirostat_mode: i64,
    #[serde(deserialize_with = "v::zero_to_twenty")]
    pub mirostat_tau: f64,
    #[serde(deserialize_with = "v::num_beams")]
    pub num_beams: i64,
    #[serde(deserialize_with = "v::openai_penalty")]
    pub presence_penalty: f64,
    pub render_special: bool,
    #[serde(deserialize_with = "v::one_to_three")]
    pub repetition_penalty: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub repetition_penalty_decay: f64,
    #[serde(deserialize_with = "v::token_window")]
    pub repetition_penalty_range: i64,
    #[serde(deserialize_with = "v::token_window")]
    pub repetition_penalty_size: i64,
    #[serde(deserialize_with = "v::zero_to_ten")]
    pub repetition_penalty_slope: f64,
    pub sampler_order: Vec<i64>,
    #[serde(deserialize_with = "v::at_least_minus_one")]
    pub seed: i64,
    #[serde(deserialize_with = "v::skew")]
    pub skew: f64,
    pub skip_special_tokens: bool,
    #[serde(deserialize_with = "v::zero_to_ten")]
    pub smoothing_curve: f64,
    #[serde(deserialize_with = "v::zero_to_ten")]
    pub smoothing_factor: f64,
    pub spaces_between_special_tokens: bool,
    pub stop: Vec<String>,
    #[serde(deserialize_with = "v::zero_to_two")]
    pub temperature: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub tfs: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub top_a: f64,
    #[serde(deserialize_with = "v::top_k")]
    pub top_k: i64,
    #[serde(deserialize_with = "v::zero_to_five")]
    pub top_n_sigma: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub top_p: f64,
    pub trim_stop: bool,
    #[serde(deserialize_with = "v::unit_interval")]
    pub typical_p: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub xtc_probability: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub xtc_threshold: f64,
}

impl Default for TextCompletionsSamplers {
    fn default() -> Self {
        TextCompletionsSamplers {
            adaptive_decay: 0.9,
            adaptive_target: -0.01,
            add_bos_token: true,
            ban_eos_token: false,
            banned_tokens: Vec::new(),
            do_sample: true,
            dry_allowed_length: 2,
            dry_base: 1.75,
            dry_multiplier: 0.0,
            dry_penalty_last_n: -1,
            dry_sequence_breakers: vec![s("\n"), s(":"), s("\""), s("*")],
            dynamic_temperature: false,
            dynamic_temperature_exponent: 1.0,
            dynamic_temperature_max: 2.0,
            dynamic_temperature_min: 0.0,
            epsilon_cutoff: 0.0,
            eta_cutoff: 0.0,
            frequency_penalty: 0.0,
            grammar_retain_state: false,
            grammar_string: String::new(),
            ignore_eos_token: false,
            logit_bias: Vec::new(),
            max_tokens: 1024,
            min_keep: 0,
            min_p: 0.01,
            mirostat_eta: 0.1,
            mirostat_mode: 0,
            mirostat_tau: 5.0,
            num_beams: 1,
            presence_penalty: 0.0,
            render_special: false,
            repetition_penalty: 1.1,
            repetition_penalty_decay: 0.0,
            repetition_penalty_range: 0,
            repetition_penalty_size: 0,
            repetition_penalty_slope: 1.0,
            sampler_order: vec![6, 0, 1, 3, 4, 2, 5],
            seed: -1,
            skew: 0.0,
            skip_special_tokens: true,
            smoothing_curve: 1.0,
            smoothing_factor: 0.0,
            spaces_between_special_tokens: true,
            stop: Vec::new(),
            temperature: 1.0,
            tfs: 1.0,
            top_a: 0.0,
            top_k: 0,
            top_n_sigma: 0.0,
            top_p: 0.95,
            trim_stop: true,
            typical_p: 1.0,
            xtc_probability: 0.0,
            xtc_threshold: 0.1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatCompletionsSamplers {
    #[serde(deserialize_with = "v::openai_penalty")]
    pub frequency_penalty: f64,
    #[serde(deserialize_with = "v::logit_bias")]
    pub logit_bias: Option<BTreeMap<String, f64>>,
    #[serde(deserialize_with = "v::positive_integer")]
    pub max_tokens: i64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub min_p: f64,
    #[serde(deserialize_with = "v::openai_penalty")]
    pub presence_penalty: f64,
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(deserialize_with = "v::zero_to_two")]
    pub repetition_penalty: f64,
    #[serde(deserialize_with = "v::at_least_minus_one")]
    pub seed: i64,
    pub stop: Vec<String>,
    #[serde(deserialize_with = "v::zero_to_two")]
    pub temperature: f64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub top_a: f64,
    #[serde(deserialize_with = "v::top_k")]
    pub top_k: i64,
    #[serde(deserialize_with = "v::unit_interval")]
    pub top_p: f64,
    pub verbosity: Option<Verbosity>,
}

impl Default for ChatCompletionsSamplers {
    fn default() -> Self {
        ChatCompletionsSamplers {
            frequency_penalty: 0.0,
            logit_bias: None,
            max_tokens: 1024,
            min_p: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: None,
            repetition_penalty: 1.0,
            seed: -1,
            stop: Vec::new(),
            temperature: 1.0,
            top_a: 0.0,
            top_k: 0,
            top_p: 1.0,
            verbosity: None,
        }
    }
}

/// The sampler defaults per protocol. Code-owned: never in the config file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplerDefaults {
    pub text_completions: TextCompletionsSamplers,
    pub chat_completions: ChatCompletionsSamplers,
}

/// A named set of text-completions samplers. In JSON the samplers sit beside `name`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextCompletionsPreset {
    pub name: String,
    #[serde(flatten)]
    pub samplers: TextCompletionsSamplers,
}

/// A named set of chat-completions samplers. In JSON the samplers sit beside `name`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatCompletionsPreset {
    pub name: String,
    #[serde(flatten)]
    pub samplers: ChatCompletionsSamplers,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplerPresets {
    pub text_completions: Vec<TextCompletionsPreset>,
    pub chat_completions: Vec<ChatCompletionsPreset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextRow {
    pub section: ContextSection,
    pub prefix: String,
    pub enabled: bool,
}

impl Default for ContextRow {
    /// The section is a placeholder: a load requires it.
    fn default() -> Self {
        ContextRow { section: ContextSection::SystemPrompt, prefix: String::new(), enabled: true }
    }
}

/// How the story string and chat history are assembled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextTemplate {
    pub name: String,
    pub example_separator: String,
    pub chat_start: String,
    pub separators_as_stop_strings: bool,
    pub names_as_stop_strings: bool,
    pub normalize_whitespace: bool,
    pub trim_spaces: bool,
    pub trim_incomplete_sentences: bool,
    pub squash_system_messages: bool,
    pub prompt_post_processing: PromptPostProcessing,
    pub rows: Vec<ContextRow>,
}

impl Default for ContextTemplate {
    fn default() -> Self {
        ContextTemplate {
            name: String::new(),
            example_separator: String::new(),
            chat_start: String::new(),
            separators_as_stop_strings: false,
            names_as_stop_strings: true,
            normalize_whitespace: false,
            trim_spaces: true,
            trim_incomplete_sentences: false,
            squash_system_messages: true,
            prompt_post_processing: PromptPostProcessing::None,
            rows: Vec::new(),
        }
    }
}

/// The rows are nodes: each loads by its own rules and is written sparsely.
impl Node for ContextTemplate {
    const REQUIRED: &'static [&'static str] = &["name"];

    fn load_field(key: &str, value: &Value, path: &str) -> super::Result<Value> {
        if key != "rows" {
            return Ok(value.clone());
        }
        let rows = load_vec::<ContextRow>(value, &field_path(path, key))?;
        Ok(Value::Array(rows.iter().map(|row| Value::Object(fields(row))).collect()))
    }

    fn write_field(key: &str, value: Value) -> Value {
        if key == "rows" { sparse_elements::<ContextRow>(value) } else { value }
    }
}

/// The turn formatting of a text-completions model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstructTemplate {
    pub name: String,
    pub stop_sequence: Option<StopSequence>,
    pub sequences_as_stop_strings: bool,
    pub wrap_sequences_with_newlines: bool,
    pub include_names: IncludeNames,
    pub system_uses_user_format: bool,
    pub user_prefix: String,
    pub user_suffix: String,
    pub user_filler_message: String,
    pub assistant_prefix: String,
    pub assistant_suffix: String,
    pub turn_end_assistant_prefix: String,
    pub system_prefix: String,
    pub system_suffix: String,
    pub story_string_prefix: String,
    pub story_string_suffix: String,
    pub reasoning_prefix: String,
    pub reasoning_suffix: String,
    pub reasoning_separator: String,
    pub generation_emits_empty_reasoning: bool,
}

impl Default for InstructTemplate {
    fn default() -> Self {
        InstructTemplate {
            name: String::new(),
            stop_sequence: Some(StopSequence::Text(String::new())),
            sequences_as_stop_strings: true,
            wrap_sequences_with_newlines: false,
            include_names: IncludeNames::PastParticipants,
            system_uses_user_format: false,
            user_prefix: String::new(),
            user_suffix: String::new(),
            user_filler_message: String::new(),
            assistant_prefix: String::new(),
            assistant_suffix: String::new(),
            turn_end_assistant_prefix: String::new(),
            system_prefix: String::new(),
            system_suffix: String::new(),
            story_string_prefix: String::new(),
            story_string_suffix: String::new(),
            reasoning_prefix: String::new(),
            reasoning_suffix: String::new(),
            reasoning_separator: String::new(),
            generation_emits_empty_reasoning: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemPrompt {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Persona {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Character {
    pub name: String,
    pub description: String,
    pub personality: String,
    pub scenario: String,
    pub example_messages: Vec<String>,
    pub greetings: Vec<String>,
}

nodes! {
    Ui;
    Backend;
    ConnectionPreset ["name", "provider", "protocol"];
    SamplerGlobals;
    TextCompletionsSamplers;
    ChatCompletionsSamplers;
    TextCompletionsPreset ["name"];
    ChatCompletionsPreset ["name"];
    ContextRow ["section"];
    InstructTemplate ["name"];
    SystemPrompt ["name"];
    Persona ["name", "description"];
    Character ["name", "description"];
}

const SELF_HOSTED_FIELDS: &[&str] = &["address", "port"];
const SUBSCRIPTION_FIELDS: &[&str] = &["model"];

impl ProviderCategory {
    /// The connection-preset fields this category adds to the universal ones.
    pub fn connection_fields(self) -> &'static [&'static str] {
        match self {
            ProviderCategory::SelfHosted => SELF_HOSTED_FIELDS,
            ProviderCategory::Subscription | ProviderCategory::OauthSubscription => SUBSCRIPTION_FIELDS,
        }
    }
}

impl ConnectionPreset {
    /// Whether the schema has a field `key`, whoever claims it.
    pub fn is_known_field(key: &str) -> bool {
        is_known::<Self>(key)
    }

    /// Known, and claimed by no category and no registered provider.
    pub fn is_universal_field(key: &str) -> bool {
        Self::is_known_field(key)
            && ![SELF_HOSTED_FIELDS, SUBSCRIPTION_FIELDS].iter().any(|fields| fields.contains(&key))
            && !ProviderKey::all().any(|provider| provider.adapter().connection_fields().contains(&key))
    }

    /// Whether `key` is read from and written to the file for a preset of `provider`.
    pub fn persists(key: &str, provider: &Provider) -> bool {
        Self::is_universal_field(key) || provider.connection_fields().contains(&key)
    }
}
