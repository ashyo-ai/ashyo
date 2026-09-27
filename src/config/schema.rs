//! The typed config model.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::node::{node, node_default};
use super::value::{self as v, serde_scalar};

/// Which completion API a connection preset speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    ChatCompletions,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSection {
    SystemPrompt,
    LoreEarly,
    Persona,
    Character,
    Scenario,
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
}

/// A shipped provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKey {
    Koboldcpp,
    Openrouter,
}

/// A provider category, which decides the connection-preset fields that apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    SelfHosted,
    Subscription,
}

/// How a context template post-processes the chat-completions message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptPostProcessing {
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

/// An instruct template's stop sequence: one string or several.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StopSequence {
    Text(String),
    List(Vec<String>),
}

serde_scalar!(
    Protocol,
    EndpointIntent,
    ProviderKey,
    ProviderCategory,
    IncludeNames,
    ContextSection,
    PromptPostProcessing,
    ReasoningEffort,
    Verbosity,
    StopSequence,
);

fn s(text: &str) -> String {
    text.to_owned()
}

node! {
    /// HTTP timeouts, in seconds, for backend requests.
    pub struct Backend {
        scalar id: String = s("6ae448ba-9e21-4734-9bc6-04ceac8b522e") => v::valid_uuid;
        scalar connect_timeout: i64 = 30 => v::positive_integer;
        scalar read_timeout: i64 = 300 => v::positive_integer;
    }
}

node! {
    /// Context-assembly settings.
    pub struct Context {
        scalar id: String = s("cbbaa9af-50c0-4864-9d50-e0b3859c0ecc") => v::valid_uuid;
    }
}

node! {
    /// One endpoint of a provider.
    pub struct ProviderEndpoint {
        scalar intent: EndpointIntent;
        scalar path: String;
    }
}

node! {
    /// A provider. Never written.
    pub struct Provider {
        scalar id: String => v::valid_uuid;
        scalar key: ProviderKey;
        scalar category: ProviderCategory;
        scalar address: String;
        scalar port: Option<i64> = None => v::port_or_null;
        scalar ssl: bool = false;
        vec endpoints: Vec<ProviderEndpoint> = Vec::new();
    }
}

node! {
    /// A saved connection to a provider. Only the universal fields and those of the provider's
    /// category and provider-specific field set are read from or written to the file.
    pub struct ConnectionPreset {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar provider: String => v::valid_uuid;
        scalar protocol: Protocol;
        scalar address: Option<String> = None;
        scalar port: Option<i64> = None => v::port_or_null;
        optstr api_key: Option<String> = None;
        optstr model: Option<String> = None;
        scalar context_size: Option<i64> = None => v::positive_integer_or_null;
        scalar context_size_auto_update: bool = false;
        scalar model_providers: Vec<String> = Vec::new();
        scalar model_quantizations: Vec<String> = Vec::new();
        scalar allow_fallback_providers: bool = true;
    }
}

node! {
    /// Samplers applied under every preset.
    pub struct SamplerGlobals {
        scalar id: String = s("e61f6d77-46ed-44e1-901b-067c06400c74") => v::valid_uuid;
        scalar banned_tokens: Vec<String> = Vec::new();
    }
}

