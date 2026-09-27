//! Shipped built-in instances.

use super::schema::*;

/// The name of the shipped context template a chat selects by default.
pub const DEFAULT_CONTEXT_TEMPLATE: &str = "Default";
/// The name of the shipped instruct template a chat selects by default.
pub const DEFAULT_INSTRUCT_TEMPLATE: &str = "Raw role labels";
/// The name of the shipped system prompt a chat selects by default.
pub const DEFAULT_SYSTEM_PROMPT: &str = "Default";
/// The name of the shipped persona a chat selects by default.
pub const DEFAULT_PERSONA: &str = "User";
/// The name of the shipped character a chat selects by default.
pub const DEFAULT_CHARACTER: &str = "Assistant";

const FILLER: &str =
    "Let's get started. Please respond based on the information and instructions provided above.";

fn s(text: &str) -> String {
    text.to_owned()
}

fn endpoint(intent: EndpointIntent, path: &str) -> ProviderEndpoint {
    ProviderEndpoint {
        intent,
        path: s(path),
    }
}

/// The shipped providers, in schema order.
pub fn providers() -> Vec<Provider> {
    use EndpointIntent::*;
    vec![
        Provider {
            key: ProviderKey::Koboldcpp,
            category: ProviderCategory::SelfHosted,
            address: s("127.0.0.1"),
            port: Some(5001),
            ssl: false,
            endpoints: vec![
                endpoint(TextCompletions, "api/extra/generate/stream"),
                endpoint(CurrentModel, "api/v1/model"),
                endpoint(TokenCount, "api/extra/tokencount"),
                endpoint(Abort, "api/extra/abort"),
                endpoint(MaxContext, "api/extra/true_max_context_length"),
            ],
        },
        Provider {
            key: ProviderKey::Openrouter,
            category: ProviderCategory::Subscription,
            address: s("openrouter.ai"),
            port: None,
            ssl: true,
            endpoints: vec![
                endpoint(ChatCompletions, "api/v1/chat/completions"),
                endpoint(ModelList, "api/v1/models"),
                endpoint(ModelProviderList, "api/v1/providers"),
            ],
        },
    ]
}

/// The shipped provider with `key`.
pub fn provider(key: ProviderKey) -> Provider {
    providers()
        .into_iter()
        .find(|provider| provider.key == key)
        .expect("every provider key is shipped")
}

fn row(section: ContextSection) -> ContextRow {
    ContextRow {
        section,
        prefix: String::new(),
        enabled: true,
    }
}

/// The shipped context templates, in schema order.
pub fn context_templates() -> Vec<ContextTemplate> {
    use ContextSection::*;
    vec![ContextTemplate {
        name: s(DEFAULT_CONTEXT_TEMPLATE),
        example_separator: String::new(),
        chat_start: String::new(),
        separators_as_stop_strings: false,
        names_as_stop_strings: true,
        normalize_whitespace: false,
        trim_spaces: true,
        trim_incomplete_sentences: false,
        squash_system_messages: true,
        prompt_post_processing: PromptPostProcessing::None,
        rows: vec![
            row(SystemPrompt),
            row(LoreEarly),
            row(Persona),
            row(Character),
            row(Scenario),
            row(LoreLate),
        ],
    }]
}

