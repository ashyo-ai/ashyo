//! Shipped built-in instances.

use super::Meta;
use super::schema::*;

pub const DEFAULT_CONTEXT_TEMPLATE_ID: &str = "70a14366-5a33-45ca-af13-66b19cfd19fc";
pub const DEFAULT_INSTRUCT_TEMPLATE_ID: &str = "d57ec13f-d9c2-4edb-81bb-4a5d24b0d771";
pub const DEFAULT_SYSTEM_PROMPT_ID: &str = "86468580-07b9-4d63-b627-f4bb67ee4cd3";
pub const DEFAULT_PERSONA_ID: &str = "66970937-5cba-4892-9e94-70467f76fad7";
pub const DEFAULT_CHARACTER_ID: &str = "b9e7e2dd-66b9-4952-8994-022286584ec7";

const FILLER: &str =
    "Let's get started. Please respond based on the information and instructions provided above.";

fn s(text: &str) -> String {
    text.to_owned()
}

fn endpoint(intent: EndpointIntent, path: &str) -> ProviderEndpoint {
    ProviderEndpoint {
        intent,
        path: s(path),
        meta: Meta::default(),
    }
}

/// The shipped providers, in schema order.
pub fn providers() -> Vec<Provider> {
    use EndpointIntent::*;
    vec![
        Provider {
            id: s("201647b9-06eb-4ed2-818d-158551c4a8d1"),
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
            meta: Meta::default(),
        },
        Provider {
            id: s("41ccc35f-bbad-4961-9e31-a063ea42800d"),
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
            meta: Meta::default(),
        },
    ]
}

fn row(section: ContextSection) -> ContextRow {
    ContextRow {
        section,
        prefix: String::new(),
        enabled: true,
        meta: Meta::default(),
    }
}

/// The shipped context templates, in schema order.
pub fn context_templates() -> Vec<ContextTemplate> {
    use ContextSection::*;
    vec![ContextTemplate {
        id: s(DEFAULT_CONTEXT_TEMPLATE_ID),
        name: s("Default"),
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
        meta: Meta::default(),
    }]
}

/// An instruct template holding the schema defaults.
fn instruct(id: &str, name: &str) -> InstructTemplate {
    InstructTemplate {
        id: s(id),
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
        meta: Meta::default(),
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
            ..instruct(DEFAULT_INSTRUCT_TEMPLATE_ID, "Raw role labels")
        },
        InstructTemplate {
            wrap_sequences_with_newlines: true,
            user_prefix: s("### Instruction:"),
            assistant_prefix: s("### Response:"),
            system_prefix: s("### Input:"),
            story_string_suffix: s("\n\n"),
            ..instruct("9c72cf11-498f-4db5-9626-8616ebf1cd48", "Alpaca")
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
            ..instruct("43d87983-bdd8-4d77-9649-037e424c92a4", "ChatML")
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
            ..instruct("11edc1d3-9717-402e-911c-8a69c490ab84", "Gemma 2")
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
            ..instruct("fa2aa483-7841-4939-88a5-50ba807a50ce", "Gemma 4")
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
            ..instruct("dc3e7334-6e68-4093-a088-e6e0056f5355", "Gemma 4 (Thinking)")
        },
        InstructTemplate {
            system_uses_user_format: true,
            user_prefix: s("[INST] "),
            user_suffix: s(" [/INST]\n"),
            user_filler_message: s(FILLER),
            assistant_suffix: s("\n"),
            story_string_prefix: s("[INST] <<SYS>>\n"),
            story_string_suffix: s("\n<</SYS>> Understood. [/INST]"),
            ..instruct("7fd3c462-a6cb-43df-89b3-07bbb5cee323", "Llama 2 Chat")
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
            ..instruct("aca6c726-9d78-42aa-858a-bc0623e3640e", "Llama 3 Instruct")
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
            ..instruct("9665c966-919e-446b-9a3f-1e8e73b27837", "Llama 4 Instruct")
        },
        InstructTemplate {
            user_prefix: s(" [INST] "),
            user_filler_message: s(FILLER),
            assistant_prefix: s(" [/INST] "),
            assistant_suffix: s("</s>"),
            turn_end_assistant_prefix: s(" [/INST]"),
            story_string_prefix: s(" [INST] "),
            story_string_suffix: s(" [/INST] Understood.</s>"),
            ..instruct("acc57ba5-31e1-447d-9f22-e5cdd46770d7", "Mistral V1")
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
            ..instruct("492553ba-750b-40b0-8150-06eba49335b6", "Mistral V2/V3")
        },
        InstructTemplate {
            system_uses_user_format: true,
            user_prefix: s("[INST]"),
            user_filler_message: s(FILLER),
            assistant_prefix: s("[/INST]"),
            assistant_suffix: s("</s>"),
            story_string_prefix: s("[INST]"),
            story_string_suffix: s("[/INST]Understood.</s>"),
            ..instruct("5d5a7a4e-13f5-43e2-9bb0-570d1ae136bc", "Mistral V3 Tekken")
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
            ..instruct("2a85bd6f-5f10-402d-8f5f-2cd97d84d874", "Mistral V7")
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
            ..instruct("a41ca3e7-4fe5-4fc2-8d70-6b5d3fe94bd7", "Mistral V7 Tekken")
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
            ..instruct("b53c8ccf-baac-4c49-9378-0afd6a96eb1f", "Phi")
        },
    ]
}

/// The shipped system prompts, in schema order.
pub fn system_prompts() -> Vec<SystemPrompt> {
    vec![SystemPrompt {
        id: s(DEFAULT_SYSTEM_PROMPT_ID),
        name: s("Default"),
        content: String::new(),
        meta: Meta::default(),
    }]
}

/// The shipped personas, in schema order.
pub fn personas() -> Vec<Persona> {
    vec![Persona {
        id: s(DEFAULT_PERSONA_ID),
        name: s("User"),
        description: s("A curious human."),
        meta: Meta::default(),
    }]
}

/// The shipped characters, in schema order.
pub fn characters() -> Vec<Character> {
    vec![Character {
        id: s(DEFAULT_CHARACTER_ID),
        name: s("Assistant"),
        description: s(
            "The assistant gives helpful, detailed, and polite answers to the human's questions.",
        ),
        personality: String::new(),
        scenario: String::new(),
        example_messages: Vec::new(),
        greetings: Vec::new(),
        meta: Meta::default(),
    }]
}