node! {
    /// Text-completions sampler values.
    pub struct TextCompletionsSamplers {
        scalar adaptive_decay: f64 = 0.9 => v::unit_interval;
        scalar adaptive_target: f64 = -0.01;
        scalar add_bos_token: bool = true;
        scalar ban_eos_token: bool = false;
        scalar banned_tokens: Vec<String> = Vec::new();
        scalar do_sample: bool = true;
        scalar dry_allowed_length: i64 = 2 => v::non_negative_integer;
        scalar dry_base: f64 = 1.75 => v::positive_real;
        scalar dry_multiplier: f64 = 0.0 => v::non_negative_real;
        scalar dry_penalty_last_n: i64 = -1;
        scalar dry_sequence_breakers: Vec<String> = vec![s("\n"), s(":"), s("\""), s("*")];
        scalar dynamic_temperature: bool = false;
        scalar dynamic_temperature_exponent: f64 = 1.0 => v::positive_real;
        scalar dynamic_temperature_max: f64 = 2.0 => v::non_negative_real;
        scalar dynamic_temperature_min: f64 = 0.0 => v::non_negative_real;
        scalar epsilon_cutoff: f64 = 0.0 => v::non_negative_real;
        scalar eta_cutoff: f64 = 0.0 => v::non_negative_real;
        scalar frequency_penalty: f64 = 0.0;
        scalar grammar_retain_state: bool = false;
        scalar grammar_string: String = String::new();
        scalar ignore_eos_token: bool = false;
        scalar logit_bias: Vec<Value> = Vec::new();
        scalar max_tokens: i64 = 1024 => v::positive_integer;
        scalar min_keep: i64 = 0 => v::non_negative_integer;
        scalar min_p: f64 = 0.01 => v::unit_interval;
        scalar mirostat_eta: f64 = 0.1 => v::non_negative_real;
        scalar mirostat_mode: i64 = 0 => v::mirostat_mode;
        scalar mirostat_tau: f64 = 5.0 => v::non_negative_real;
        scalar num_beams: i64 = 1 => v::positive_integer;
        scalar presence_penalty: f64 = 0.0;
        scalar render_special: bool = false;
        scalar repetition_penalty: f64 = 1.1 => v::positive_real;
        scalar repetition_penalty_decay: f64 = 0.0 => v::non_negative_real;
        scalar repetition_penalty_range: i64 = 0 => v::non_negative_integer;
        scalar repetition_penalty_size: i64 = 0 => v::non_negative_integer;
        scalar repetition_penalty_slope: f64 = 1.0 => v::non_negative_real;
        scalar sampler_order: Vec<i64> = vec![6, 0, 1, 3, 4, 2, 5];
        scalar seed: i64 = -1 => v::at_least_minus_one;
        scalar skew: f64 = 0.0;
        scalar skip_special_tokens: bool = true;
        scalar smoothing_curve: f64 = 1.0 => v::positive_real;
        scalar smoothing_factor: f64 = 0.0 => v::non_negative_real;
        scalar spaces_between_special_tokens: bool = true;
        scalar stop: Vec<String> = Vec::new();
        scalar temperature: f64 = 1.0 => v::temperature;
        scalar tfs: f64 = 1.0 => v::unit_interval;
        scalar top_a: f64 = 0.0 => v::unit_interval;
        scalar top_k: i64 = 0 => v::at_least_minus_one;
        scalar top_n_sigma: f64 = 0.0 => v::non_negative_real;
        scalar top_p: f64 = 0.95 => v::unit_interval;
        scalar trim_stop: bool = true;
        scalar typical_p: f64 = 1.0 => v::unit_interval;
        scalar xtc_probability: f64 = 0.0 => v::unit_interval;
        scalar xtc_threshold: f64 = 0.1 => v::unit_interval;
    }
}

node! {
    /// Chat-completions sampler values.
    pub struct ChatCompletionsSamplers {
        scalar frequency_penalty: f64 = 0.0 => v::openai_penalty;
        scalar logit_bias: Option<BTreeMap<String, f64>> = None => v::logit_bias;
        scalar max_tokens: i64 = 1024 => v::positive_integer;
        scalar min_p: f64 = 0.0 => v::unit_interval;
        scalar presence_penalty: f64 = 0.0 => v::openai_penalty;
        scalar reasoning_effort: Option<ReasoningEffort> = None;
        scalar repetition_penalty: f64 = 1.0 => v::positive_real;
        scalar seed: i64 = -1 => v::at_least_minus_one;
        scalar stop: Vec<String> = Vec::new();
        scalar temperature: f64 = 1.0 => v::temperature;
        scalar top_a: f64 = 0.0 => v::unit_interval;
        scalar top_k: i64 = 0 => v::at_least_minus_one;
        scalar top_p: f64 = 1.0 => v::unit_interval;
        scalar verbosity: Option<Verbosity> = None;
    }
}

node! {
    /// The text-completions sampler defaults.
    pub struct TextCompletionsDefaults {
        scalar id: String = s("289e3bf5-5671-4b29-a162-b9a1bd1fe47b") => v::valid_uuid;
        flatten samplers: TextCompletionsSamplers;
    }
}

node! {
    /// The chat-completions sampler defaults.
    pub struct ChatCompletionsDefaults {
        scalar id: String = s("a916662a-fa66-4774-96c4-20cb9f57b201") => v::valid_uuid;
        flatten samplers: ChatCompletionsSamplers;
    }
}

node_default!(
    Backend,
    Context,
    SamplerGlobals,
    TextCompletionsSamplers,
    ChatCompletionsSamplers,
    TextCompletionsDefaults,
    ChatCompletionsDefaults,
);

/// The sampler defaults per protocol. Never written.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplerDefaults {
    pub text_completions: TextCompletionsDefaults,
    pub chat_completions: ChatCompletionsDefaults,
}

node! {
    /// A named set of text-completions samplers. In JSON the samplers sit beside `id` and `name`.
    pub struct TextCompletionsPreset {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        flatten samplers: TextCompletionsSamplers;
    }
}