/// An instruct template holding the schema defaults.
fn instruct(name: &str) -> InstructTemplate {
    InstructTemplate {
        name: s(name),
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

fn stop(text: &str) -> Option<StopSequence> {
    Some(StopSequence::Text(s(text)))
}

/// The shipped instruct templates, in schema order.
pub fn instruct_templates() -> Vec<InstructTemplate> {
    vec![
        InstructTemplate {
            include_names: IncludeNames::Never,
            user_prefix: s("User:\n"),
            user_suffix: s("\n\n"),
            assistant_prefix: s("Assistant:\n"),
            assistant_suffix: s("\n\n"),
            system_prefix: s("System:\n"),
            system_suffix: s("\n\n"),
            ..instruct(DEFAULT_INSTRUCT_TEMPLATE)
        },
        InstructTemplate {
            wrap_sequences_with_newlines: true,
            user_prefix: s("### Instruction:"),
            assistant_prefix: s("### Response:"),
            system_prefix: s("### Input:"),
            story_string_suffix: s("\n\n"),
            ..instruct("Alpaca")
        },
        InstructTemplate {
            stop_sequence: stop("<|im_end|>"),
            wrap_sequences_with_newlines: true,
            user_prefix: s("<|im_start|>user"),
            user_suffix: s("<|im_end|>\n"),
            assistant_prefix: s("<|im_start|>assistant"),
            assistant_suffix: s("<|im_end|>\n"),
            system_prefix: s("<|im_start|>system"),
            system_suffix: s("<|im_end|>\n"),
            story_string_prefix: s("<|im_start|>system"),
            story_string_suffix: s("<|im_end|>\n"),
            ..instruct("ChatML")
        },
        InstructTemplate {
            stop_sequence: stop("<end_of_turn>"),
            wrap_sequences_with_newlines: true,
            system_uses_user_format: true,
            user_prefix: s("<start_of_turn>user"),
            user_suffix: s("<end_of_turn>\n"),
            assistant_prefix: s("<start_of_turn>model"),
            assistant_suffix: s("<end_of_turn>\n"),
            story_string_prefix: s("<start_of_turn>user"),
            story_string_suffix: s("<end_of_turn>\n"),
            ..instruct("Gemma 2")
        },
        InstructTemplate {
            stop_sequence: stop("<turn|>"),
            user_prefix: s("<|turn>user\n"),
            user_suffix: s("<turn|>\n"),
            assistant_prefix: s("<|turn>model\n"),
            assistant_suffix: s("<turn|>\n"),
            system_prefix: s("<|turn>system\n"),
            system_suffix: s("<turn|>\n"),
            story_string_prefix: s("<|turn>system\n"),
            story_string_suffix: s("<turn|>\n"),
            reasoning_prefix: s("<|channel>thought\n"),
            reasoning_suffix: s("<channel|>"),
            reasoning_separator: s("\n\n"),
            generation_emits_empty_reasoning: true,
            ..instruct("Gemma 4")
        },
        InstructTemplate {
            stop_sequence: stop("<turn|>"),
            user_prefix: s("<|turn>user\n"),
            user_suffix: s("<turn|>\n"),
            assistant_prefix: s("<|turn>model\n"),
            assistant_suffix: s("<turn|>\n"),
            system_prefix: s("<|turn>system\n"),
            system_suffix: s("<turn|>\n"),
            story_string_prefix: s("<|turn>system\n<|think|>\n"),
            story_string_suffix: s("<turn|>\n"),
            reasoning_prefix: s("<|channel>thought\n"),
            reasoning_suffix: s("<channel|>"),
            reasoning_separator: s("\n\n"),
            ..instruct("Gemma 4 (Thinking)")
        },
        InstructTemplate {
            system_uses_user_format: true,
            user_prefix: s("[INST] "),
            user_suffix: s(" [/INST]\n"),
            user_filler_message: s(FILLER),
            assistant_suffix: s("\n"),
            story_string_prefix: s("[INST] <<SYS>>\n"),
            story_string_suffix: s("\n<</SYS>> Understood. [/INST]"),
            ..instruct("Llama 2 Chat")
        },
        InstructTemplate {
            stop_sequence: stop("<|eot_id|>"),
            user_prefix: s("<|start_header_id|>user<|end_header_id|>\n\n"),
            user_suffix: s("<|eot_id|>"),
            assistant_prefix: s("<|start_header_id|>assistant<|end_header_id|>\n\n"),
            assistant_suffix: s("<|eot_id|>"),
            system_prefix: s("<|start_header_id|>system<|end_header_id|>\n\n"),
            system_suffix: s("<|eot_id|>"),
            story_string_prefix: s("<|start_header_id|>system<|end_header_id|>\n\n"),
            story_string_suffix: s("<|eot_id|>"),
            ..instruct("Llama 3 Instruct")
        },
        InstructTemplate {
            stop_sequence: stop("<|eot|>"),
            system_uses_user_format: true,
            user_prefix: s("<|header_start|>user<|header_end|>\n\n"),
            user_suffix: s("<|eot|>"),
            assistant_prefix: s("<|header_start|>assistant<|header_end|>\n\n"),
            assistant_suffix: s("<|eot|>"),
            story_string_prefix: s("<|begin_of_text|><|header_start|>system<|header_end|>\n\n"),
            story_string_suffix: s("<|eot|>"),
            ..instruct("Llama 4 Instruct")
        },
        InstructTemplate {
            user_prefix: s(" [INST] "),
            user_filler_message: s(FILLER),
            assistant_prefix: s(" [/INST] "),
            assistant_suffix: s("</s>"),
            turn_end_assistant_prefix: s(" [/INST]"),
            story_string_prefix: s(" [INST] "),
            story_string_suffix: s(" [/INST] Understood.</s>"),
            ..instruct("Mistral V1")
        },
        InstructTemplate {
            system_uses_user_format: true,
            user_prefix: s("[INST] "),
            user_filler_message: s(FILLER),
            assistant_prefix: s("[/INST] "),
            assistant_suffix: s("</s>"),
            turn_end_assistant_prefix: s("[/INST]"),
            story_string_prefix: s("[INST] "),
            story_string_suffix: s("[/INST] Understood.</s>"),
            ..instruct("Mistral V2/V3")
        },
        InstructTemplate {
            system_uses_user_format: true,
            user_prefix: s("[INST]"),
            user_filler_message: s(FILLER),
            assistant_prefix: s("[/INST]"),
            assistant_suffix: s("</s>"),
            story_string_prefix: s("[INST]"),
            story_string_suffix: s("[/INST]Understood.</s>"),
            ..instruct("Mistral V3 Tekken")
        },
        InstructTemplate {
            stop_sequence: stop("</s>"),
            user_prefix: s("[INST] "),
            user_suffix: s("[/INST]"),
            assistant_prefix: s(" "),
            assistant_suffix: s("</s>"),
            system_prefix: s("[SYSTEM_PROMPT] "),
            system_suffix: s("[/SYSTEM_PROMPT]"),
            story_string_prefix: s("[SYSTEM_PROMPT] "),
            story_string_suffix: s("[/SYSTEM_PROMPT]"),
            ..instruct("Mistral V7")
        },
        InstructTemplate {
            stop_sequence: stop("</s>"),
            user_prefix: s("[INST]"),
            user_suffix: s("[/INST]"),
            assistant_suffix: s("</s>"),
            system_prefix: s("[SYSTEM_PROMPT]"),
            system_suffix: s("[/SYSTEM_PROMPT]"),
            story_string_prefix: s("[SYSTEM_PROMPT]"),
            story_string_suffix: s("[/SYSTEM_PROMPT]"),
            ..instruct("Mistral V7 Tekken")
        },
        InstructTemplate {
            stop_sequence: stop("<|end|>"),
            user_prefix: s("<|user|>\n"),
            user_suffix: s("<|end|>\n"),
            assistant_prefix: s("<|assistant|>\n"),
            assistant_suffix: s("<|end|>\n"),
            system_prefix: s("<|system|>\n"),
            system_suffix: s("<|end|>\n"),
            story_string_prefix: s("<|system|>\n"),
            story_string_suffix: s("<|end|>\n"),
            ..instruct("Phi")
        },
    ]
}

/// The shipped system prompts, in schema order.
pub fn system_prompts() -> Vec<SystemPrompt> {
    vec![SystemPrompt {
        name: s(DEFAULT_SYSTEM_PROMPT),
        content: String::new(),
    }]
}

/// The shipped personas, in schema order.
pub fn personas() -> Vec<Persona> {
    vec![Persona {
        name: s(DEFAULT_PERSONA),
        description: s("A curious human."),
    }]
}

/// The shipped characters, in schema order.
pub fn characters() -> Vec<Character> {
    vec![Character {
        name: s(DEFAULT_CHARACTER),
        description: s(
            "The assistant gives helpful, detailed, and polite answers to the human's questions.",
        ),
        personality: String::new(),
        scenario: String::new(),
        example_messages: Vec::new(),
        greetings: Vec::new(),
    }]
}
