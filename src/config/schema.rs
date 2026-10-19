use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use strum::{IntoStaticStr, VariantArray};

use super::node::{
    DISPLAY_NAME, Node, as_array, field_path, fields, invalid, is_known, load_node, load_vec, nodes, sparse_elements,
};
use super::refusal::Refusal;
use super::registry::{Lookup, fields};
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

impl Protocol {
    pub fn label(self) -> &'static str {
        self.into()
    }

    pub fn serializes_prompt(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }

    pub fn continues_message(self) -> bool {
        match self {
            Protocol::ChatCompletions => false,
            Protocol::TextCompletions => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum IncludeNames {
    Always,
    Never,
    #[strum(serialize = "Past participants")]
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
    Compatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum PromptPostProcessing {
    #[default]
    None,
    #[strum(serialize = "Merge consecutive")]
    MergeConsecutive,
    #[strum(serialize = "Semi-strict")]
    SemiStrict,
    Strict,
    #[strum(serialize = "Single user message")]
    SingleUser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Verbosity {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "title_case")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningDisplay {
    #[strum(serialize = "Always expanded")]
    AlwaysExpanded,
    #[strum(serialize = "Always collapsed")]
    AlwaysCollapsed,
    #[strum(serialize = "Only last expanded")]
    LastExpanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum MessageTimingDisplay {
    Hidden,
    #[strum(serialize = "Under header")]
    UnderHeader,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum ReadingFormat {
    #[strum(serialize = "Full width")]
    FullWidth,
    #[strum(serialize = "Narrow (45)")]
    Narrow,
    #[strum(serialize = "Classic (66)")]
    Classic,
    #[strum(serialize = "Accessible (80)")]
    Accessible,
    #[strum(serialize = "Fast (100)")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum ReplyAlert {
    Off,
    #[strum(serialize = "When unfocused")]
    WhenUnfocused,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum LoreEntrySortBy {
    #[strum(serialize = "Book order")]
    BookOrder,
    Comment,
    #[strum(serialize = "Insertion order")]
    InsertionOrder,
    Priority,
}

impl LoreEntrySortBy {
    pub fn next(self) -> LoreEntrySortBy {
        match self {
            LoreEntrySortBy::BookOrder => LoreEntrySortBy::Comment,
            LoreEntrySortBy::Comment => LoreEntrySortBy::InsertionOrder,
            LoreEntrySortBy::InsertionOrder => LoreEntrySortBy::Priority,
            LoreEntrySortBy::Priority => LoreEntrySortBy::BookOrder,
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

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct Ui {
        "Appearance" {
            color_scheme: ColorScheme => Enum "Theme colors" "Choose the color scheme.",
            chat_sort_by: ChatSortBy => Enum "Chat sort criteria" "Choose the default ordering for the chat picker.",
            chat_sort_ascending: bool => Boolean "Sort chats ascending"
                "Choose the default sort direction for the chat picker.",
            lore_entry_sort_by: LoreEntrySortBy => Enum "Lore entry sort criteria"
                "Choose the ordering for a lore book's entry list.",
            lore_entry_sort_ascending: bool => Boolean "Sort lore entries ascending"
                "Choose the sort direction for a lore book's entry list.",
            reading_format: ReadingFormat => Enum "Reading format"
                "Center the transcript at a line length from typography and accessibility standards.",
            show_message_timestamps: bool => Boolean "Show message timestamps"
                "Show the timestamp in each message header.",
            show_message_indices: bool => Boolean "Show message indices"
                "Show the numeric message index in each message header.",
            show_message_token_count: bool => Boolean "Show message token count"
                "Show generated token counts when available.",
            show_message_duration: bool => Boolean "Show message duration" "Show generation duration when available.",
            message_timing_display: MessageTimingDisplay => Enum "Message timing"
                "Draw the timing lines under each message header when available.",
            show_context_marker: bool => Boolean "Show context marker"
                "Mark where the last prompt's chat history began.",
            render_markdown: bool => Boolean "Render markdown"
                "Enable markdown rendering for message and reasoning text.",
            reasoning_display: ReasoningDisplay => Enum "Reasoning display"
                "Control the default expansion behavior of reasoning blocks.",
            highlight_dialogue: bool => Boolean "Highlight dialogue"
                "Render dialogue in a distinct color from prose and action text.",
            highlight_code_syntax: bool => Boolean "Code block syntax highlighting"
                "Enable syntax highlighting for code blocks.",
            reply_alert: ReplyAlert => Enum "Reply alert" "Notify the desktop when a reply finishes or fails.",
        }
        _ {
            export_disabled_messages: bool => Boolean,
            export_reasoning: bool => Boolean,
            export_metadata: bool => Boolean,
            export_swipes: bool => Boolean,
            export_diagnostics: bool => Boolean,
        }
    }
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            color_scheme: ColorScheme::AshyoDark,
            chat_sort_by: ChatSortBy::TimeModified,
            chat_sort_ascending: false,
            lore_entry_sort_by: LoreEntrySortBy::BookOrder,
            lore_entry_sort_ascending: true,
            reading_format: ReadingFormat::FullWidth,
            show_message_timestamps: true,
            show_message_indices: true,
            show_message_token_count: false,
            show_message_duration: false,
            message_timing_display: MessageTimingDisplay::Hidden,
            show_context_marker: true,
            render_markdown: true,
            reasoning_display: ReasoningDisplay::AlwaysCollapsed,
            highlight_dialogue: true,
            highlight_code_syntax: true,
            reply_alert: ReplyAlert::WhenUnfocused,
            export_disabled_messages: false,
            export_reasoning: false,
            export_metadata: false,
            export_swipes: false,
            export_diagnostics: false,
        }
    }
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct Backend {
        _ {
            connect_timeout: i64 => Number(1..),
            read_timeout: i64 => Number(1..),
        }
    }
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

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct ConnectionPreset {
        _ {
            name: String => Text,
            provider: ProviderKey => Enum,
            protocol: Protocol => Enum,
        }
        "Endpoint" {
            address: Option<String> => Text,
            port: Option<i64> => Number(1..=65535),
            #[serde(deserialize_with = "v::base_url")]
            base_url: Option<String> => Text "Base URL",
        }
        "Authentication" {
            #[serde(deserialize_with = "v::optional_string")]
            account: Option<String> => Account,
        }
        "Model" {
            #[serde(deserialize_with = "v::optional_string")]
            model: Option<String> => ModelPicker,
        }
        "Request" {
            #[serde(deserialize_with = "v::json_object")]
            extra_request_fields: Option<Map<String, Value>> => Json,
        }
        "Routing" {
            model_providers: Vec<String> => ModelProviderPicker,
            model_quantizations: Vec<String> => MultiSelect,
            allow_fallback_providers: bool => Boolean,
        }
        "Context" {
            context_size: Option<i64> => Number(1..),
            context_size_auto_update: bool => Boolean "Auto-update on connect",
        }
    }
}

impl Default for ConnectionPreset {
    fn default() -> Self {
        ConnectionPreset {
            name: String::new(),
            provider: ProviderKey::all().next().expect("a provider is registered"),
            protocol: Protocol::TextCompletions,
            address: None,
            port: None,
            base_url: None,
            account: None,
            model: None,
            extra_request_fields: None,
            model_providers: Vec::new(),
            model_quantizations: Vec::new(),
            allow_fallback_providers: true,
            context_size: None,
            context_size_auto_update: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SamplerGlobals {
    pub banned_tokens: Vec<String>,
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct TextCompletionsSamplers {
        "Output" {
            max_tokens: i64 => Number(1..) "Max length",
            seed: i64 => Number(-1..),
        }
        "Sampling" {
            temperature: f64 => Number,
            min_p: f64 => Number(0.0..=1.0) "Min P",
            top_p: f64 => Number(0.0..=1.0) "Top P",
            top_k: i64 => Number "Top K",
            top_a: f64 => Number(0.0..=1.0) "Top A",
            typical_p: f64 => Number(0.0..=1.0) "Typical P",
            tfs: f64 => Number(0.0..=1.0) "TFS",
            top_n_sigma: f64 => Number "Top N sigma",
        }
        "XTC" {
            xtc_threshold: f64 => Number(0.0..=1.0) "XTC threshold",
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
            adaptive_target: f64 => Number(..=1.0),
            adaptive_decay: f64 => Number(0.0..=1.0),
        }
        "Dynamic temperature" {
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
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct ChatCompletionsSamplers {
        "Output" {
            max_tokens: i64 => Number(1..),
            seed: Option<i64> => Number(-1..),
        }
        "Sampling" {
            min_p: Option<f64> => Number(0.0..=1.0) "Min P",
            temperature: Option<f64> => Number(0.0..=2.0),
            top_a: Option<f64> => Number(0.0..=1.0) "Top A",
            top_k: Option<i64> => Number(0..) "Top K",
            top_p: Option<f64> => Number(0.0..=1.0) "Top P",
        }
        "Penalties" {
            frequency_penalty: Option<f64> => Number(-2.0..=2.0),
            presence_penalty: Option<f64> => Number(-2.0..=2.0),
            repetition_penalty: Option<f64> => Number(0.0..=2.0),
        }
        "Model behavior" {
            reasoning_effort: Option<ReasoningEffort> => Enum,
            verbosity: Option<Verbosity> => Enum,
        }
        "Misc." {
            #[serde(deserialize_with = "v::logit_bias")]
            logit_bias: Option<BTreeMap<String, f64>> => Json,
            stop: Option<Vec<String>> => Json,
        }
    }
}

impl Default for ChatCompletionsSamplers {
    fn default() -> Self {
        ChatCompletionsSamplers {
            max_tokens: 1024,
            seed: Some(-1),
            min_p: None,
            temperature: Some(1.0),
            top_a: None,
            top_k: None,
            top_p: Some(1.0),
            frequency_penalty: Some(0.0),
            presence_penalty: Some(0.0),
            repetition_penalty: None,
            reasoning_effort: None,
            verbosity: None,
            logit_bias: None,
            stop: Some(Vec::new()),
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

impl Lookup for TextCompletionsPreset {
    fn lookup(&self, key: &str) -> Option<Value> {
        if key == "name" { Some(Value::String(self.name.clone())) } else { self.samplers.lookup(key) }
    }
}

impl Lookup for ChatCompletionsPreset {
    fn lookup(&self, key: &str) -> Option<Value> {
        if key == "name" { Some(Value::String(self.name.clone())) } else { self.samplers.lookup(key) }
    }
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

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct ContextTemplate {
        _ {
            name: String => Text,
        }
        "Context template" {
            rows: Vec<ContextRow> => CheckboxList,
            squash_system_messages: bool => Boolean,
            prompt_post_processing: PromptPostProcessing => Enum "Prompt post-processing",
            example_separator: String => Text,
            chat_start: String => Text,
            separators_as_stop_strings: bool => Boolean,
            names_as_stop_strings: bool => Boolean,
            strip_character_name: bool => Boolean "Strip the character's name from replies"
                "Remove a leading “Name:” from the character's replies.",
            end_at_persona_line: bool => Boolean "End replies where the persona speaks"
                "Cut a reply at a line that starts with the persona's name.",
            normalize_whitespace: bool => Boolean,
            trim_spaces: bool => Boolean,
            trim_incomplete_sentences: bool => Boolean,
        }
    }
}

impl Default for ContextTemplate {
    fn default() -> Self {
        ContextTemplate {
            name: String::new(),
            rows: Vec::new(),
            squash_system_messages: true,
            prompt_post_processing: PromptPostProcessing::None,
            example_separator: String::new(),
            chat_start: String::new(),
            separators_as_stop_strings: false,
            names_as_stop_strings: true,
            strip_character_name: true,
            end_at_persona_line: true,
            normalize_whitespace: false,
            trim_spaces: true,
            trim_incomplete_sentences: false,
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

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct InstructTemplate {
        _ {
            name: String => Text,
        }
        "Instruct template" {
            sequences_as_stop_strings: bool => Boolean,
            wrap_sequences_with_newlines: bool => Boolean "Wrap sequences in newlines",
            include_names: IncludeNames => Enum,
            system_uses_user_format: bool => Boolean "System uses the same format as user",
            user_prefix: String => Text,
            user_suffix: String => Text,
            user_filler_message: String => TextArea,
            assistant_prefix: String => Text,
            assistant_suffix: String => Text,
            turn_end_assistant_prefix: String => Text "Assistant prefix for turn end",
            system_prefix: String => Text,
            system_suffix: String => Text,
            story_string_prefix: String => Text,
            story_string_suffix: String => Text,
            stop_sequence: Option<StopSequence> => Text,
            reasoning_prefix: String => Text,
            reasoning_suffix: String => Text,
            generation_emits_empty_reasoning: bool => Boolean "Emit empty reasoning at turn end",
        }
    }
}

impl Default for InstructTemplate {
    fn default() -> Self {
        InstructTemplate {
            name: String::new(),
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
            stop_sequence: Some(StopSequence::Text(String::new())),
            reasoning_prefix: String::new(),
            reasoning_suffix: String::new(),
            generation_emits_empty_reasoning: false,
        }
    }
}

fields! {
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    pub struct SystemPrompt {
        _ {
            name: String => Text,
        }
        "System prompt" {
            content: String => TextArea "System prompt",
        }
    }
}

fields! {
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    pub struct Persona {
        _ {
            name: String => Text,
        }
        "Persona" {
            display_name: String => Text "Name",
            description: String => TextArea,
            lore_books: Vec<String> => LoreBooks "Lore books",
        }
    }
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

fields! {
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    pub struct Character {
        _ {
            name: String => Text,
        }
        "Character" {
            display_name: String => Text "Name",
            description: String => TextArea,
            personality: String => TextArea,
            scenario: String => TextArea,
            system_prompt: String => TextArea,
            prefer_system_prompt: bool => Boolean "Prefer the card's system prompt"
                "Use the card's system prompt instead of the chat's; {{original}} inserts the chat's.",
            post_history_instructions: String => TextArea "Post-history instructions",
            prefer_post_history_instructions: bool => Boolean "Prefer the card's post-history instructions"
                "Send the card's post-history instructions after the chat history; {{original}} inserts nothing here.",
            #[serde(deserialize_with = "v::swipe_list")]
            greetings: Vec<Greeting> => CheckboxList,
            example_messages: Vec<String> => TextList,
            lore_books: Vec<String> => LoreBooks "Lore books",
            regex_scripts: Vec<String> => RegexScripts "Regex scripts",
        }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum LorePosition {
    #[strum(serialize = "Before character")]
    BeforeChar,
    #[strum(serialize = "After character")]
    AfterChar,
    #[strum(serialize = "Before examples")]
    BeforeExamples,
    #[strum(serialize = "After examples")]
    AfterExamples,
    #[strum(serialize = "At depth")]
    AtDepth,
    Outlet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum LoreRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum SelectiveLogic {
    #[strum(serialize = "Any secondary key")]
    AndAny,
    #[strum(serialize = "All secondary keys")]
    AndAll,
    #[strum(serialize = "No secondary key")]
    NotAny,
    #[strum(serialize = "Not all secondary keys")]
    NotAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum GenerationType {
    Send,
    Swipe,
    Continue,
    #[strum(serialize = "/sysgen")]
    Sysgen,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CharacterFilter {
    pub names: Vec<String>,
    pub exclude: bool,
}

impl CharacterFilter {
    pub fn admits(&self, character: &str) -> bool {
        self.names.is_empty() || self.names.iter().any(|name| name == character) != self.exclude
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum LoreInsertionStrategy {
    #[strum(serialize = "Character lore first")]
    CharacterFirst,
    #[strum(serialize = "Chat lore first")]
    ChatFirst,
    #[strum(serialize = "Sorted evenly")]
    Evenly,
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct LoreEntry {
        _ {
            uid: i64 => Number(0..=2147483646),
        }
        "Lore entry" {
            comment: String => Text,
            keys: Vec<String> => Keys,
            secondary_keys: Vec<String> => Keys,
            selective: bool => Boolean,
            selective_logic: SelectiveLogic => Enum "Secondary logic",
            constant: bool => Boolean,
            enabled: bool => Boolean,
            insertion_order: i64 => Number,
            priority: Option<i64> => Number,
            probability: i64 => Number(0..=100) "Trigger %",
            exclude_recursion: bool => Boolean "Non-recursable",
            prevent_recursion: bool => Boolean "Prevent further recursion",
            delay_until_recursion: i64 => Number(0..) "Delay until recursion",
            group: String => Text "Inclusion group",
            group_override: bool => Boolean "Prioritize",
            group_weight: i64 => Number(1..=10000) "Group weight",
            use_group_scoring: Option<bool> => Tristate "Group scoring",
            sticky: i64 => Number(0..),
            cooldown: i64 => Number(0..),
            delay: i64 => Number(0..),
            ignore_budget: bool => Boolean,
            position: LorePosition => Enum,
            depth: i64 => Number(0..=9999),
            role: LoreRole => Enum,
            outlet_name: String => Text,
            scan_depth: Option<i64> => Number(0..=1000),
            case_sensitive: Option<bool> => Tristate "Case-sensitive",
            match_whole_words: Option<bool> => Tristate,
            match_character_description: bool => Boolean,
            match_character_personality: bool => Boolean,
            match_scenario: bool => Boolean,
            match_persona_description: bool => Boolean,
            character_filter: CharacterFilter => Characters "Characters",
            triggers: Vec<GenerationType> => Checkboxes "Generation types",
            automation_id: String => Text "Automation ID",
            content: String => TextArea,
        }
    }
}

impl Default for LoreEntry {
    fn default() -> Self {
        LoreEntry {
            uid: 0,
            comment: String::new(),
            keys: Vec::new(),
            secondary_keys: Vec::new(),
            selective: false,
            selective_logic: SelectiveLogic::AndAny,
            constant: false,
            enabled: true,
            insertion_order: 100,
            priority: None,
            probability: 100,
            exclude_recursion: false,
            prevent_recursion: false,
            delay_until_recursion: 0,
            group: String::new(),
            group_override: false,
            group_weight: 100,
            use_group_scoring: None,
            sticky: 0,
            cooldown: 0,
            delay: 0,
            ignore_budget: false,
            position: LorePosition::BeforeChar,
            depth: 4,
            role: LoreRole::System,
            outlet_name: String::new(),
            scan_depth: None,
            case_sensitive: None,
            match_whole_words: None,
            match_character_description: false,
            match_character_personality: false,
            match_scenario: false,
            match_persona_description: false,
            character_filter: CharacterFilter::default(),
            triggers: Vec::new(),
            automation_id: String::new(),
            content: String::new(),
        }
    }
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct LoreSettings {
        _ {
            books: Vec<String> => LoreBooks "Lore books",
        }
        "Activation" {
            lore_scan_depth: i64 => Number(0..=1000) "Lore scan depth",
            lore_budget_percent: i64 => Number(1..=100) "Lore budget (%)",
            lore_budget_cap: i64 => Number(0..=65536) "Lore budget cap",
            lore_min_activations: i64 => Number(0..=100) "Minimum activations",
            lore_min_activations_depth: i64 => Number(0..=100) "Minimum activations depth",
            lore_recursive: bool => Boolean "Recursive scan",
            lore_max_recursion_steps: i64 => Number(0..=10) "Maximum recursion steps",
            lore_insertion_strategy: LoreInsertionStrategy => Enum "Lore insertion strategy",
            lore_include_names: bool => Boolean "Scan with names",
            lore_case_sensitive: bool => Boolean "Case-sensitive keys",
            lore_match_whole_words: bool => Boolean "Match whole words",
            lore_group_scoring: bool => Boolean "Group scoring",
        }
    }
}

impl Default for LoreSettings {
    fn default() -> Self {
        LoreSettings {
            books: Vec::new(),
            lore_scan_depth: 2,
            lore_budget_percent: 25,
            lore_budget_cap: 0,
            lore_min_activations: 0,
            lore_min_activations_depth: 0,
            lore_recursive: true,
            lore_max_recursion_steps: 0,
            lore_insertion_strategy: LoreInsertionStrategy::CharacterFirst,
            lore_include_names: true,
            lore_case_sensitive: false,
            lore_match_whole_words: true,
            lore_group_scoring: false,
        }
    }
}

fields! {
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    pub struct LoreBook {
        _ {
            name: String => Text,
            next_uid: i64 => Number(0..=2147483647),
        }
        "Lore book" {
            entries: Vec<LoreEntry> => CheckboxList,
        }
    }
}

impl Node for LoreBook {
    const REQUIRED: &'static [&'static str] = &["name"];

    fn load_field(key: &str, value: &Value, path: &str) -> super::Result<Value> {
        if key != "entries" {
            return Ok(value.clone());
        }
        let path = field_path(path, key);
        let entries = load_vec::<LoreEntry>(value, &path)?;
        let mut seen = HashSet::new();
        if let Some(at) = entries.iter().position(|entry| !seen.insert(entry.uid)) {
            let uid = entries[at].uid;
            return Err(super::Error::DuplicateUid { uid, path: field_path(&format!("{path}[{at}]"), "uid") });
        }
        Ok(Value::Array(entries.iter().map(|entry| Value::Object(fields(entry))).collect()))
    }

    fn write_field(key: &str, value: Value) -> Value {
        if key == "entries" { sparse_elements::<LoreEntry>(value) } else { value }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum RegexTarget {
    #[strum(serialize = "Your messages")]
    YourMessages,
    Replies,
    #[strum(serialize = "Lore content")]
    LoreContent,
    Reasoning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum RegexMode {
    Rewrite,
    #[strum(serialize = "Display only")]
    DisplayOnly,
    #[strum(serialize = "Prompt only")]
    PromptOnly,
    #[strum(serialize = "Display and prompt")]
    DisplayAndPrompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
pub enum PatternMacros {
    None,
    Raw,
    Escaped,
}

fields! {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct RegexScript {
        _ {
            name: String => Text,
        }
        "Regex script" {
            enabled: bool => Boolean,
            global: bool => Boolean "Global" "Run in every chat, not only those of a character that lists it.",
            pattern: String => Text "Pattern" "Written /pattern/flags with flags from gimsuy, or bare.",
            replacement: String => TextArea "Replacement"
                "$0 or {{match}} for the match, $1 and up for groups, $<name> for named groups.",
            trim_strings: Vec<String> => TextList "Trim strings" "Removed from each captured group.",
            applies_to: Vec<RegexTarget> => Checkboxes "Applies to",
            mode: RegexMode => Enum,
            min_depth: Option<i64> => Number(0..) "Min depth" "Counted in messages from the newest, which is 0.",
            max_depth: Option<i64> => Number(0..) "Max depth" "Counted in messages from the newest, which is 0.",
            run_on_edit: bool => Boolean "Run on edit" "A rewrite also runs on a message saved from the editor.",
            macros_in_pattern: PatternMacros => Enum "Macros in pattern",
        }
    }
}

impl Default for RegexScript {
    fn default() -> Self {
        RegexScript {
            name: String::new(),
            enabled: true,
            global: false,
            pattern: String::new(),
            replacement: String::new(),
            trim_strings: Vec::new(),
            applies_to: Vec::new(),
            mode: RegexMode::Rewrite,
            min_depth: None,
            max_depth: None,
            run_on_edit: false,
            macros_in_pattern: PatternMacros::None,
        }
    }
}

impl Node for RegexScript {
    const REQUIRED: &'static [&'static str] = &["name"];

    fn check(&self, path: &str) -> super::Result<()> {
        crate::rules::check_pattern(self)
            .map_err(|reason| super::Error::InvalidPattern { path: field_path(path, "pattern"), reason })
    }
}

nodes! {
    Ui;
    LoreSettings;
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
    LoreEntry ["uid"];
}

impl ConnectionPreset {
    pub fn is_known_field(key: &str) -> bool {
        is_known::<Self>(key)
    }

    pub fn is_universal_field(key: &str) -> bool {
        Self::is_known_field(key)
            && !ProviderKey::all().any(|provider| provider.adapter().connection_fields().contains(&key))
    }

    pub fn persists(key: &str, provider: &Provider) -> bool {
        Self::is_universal_field(key) || provider.connection_fields().contains(&key)
    }
}