node! {
    /// A named set of chat-completions samplers. In JSON the samplers sit beside `id` and `name`.
    pub struct ChatCompletionsPreset {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        flatten samplers: ChatCompletionsSamplers;
    }
}

/// The sampler presets per protocol.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplerPresets {
    pub text_completions: Vec<TextCompletionsPreset>,
    pub chat_completions: Vec<ChatCompletionsPreset>,
    /// Unknown keys carried from the file; `customized` is unused, as every field is a vector.
    pub meta: super::Meta,
}

node! {
    /// One section of a context template's story string.
    pub struct ContextRow {
        scalar section: ContextSection;
        scalar prefix: String = String::new();
        scalar enabled: bool = true;
    }
}

node! {
    /// How the story string and chat history are assembled.
    pub struct ContextTemplate {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar example_separator: String = String::new();
        scalar chat_start: String = String::new();
        scalar separators_as_stop_strings: bool = false;
        scalar names_as_stop_strings: bool = true;
        scalar normalize_whitespace: bool = false;
        scalar trim_spaces: bool = true;
        scalar trim_incomplete_sentences: bool = false;
        scalar squash_system_messages: bool = true;
        scalar prompt_post_processing: PromptPostProcessing = PromptPostProcessing::None;
        vec rows: Vec<ContextRow> = Vec::new();
    }
}

node! {
    /// The turn formatting of a text-completions model.
    pub struct InstructTemplate {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar stop_sequence: Option<StopSequence> = Some(StopSequence::Text(String::new()));
        scalar sequences_as_stop_strings: bool = true;
        scalar wrap_sequences_with_newlines: bool = false;
        scalar include_names: IncludeNames = IncludeNames::PastParticipants;
        scalar system_uses_user_format: bool = false;
        scalar user_prefix: String = String::new();
        scalar user_suffix: String = String::new();
        scalar user_filler_message: String = String::new();
        scalar assistant_prefix: String = String::new();
        scalar assistant_suffix: String = String::new();
        scalar turn_end_assistant_prefix: String = String::new();
        scalar system_prefix: String = String::new();
        scalar system_suffix: String = String::new();
        scalar story_string_prefix: String = String::new();
        scalar story_string_suffix: String = String::new();
        scalar reasoning_prefix: String = String::new();
        scalar reasoning_suffix: String = String::new();
        scalar reasoning_separator: String = String::new();
        scalar generation_emits_empty_reasoning: bool = false;
    }
}

node! {
    /// A system prompt.
    pub struct SystemPrompt {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar content: String = String::new();
    }
}

node! {
    /// The user's persona.
    pub struct Persona {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar description: String;
    }
}

node! {
    /// A character card.
    pub struct Character {
        scalar id: String => v::valid_uuid;
        scalar name: String;
        scalar description: String;
        scalar personality: String = String::new();
        scalar scenario: String = String::new();
        scalar example_messages: Vec<String> = Vec::new();
        scalar greetings: Vec<String> = Vec::new();
    }
}

const SELF_HOSTED_FIELDS: &[&str] = &["address", "port", "api_key"];
const SUBSCRIPTION_FIELDS: &[&str] = &["api_key", "model"];
const OPENROUTER_FIELDS: &[&str] = &[
    "model_providers",
    "model_quantizations",
    "allow_fallback_providers",
];

impl ProviderCategory {
    /// The connection-preset fields this category adds to the universal ones.
    pub fn connection_fields(self) -> &'static [&'static str] {
        match self {
            ProviderCategory::SelfHosted => SELF_HOSTED_FIELDS,
            ProviderCategory::Subscription => SUBSCRIPTION_FIELDS,
        }
    }
}

impl ProviderKey {
    /// The connection-preset fields this provider adds beyond its category's.
    pub fn connection_fields(self) -> &'static [&'static str] {
        match self {
            ProviderKey::Koboldcpp => &[],
            ProviderKey::Openrouter => OPENROUTER_FIELDS,
        }
    }
}

impl ConnectionPreset {
    /// Whether `key` is a connection-preset field that applies to every provider.
    pub fn is_universal_field(key: &str) -> bool {
        <Self as super::node::Node>::is_known(key)
            && ![SELF_HOSTED_FIELDS, SUBSCRIPTION_FIELDS, OPENROUTER_FIELDS]
                .iter()
                .any(|fields| fields.contains(&key))
    }

    /// Whether `key` is read from and written to the file for a preset of `provider`. With an
    /// unknown provider only the universal fields persist.
    pub fn persists(key: &str, provider: Option<&Provider>) -> bool {
        Self::is_universal_field(key)
            || provider.is_some_and(|provider| {
                provider.category.connection_fields().contains(&key)
                    || provider.key.connection_fields().contains(&key)
            })
    }
}
