use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::IntoStaticStr;

use super::node::{
    DISPLAY_NAME, Node, as_array, field_path, fields, invalid, is_known, load_node, load_vec, nodes, sparse_elements,
};
use super::refusal::Refusal;
use super::registry::fields;
use super::value as v;
use crate::provider::ProviderKey;
use crate::text::is_blank;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[strum(serialize = "Chat Completions")]
    ChatCompletions,
    #[strum(serialize = "Text Completions")]
    TextCompletions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncludeNames {
    Always,
    Never,
    PastParticipants,
}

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

impl ContextSection {
    pub fn is_lore(self) -> bool {
        matches!(self, ContextSection::LoreEarly | ContextSection::LoreLate)
    }
}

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
    Authorize,
    Token,
    Revoke,
    DeviceUserCode,
    DeviceToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    SelfHosted,
    Subscription,
    OauthSubscription,
}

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
    AshyoDark,
    AshyoLight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningDisplay {
    AlwaysExpanded,
    AlwaysCollapsed,
    LastExpanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageTimingDisplay {
    Hidden,
    UnderHeader,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingFormat {
    FullWidth,
    Narrow,
    Classic,
    Accessible,
    Fast,
}

impl ReadingFormat {
    pub fn measure(self) -> Option<u16> {
        match self {
            ReadingFormat::FullWidth => None,
            ReadingFormat::Narrow => Some(45),
            ReadingFormat::Classic => Some(66),
            ReadingFormat::Accessible => Some(80),
            ReadingFormat::Fast => Some(100),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum ChatSortBy {
    #[strum(serialize = "Name")]
    DisplayName,
    #[strum(serialize = "Created")]
    TimeCreated,
    #[strum(serialize = "Modified")]
    TimeModified,
    #[strum(serialize = "Turns")]
    TurnCount,
    Duration,
    #[strum(serialize = "Size")]
    FileSize,
}

impl ChatSortBy {
    pub fn next(self) -> ChatSortBy {
        match self {
            ChatSortBy::DisplayName => ChatSortBy::TimeCreated,
            ChatSortBy::TimeCreated => ChatSortBy::TimeModified,
            ChatSortBy::TimeModified => ChatSortBy::TurnCount,
            ChatSortBy::TurnCount => ChatSortBy::Duration,
            ChatSortBy::Duration => ChatSortBy::FileSize,
            ChatSortBy::FileSize => ChatSortBy::DisplayName,
        }
    }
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ui {
    pub chat_sort_ascending: bool,
    pub chat_sort_by: ChatSortBy,
    pub color_scheme: ColorScheme,
    pub export_diagnostics: bool,
    pub export_disabled_messages: bool,
    pub export_metadata: bool,
    pub export_reasoning: bool,
    pub export_swipes: bool,
    pub highlight_code_syntax: bool,
    pub highlight_dialogue: bool,
    pub message_timing_display: MessageTimingDisplay,
    pub reading_format: ReadingFormat,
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
            chat_sort_ascending: false,
            chat_sort_by: ChatSortBy::TimeModified,
            color_scheme: ColorScheme::AshyoDark,
            export_diagnostics: false,
            export_disabled_messages: false,
            export_metadata: false,
            export_reasoning: false,
            export_swipes: false,
            highlight_code_syntax: true,
            highlight_dialogue: true,
            message_timing_display: MessageTimingDisplay::Hidden,
            reading_format: ReadingFormat::FullWidth,
            reasoning_display: ReasoningDisplay::AlwaysCollapsed,
            render_markdown: true,
            show_message_duration: false,
            show_message_indices: true,
            show_message_timestamps: true,
            show_message_token_count: false,
        }
    }
}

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
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub key: ProviderKey,
    pub category: ProviderCategory,
    pub address: String,
    pub port: Option<i64>,
    pub ssl: bool,
    pub endpoints: Vec<ProviderEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionPreset {
    pub name: String,
    pub provider: ProviderKey,
    pub protocol: Protocol,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SamplerGlobals {
    pub banned_tokens: Vec<String>,
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct TextCompletionsSamplers {
        "Output" {
            #[serde(deserialize_with = "v::positive_integer")]
            max_tokens: i64 => Number(1..) "Max length",
            #[serde(deserialize_with = "v::at_least_minus_one")]
            seed: i64 => Number(-1..),
        }
        "Sampling" {
            temperature: f64 => Number,
            #[serde(deserialize_with = "v::unit_interval")]
            min_p: f64 => Number(0.0..=1.0) "Min P",
            #[serde(deserialize_with = "v::unit_interval")]
            top_p: f64 => Number(0.0..=1.0) "Top P",
            top_k: i64 => Number "Top K",
            #[serde(deserialize_with = "v::unit_interval")]
            top_a: f64 => Number(0.0..=1.0) "Top A",
            #[serde(deserialize_with = "v::unit_interval")]
            typical_p: f64 => Number(0.0..=1.0) "Typical P",
            #[serde(deserialize_with = "v::unit_interval")]
            tfs: f64 => Number(0.0..=1.0) "TFS",
            top_n_sigma: f64 => Number "Top N sigma",
        }
        "XTC" {
            #[serde(deserialize_with = "v::unit_interval")]
            xtc_threshold: f64 => Number(0.0..=1.0) "XTC threshold",
            #[serde(deserialize_with = "v::unit_interval")]
            xtc_probability: f64 => Number(0.0..=1.0) "XTC probability",
        }
        "DRY" {
            dry_multiplier: f64 => Number "DRY multiplier",
            dry_base: f64 => Number "DRY base",
            dry_allowed_length: i64 => Number "DRY allowed length",
            dry_penalty_last_n: i64 => Number "DRY penalty last N",
            dry_sequence_breakers: Vec<String> => Json "DRY sequence breakers",
        }
        "Filters / bans" {
            banned_tokens: Vec<String> => BannedTokens "Banned tokens/strings",
            #[serde(deserialize_with = "v::logit_bias")]
            logit_bias: Option<BTreeMap<String, f64>> => Json,
            stop: Vec<String> => Json,
        }
        "Mirostat" {
            #[serde(deserialize_with = "v::mirostat_mode")]
            mirostat_mode: i64 => Number(0..=2),
            mirostat_tau: f64 => Number,
            mirostat_eta: f64 => Number,
        }
        "Repetition" {
            repetition_penalty: f64 => Number,
            repetition_penalty_range: i64 => Number,
            repetition_penalty_slope: f64 => Number,
            presence_penalty: f64 => Number,
        }
        "Smoothing" {
            smoothing_factor: f64 => Number,
            smoothing_curve: f64 => Number,
        }
        "Adaptive" {
            #[serde(deserialize_with = "v::adaptive_target")]
            adaptive_target: f64 => Number(..=1.0),
            #[serde(deserialize_with = "v::unit_interval")]
            adaptive_decay: f64 => Number(0.0..=1.0),
        }
        "Dynamic temperature" {
            #[serde(deserialize_with = "v::non_negative_real")]
            dynamic_temperature_range: f64 => Number(0.0..),
            dynamic_temperature_exponent: f64 => Number,
        }
        "EOS token" {
            ban_eos_token: bool => Boolean "Ban EOS token",
            ignore_eos_token: bool => Boolean "Ignore EOS token",
        }
        "Grammar" {
            grammar_string: String => TextArea "Grammar",
            grammar_retain_state: bool => Boolean,
        }
        "Sampler order" {
            sampler_order: Vec<i64> => Orderable,
        }
        _ {
            render_special: bool => Boolean,
            trim_stop: bool => Boolean,
        }
    }
}

impl Default for TextCompletionsSamplers {
    fn default() -> Self {
        TextCompletionsSamplers {
            max_tokens: 1024,
            seed: -1,
            temperature: 1.0,
            min_p: 0.01,
            top_p: 0.95,
            top_k: 0,
            top_a: 0.0,
            typical_p: 1.0,
            tfs: 1.0,
            top_n_sigma: 0.0,
            xtc_threshold: 0.1,
            xtc_probability: 0.0,
            dry_multiplier: 0.0,
            dry_base: 1.75,
            dry_allowed_length: 2,
            dry_penalty_last_n: -1,
            dry_sequence_breakers: vec![s("\n"), s(":"), s("\""), s("*")],
            banned_tokens: Vec::new(),
            logit_bias: None,
            stop: Vec::new(),
            mirostat_mode: 0,
            mirostat_tau: 5.0,
            mirostat_eta: 0.1,
            repetition_penalty: 1.1,
            repetition_penalty_range: 0,
            repetition_penalty_slope: 1.0,
            presence_penalty: 0.0,
            smoothing_factor: 0.0,
            smoothing_curve: 1.0,
            adaptive_target: -0.01,
            adaptive_decay: 0.9,
            dynamic_temperature_range: 0.0,
            dynamic_temperature_exponent: 1.0,
            ban_eos_token: false,
            ignore_eos_token: false,
            grammar_string: String::new(),
            grammar_retain_state: false,
            sampler_order: vec![6, 0, 1, 3, 4, 2, 5],
            render_special: false,
            trim_stop: true,
        }
    }
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct ChatCompletionsSamplers {
        "Output" {
            #[serde(deserialize_with = "v::positive_integer")]
            max_tokens: i64 => Number(1..),
            #[serde(deserialize_with = "v::at_least_minus_one")]
            seed: i64 => Number(-1..),
        }
        "Sampling" {
            #[serde(deserialize_with = "v::unit_interval")]
            min_p: f64 => Number(0.0..=1.0) "Min P",
            #[serde(deserialize_with = "v::zero_to_two")]
            temperature: f64 => Number(0.0..=2.0),
            #[serde(deserialize_with = "v::unit_interval")]
            top_a: f64 => Number(0.0..=1.0) "Top A",
            #[serde(deserialize_with = "v::non_negative_integer")]
            top_k: i64 => Number(0..) "Top K",
            #[serde(deserialize_with = "v::unit_interval")]
            top_p: f64 => Number(0.0..=1.0) "Top P",
        }
        "Penalties" {
            #[serde(deserialize_with = "v::openai_penalty")]
            frequency_penalty: f64 => Number(-2.0..=2.0),
            #[serde(deserialize_with = "v::openai_penalty")]
            presence_penalty: f64 => Number(-2.0..=2.0),
            #[serde(deserialize_with = "v::zero_to_two")]
            repetition_penalty: f64 => Number(0.0..=2.0),
        }
        "Model behavior" {
            reasoning_effort: Option<ReasoningEffort> => Enum,
            verbosity: Option<Verbosity> => Enum,
        }
        "Misc." {
            #[serde(deserialize_with = "v::logit_bias")]
            logit_bias: Option<BTreeMap<String, f64>> => Json,
            stop: Vec<String> => Json,
        }
    }
}

impl Default for ChatCompletionsSamplers {
    fn default() -> Self {
        ChatCompletionsSamplers {
            max_tokens: 1024,
            seed: -1,
            min_p: 0.0,
            temperature: 1.0,
            top_a: 0.0,
            top_k: 0,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            repetition_penalty: 1.0,
            reasoning_effort: None,
            verbosity: None,
            logit_bias: None,
            stop: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplerDefaults {
    pub text_completions: TextCompletionsSamplers,
    pub chat_completions: ChatCompletionsSamplers,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextCompletionsPreset {
    pub name: String,
    #[serde(flatten)]
    pub samplers: TextCompletionsSamplers,
}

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
    fn default() -> Self {
        ContextRow { section: ContextSection::SystemPrompt, prefix: String::new(), enabled: true }
    }
}

impl ContextRow {
    pub fn is_on(&self) -> bool {
        self.enabled || self.section.is_lore()
    }
}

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
    pub display_name: String,
    pub description: String,
}

impl Node for Persona {
    const REQUIRED: &'static [&'static str] = &["name", "description"];

    fn load_field(key: &str, value: &Value, path: &str) -> super::Result<Value> {
        load_display_name(key, value, path)
    }
}

fn load_display_name(key: &str, value: &Value, path: &str) -> super::Result<Value> {
    match value {
        Value::String(text) if key == DISPLAY_NAME && is_blank(text) => {
            Err(invalid(field_path(path, key), Refusal::Required))
        }
        _ => Ok(value.clone()),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Greeting {
    pub text: String,
    pub enabled: bool,
}

impl Default for Greeting {
    fn default() -> Self {
        Greeting { text: String::new(), enabled: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Character {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub personality: String,
    pub scenario: String,
    pub example_messages: Vec<String>,
    #[serde(deserialize_with = "v::swipe_list")]
    pub greetings: Vec<Greeting>,
    #[serde(deserialize_with = "v::optional_string")]
    pub lore_book: Option<String>,
}

impl Node for Character {
    const REQUIRED: &'static [&'static str] = &["name", "description"];

    fn load_field(key: &str, value: &Value, path: &str) -> super::Result<Value> {
        if key != "greetings" {
            return load_display_name(key, value, path);
        }
        let path = field_path(path, key);
        let greetings = (as_array(value, &path)?.iter().enumerate())
            .map(|(index, greeting)| match greeting {
                Value::String(text) => Ok(Greeting { text: text.clone(), enabled: true }),
                other => load_node::<Greeting>(other, None, &format!("{path}[{index}]")),
            })
            .collect::<super::Result<Vec<_>>>()?;
        Ok(Value::Array(greetings.iter().map(|greeting| Value::Object(fields(greeting))).collect()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LorePosition {
    BeforeChar,
    AfterChar,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoreEntry {
    pub comment: String,
    pub keys: Vec<String>,
    pub secondary_keys: Vec<String>,
    pub selective: bool,
    pub constant: bool,
    pub case_sensitive: bool,
    pub enabled: bool,
    pub insertion_order: i64,
    pub priority: Option<i64>,
    pub position: LorePosition,
    pub content: String,
}

impl Default for LoreEntry {
    fn default() -> Self {
        LoreEntry {
            comment: String::new(),
            keys: Vec::new(),
            secondary_keys: Vec::new(),
            selective: false,
            constant: false,
            case_sensitive: false,
            enabled: true,
            insertion_order: 100,
            priority: None,
            position: LorePosition::BeforeChar,
            content: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoreBook {
    pub name: String,
    #[serde(deserialize_with = "v::non_negative_integer")]
    pub scan_depth: i64,
    pub entries: Vec<LoreEntry>,
}

impl Default for LoreBook {
    fn default() -> Self {
        LoreBook { name: String::new(), scan_depth: 2, entries: Vec::new() }
    }
}

impl Node for LoreBook {
    const REQUIRED: &'static [&'static str] = &["name"];

    fn load_field(key: &str, value: &Value, path: &str) -> super::Result<Value> {
        if key != "entries" {
            return Ok(value.clone());
        }
        let entries = load_vec::<LoreEntry>(value, &field_path(path, key))?;
        Ok(Value::Array(entries.iter().map(|entry| Value::Object(fields(entry))).collect()))
    }

    fn write_field(key: &str, value: Value) -> Value {
        if key == "entries" { sparse_elements::<LoreEntry>(value) } else { value }
    }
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
    Greeting ["text"];
    LoreEntry;
}

const SELF_HOSTED_FIELDS: &[&str] = &["address", "port"];
const SUBSCRIPTION_FIELDS: &[&str] = &["model"];

impl ProviderCategory {
    pub fn connection_fields(self) -> &'static [&'static str] {
        match self {
            ProviderCategory::SelfHosted => SELF_HOSTED_FIELDS,
            ProviderCategory::Subscription | ProviderCategory::OauthSubscription => SUBSCRIPTION_FIELDS,
        }
    }
}

impl ConnectionPreset {
    pub fn is_known_field(key: &str) -> bool {
        is_known::<Self>(key)
    }

    pub fn is_universal_field(key: &str) -> bool {
        Self::is_known_field(key)
            && ![SELF_HOSTED_FIELDS, SUBSCRIPTION_FIELDS].iter().any(|fields| fields.contains(&key))
            && !ProviderKey::all().any(|provider| provider.adapter().connection_fields().contains(&key))
    }

    pub fn persists(key: &str, provider: &Provider) -> bool {
        Self::is_universal_field(key) || provider.connection_fields().contains(&key)
    }
}
