#![recursion_limit = "256"]

use std::fs;
use std::path::PathBuf;

use ashyo::chat::{self, Chat, HumanMessage, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Config, ContextSection, Kind, PromptPostProcessing, Protocol, ProviderKey};
use ashyo::prompt::{
    Candidate, CandidateKind, ChatMessage, Inputs, InstructValues, Role, apply_context_formatting,
};
use serde_json::{Map, Value, json};

const SYSTEM_PROMPT: &str =
    "You are a concise, imaginative storyteller.\nKeep replies under three sentences.";

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The shipped config with the default context template rendering only the system prompt row,
/// untrimmed, and adding no persona stop string.
fn config() -> Config {
    let mut config = Config::default();
    let values = json!({
        "rows": [{"section": "system_prompt"}],
        "trim_spaces": false,
        "names_as_stop_strings": false
    });
    config
        .update_item(Kind::ContextTemplate, "Default", &map(values))
        .unwrap();
    config
}

/// Set `values` on the default context template.
fn stage_context(config: &mut Config, values: Value) {
    config
        .update_item(Kind::ContextTemplate, "Default", &map(values))
        .unwrap();
}

/// A chat on `provider` with the system prompt overridden to `system_prompt` when given.
fn chat(config: &mut Config, provider: ProviderKey, system_prompt: Option<&str>) -> Chat {
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(provider)),
        system_prompt: system_prompt.map(|text| Some(text.to_owned())),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
    chat
}

fn select_instruct_template(chat: &mut Chat, config: &mut Config, name: &str) {
    let patch = SettingsPatch {
        instruct_template: Some(Some(name.to_owned())),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
}

fn set_instruct_value(chat: &Chat, config: &mut Config, key: &str, value: Value) {
    let name = chat.instruct_template(config).unwrap().name.clone();
    let mut values = Map::new();
    values.insert(key.to_owned(), value);
    config
        .update_item(Kind::InstructTemplate, &name, &values)
        .unwrap();
}

fn add_user_turn(chat: &mut Chat, content: &str) -> String {
    let message = HumanMessage::new(chat, content.to_owned());
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Human(message)));
    id
}

fn add_model_turn(chat: &mut Chat, content: &str) -> String {
    let mut message = ModelMessage::new(chat);
    message.content = content.to_owned();
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    id
}

fn populate_standard_transcript(chat: &mut Chat) {
    add_user_turn(chat, "Hello there. How are you today?");
    add_model_turn(chat, "I'm doing well, thank you! How can I help?  \n");
    add_user_turn(
        chat,
        "Tell me a story about a naïve café — with an émoji 😀.",
    );
    add_model_turn(
        chat,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself.",
    );
}

fn populate_greeting_first_transcript(chat: &mut Chat) {
    add_model_turn(chat, "Welcome, traveler. The fire is warm.");
    add_user_turn(chat, "Thank you. May I sit?");
    add_model_turn(chat, "Of course. Rest your feet.");
}

fn populate_past_participant_transcript(chat: &mut Chat) {
    let mut human = HumanMessage::new(chat, "The road forks ahead.".to_owned());
    human.participant = "Wanderer".to_owned();
    chat.register_turn(Turn::new(Message::Human(human)));
    let mut model = ModelMessage::new(chat);
    model.participant = "Nyx".to_owned();
    model.content = "Take the left path, past the old mill.".to_owned();
    chat.register_turn(Turn::new(Message::Model(model)));
    add_user_turn(chat, "And after the mill?");
    add_model_turn(chat, "A stone bridge, then the village.");
}

fn candidate(kind: CandidateKind, role: Role, content: &str) -> Candidate {
    Candidate {
        kind,
        role,
        participant: None,
        parent_id: None,
        content: content.to_owned(),
    }
}

/// An example message of the example block at `block`.
fn example(block: usize, role: Role, participant: Option<&str>, content: &str) -> Candidate {
    Candidate {
        participant: participant.map(str::to_owned),
        parent_id: Some(format!("example-block-{block}")),
        ..candidate(CandidateKind::CharacterExampleMessages, role, content)
    }
}

/// A setting of `kind` as text.
fn text_setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> String {
    let value = chat.setting(config, kind, key).unwrap().value;
    value.as_str().unwrap().to_owned()
}

/// The prompt candidates of `chat`, in prompt order: the system prompt; for each enabled row
/// of a section no earlier row has, the persona's description, or the character's description,
/// personality, and then `examples`, or its scenario, each formatted and skipped when empty;
/// then the active message of each enabled turn.
fn candidates(chat: &Chat, config: &Config, examples: &[Candidate]) -> Vec<Candidate> {
    let template = chat.context_template(config).unwrap();
    let mut candidates = Vec::new();
    let push = |candidates: &mut Vec<Candidate>, kind, content: String| {
        let content = apply_context_formatting(template, &content, false);
        if !content.is_empty() {
            candidates.push(candidate(kind, Role::System, &content));
        }
    };
    push(
        &mut candidates,
        CandidateKind::SystemPrompt,
        text_setting(chat, config, Kind::SystemPrompt, "content"),
    );
    let mut seen = Vec::new();
    for row in template.rows.iter().filter(|row| row.enabled) {
        if seen.contains(&row.section) {
            continue;
        }
        seen.push(row.section);
        let setting = |kind, key| text_setting(chat, config, kind, key);
        match row.section {
            ContextSection::Persona => push(
                &mut candidates,
                CandidateKind::Persona,
                setting(Kind::Persona, "description"),
            ),
            ContextSection::Character => {
                push(
                    &mut candidates,
                    CandidateKind::CharacterDescription,
                    setting(Kind::Character, "description"),
                );
                push(
                    &mut candidates,
                    CandidateKind::CharacterPersonality,
                    setting(Kind::Character, "personality"),
                );
                candidates.extend(examples.iter().cloned());
            }
            ContextSection::Scenario => push(
                &mut candidates,
                CandidateKind::Scenario,
                setting(Kind::Character, "scenario"),
            ),
            _ => {}
        }
    }
    for turn in chat.turns.iter().filter(|turn| turn.enabled) {
        if let Some(message) = turn.active() {
            candidates.push(Candidate {
                kind: CandidateKind::ChatMessage,
                role: message.role().into(),
                participant: Some(message.participant().to_owned()),
                parent_id: Some(turn.id.clone()),
                content: message.content().to_owned(),
            });
        }
    }
    candidates
}

fn render(chat: &Chat, config: &Config, examples: &[Candidate], continuing: bool) -> String {
    let inputs = Inputs::freeze(chat, config).unwrap();
    inputs
        .render_text_completions_prompt(&candidates(chat, config, examples), continuing)
        .unwrap()
}

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens/instruct")
        .join(format!("{name}.golden"));
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Each golden's file-name stem and the shipped instruct template it renders.
const TEMPLATES: &[(&str, &str)] = &[
    ("alpaca", "Alpaca"),
    ("chatml", "ChatML"),
    ("gemma-2", "Gemma 2"),
    ("gemma-4", "Gemma 4"),
    ("gemma-4-thinking", "Gemma 4 (Thinking)"),
    ("llama-2-chat", "Llama 2 Chat"),
    ("llama-3-instruct", "Llama 3 Instruct"),
    ("llama-4-instruct", "Llama 4 Instruct"),
    ("mistral-v1", "Mistral V1"),
    ("mistral-v2-v3", "Mistral V2/V3"),
    ("mistral-v3-tekken", "Mistral V3 Tekken"),
    ("mistral-v7", "Mistral V7"),
    ("mistral-v7-tekken", "Mistral V7 Tekken"),
    ("phi", "Phi"),
    ("raw-role-labels", "Raw role labels"),
];

/// Render the case `case` for each of `templates` on a text-completions chat set up by `setup`
/// and compare it with its golden, naming every mismatch.
fn check_goldens(
    templates: &[(&str, &str)],
    case: &str,
    system_prompt: Option<&str>,
    setup: impl Fn(&mut Chat, &mut Config),
    continuing: bool,
) {
    let mut mismatches = Vec::new();
    for &(stem, name) in templates {
        let mut config = config();
        let mut chat = chat(&mut config, ProviderKey::Koboldcpp, system_prompt);
        select_instruct_template(&mut chat, &mut config, name);
        setup(&mut chat, &mut config);
        let golden_name = format!("{stem}.{case}");
        if render(&chat, &config, &[], continuing) != golden(&golden_name) {
            mismatches.push(golden_name);
        }
    }
    assert!(mismatches.is_empty(), "mismatched goldens: {mismatches:?}");
}

// Text-completions goldens.

#[test]
fn baseline_renders_every_template_as_its_golden() {
    check_goldens(
        TEMPLATES,
        "baseline",
        Some(SYSTEM_PROMPT),
        |chat, _| populate_standard_transcript(chat),
        false,
    );
}

#[test]
fn continuing_leaves_the_last_message_open_without_a_generation_prefix() {
    check_goldens(
        &TEMPLATES[..2],
        "continue",
        Some(SYSTEM_PROMPT),
        |chat, _| populate_standard_transcript(chat),
        true,
    );
}

#[test]
fn an_empty_chat_renders_the_story_string_filler_and_generation_prefix() {
    check_goldens(
        TEMPLATES,
        "empty-chat",
        Some(SYSTEM_PROMPT),
        |_, _| {},
        false,
    );
}

#[test]
fn an_empty_system_prompt_renders_no_story_string() {
    check_goldens(
        TEMPLATES,
        "empty-system",
        None,
        |chat, _| populate_standard_transcript(chat),
        false,
    );
}

#[test]
fn a_greeting_first_chat_opens_with_the_filler_message() {
    check_goldens(
        TEMPLATES,
        "greeting-first",
        Some(SYSTEM_PROMPT),
        |chat, _| populate_greeting_first_transcript(chat),
        false,
    );
}

#[test]
fn names_always_prefixes_every_speaker_and_the_generation() {
    check_goldens(
        TEMPLATES,
        "names-always",
        Some(SYSTEM_PROMPT),
        |chat, config| {
            set_instruct_value(chat, config, "include_names", json!("always"));
            populate_standard_transcript(chat);
        },
        false,
    );
}

#[test]
fn past_participants_prefix_only_messages_from_other_participants() {
    check_goldens(
        TEMPLATES,
        "past-participants",
        Some(SYSTEM_PROMPT),
        |chat, config| {
            set_instruct_value(chat, config, "include_names", json!("past_participants"));
            populate_past_participant_transcript(chat);
        },
        false,
    );
}

#[test]
fn a_single_user_message_is_followed_by_the_generation_prefix() {
    check_goldens(
        TEMPLATES,
        "generation-prefix",
        Some(SYSTEM_PROMPT),
        |chat, _| {
            add_user_turn(chat, "Only one message.");
        },
        false,
    );
}

/// A chat on the default instruct template with a story-string suffix and the context
/// template's `rows`.
fn rows_chat(config: &mut Config, rows: Value) -> Chat {
    stage_context(config, json!({"rows": rows}));
    config
        .update_item(
            Kind::InstructTemplate,
            "Raw role labels",
            &map(json!({"story_string_suffix": "\n\n"})),
        )
        .unwrap();
    chat(config, ProviderKey::Koboldcpp, Some("Stay in character."))
}

#[test]
fn rows_render_in_row_order_with_prefixes_and_expanded_tokens() {
    let mut config = config();
    let rows = json!([
        {"section": "scenario", "prefix": "Scenario: "},
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}:\n"},
        {"section": "character", "prefix": "About {{char}}:\n"}
    ]);
    let mut chat = rows_chat(&mut config, rows);
    for (key, value) in [
        ("personality", "Warm and wry."),
        ("scenario", "A rainy border town."),
    ] {
        chat.set_setting(&config, Kind::Character, key, &json!(value))
            .unwrap();
    }
    add_user_turn(&mut chat, "Hello.");
    let examples = [
        example(0, Role::User, Some("User"), "Any rooms left?"),
        example(0, Role::Assistant, Some("Assistant"), "One, upstairs."),
    ];
    assert_eq!(
        render(&chat, &config, &examples, false),
        golden("rows.injection-order-and-newlines")
    );
}

#[test]
fn disabled_and_empty_rows_render_nothing() {
    let mut config = config();
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "Persona: ", "enabled": false},
        {"section": "character", "prefix": "Character: ", "enabled": false},
        {"section": "scenario", "prefix": "Scenario: "}
    ]);
    let mut chat = rows_chat(&mut config, rows);
    add_user_turn(&mut chat, "Hello.");
    assert_eq!(
        render(&chat, &config, &[], false),
        golden("rows.disabled-and-empty-rows-emit-nothing")
    );
}

#[test]
fn no_rendered_rows_leave_out_the_story_string_suffix() {
    let mut config = config();
    let rows = json!([
        {"section": "system_prompt", "enabled": false},
        {"section": "persona", "enabled": false}
    ]);
    let mut chat = rows_chat(&mut config, rows);
    add_user_turn(&mut chat, "Hello.");
    assert_eq!(
        render(&chat, &config, &[], false),
        golden("rows.no-emitted-rows-suppress-wrap")
    );
}

#[test]
fn separators_precede_each_example_block_and_the_chat() {
    let mut config = config();
    stage_context(
        &mut config,
        json!({
            "rows": [{"section": "system_prompt"}, {"section": "character"}],
            "example_separator": "***",
            "chat_start": "---"
        }),
    );
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, None);
    add_user_turn(&mut chat, "Hello.");
    let examples = [
        example(0, Role::User, Some("User"), "One?"),
        example(0, Role::Assistant, Some("Assistant"), "Two."),
        example(1, Role::System, None, "Narration."),
    ];
    let expected = "The assistant gives helpful, detailed, and polite answers to the human's \
                    questions.***\nUser:\nOne?\n\nAssistant:\nTwo.\n\n***\nSystem:\nNarration.\
                    \n\n---\nUser:\nHello.\n\nAssistant:\n";
    assert_eq!(render(&chat, &config, &examples, false), expected);
}

// Freezing.

fn instruct_values(config: &Config, name: &str) -> InstructValues {
    let template = config
        .instruct_templates
        .iter()
        .find(|template| template.name == name)
        .unwrap();
    template.into()
}

#[test]
fn freezing_takes_the_selected_templates_and_participants() {
    let mut config = config();
    config
        .create_item(
            Kind::Persona,
            None,
            "Ada",
            &map(json!({"description": "Me."})),
        )
        .unwrap();
    config
        .create_item(
            Kind::Character,
            None,
            "Aria",
            &map(json!({"description": "Her."})),
        )
        .unwrap();
    stage_context(
        &mut config,
        json!({"example_separator": "***", "chat_start": "---",
               "squash_system_messages": false, "prompt_post_processing": "strict"}),
    );
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, None);
    select_instruct_template(&mut chat, &mut config, "Alpaca");
    let patch = SettingsPatch {
        persona: Some("Ada".to_owned()),
        character: Some("Aria".to_owned()),
        ..Default::default()
    };
    chat.update_settings(&mut config, &patch).unwrap();

    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!(inputs.protocol, Protocol::TextCompletions);
    assert_eq!(inputs.instruct, Some(instruct_values(&config, "Alpaca")));
    assert_eq!(inputs.rows, chat.context_template(&config).unwrap().rows);
    assert_eq!(inputs.example_separator, "***");
    assert_eq!(inputs.chat_start, "---");
    assert!(!inputs.squash_system_messages);
    assert_eq!(inputs.prompt_post_processing, PromptPostProcessing::None);
    assert_eq!(inputs.persona, "Ada");
    assert_eq!(inputs.character, "Aria");

    let chat = self::chat(&mut config, ProviderKey::Openrouter, None);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!(inputs.protocol, Protocol::ChatCompletions);
    assert_eq!(inputs.instruct, None);
    assert_eq!(inputs.prompt_post_processing, PromptPostProcessing::Strict);
    assert_eq!(inputs.render_text_completions_prompt(&[], false), None);
}

#[test]
fn frozen_inputs_ignore_later_changes() {
    let mut config = config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&mut chat);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let selected = candidates(&chat, &config, &[]);
    set_instruct_value(&chat, &mut config, "user_prefix", json!("Human:\n"));
    stage_context(&mut config, json!({"rows": []}));
    let rendered = inputs
        .render_text_completions_prompt(&selected, false)
        .unwrap();
    assert_eq!(rendered, golden("raw-role-labels.baseline"));
    assert_ne!(render(&chat, &config, &[], false), rendered);
}

#[test]
fn freezing_needs_a_provider() {
    let config = config();
    let chat = Chat::new(None);
    assert!(matches!(
        Inputs::freeze(&chat, &config),
        Err(chat::Error::NoProvider)
    ));
}

/// The frozen samplers as one object. Values are in the settings' canonical JSON, an integral
/// real written as an integer.
fn sampler_pairs(inputs: &Inputs) -> Value {
    let mut object = Map::new();
    for (name, value) in &inputs.samplers {
        object.insert(name.clone(), value.clone());
    }
    Value::Object(object)
}

#[test]
fn koboldcpp_samplers_are_the_active_ones_under_its_names_with_the_stop_sequences() {
    let mut config = config();
    let chat = chat(&mut config, ProviderKey::Koboldcpp, None);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let expected = json!({
        "adaptive_decay": 0.9, "adaptive_target": -0.01, "add_bos_token": true,
        "ban_eos_token": false, "do_sample": true, "dry_allowed_length": 2, "dry_base": 1.75,
        "dry_multiplier": 0, "dry_penalty_last_n": -1,
        "dry_sequence_breakers": ["\n", ":", "\"", "*"], "dynatemp": false,
        "dynatemp_exponent": 1, "temp_max": 2, "temp_min": 0, "epsilon_cutoff": 0,
        "eta_cutoff": 0, "frequency_penalty": 0, "grammar_retain_state": false,
        "ignore_eos_token": false, "logit_biases": [], "max_length": 1024, "min_keep": 0,
        "min_p": 0.01, "mirostat_eta": 0.1, "mirostat": 0, "mirostat_tau": 5, "num_beams": 1,
        "presence_penalty": 0, "render_special": false, "rep_pen": 1.1, "rep_pen_decay": 0,
        "rep_pen_range": 0, "rep_pen_size": 0, "rep_pen_slope": 1,
        "sampler_order": [6, 0, 1, 3, 4, 2, 5], "skew": 0, "skip_special_tokens": true,
        "smoothing_curve": 1, "smoothing_factor": 0, "spaces_between_special_tokens": true,
        "stop_sequence": ["User:", "Assistant:", "System:"], "temperature": 1, "tfs": 1,
        "top_a": 0, "top_k": 0, "nsigma": 0, "top_p": 0.95, "trim_stop": true,
        "typical": 1, "xtc_probability": 0, "xtc_threshold": 0.1
    });
    assert_eq!(sampler_pairs(&inputs), expected);
    let names: Vec<&str> = inputs.samplers.iter().map(|(n, _)| n.as_str()).collect();
    let expected_names: Vec<&str> = expected
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(names, expected_names);
}

#[test]
fn samplers_read_overrides_and_join_the_global_banned_tokens_first() {
    let mut config = config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, None);
    let patch = SettingsPatch {
        global_banned_tokens: Some(vec!["a".to_owned()]),
        sampler_overrides: map(json!({
            "banned_tokens": ["b"],
            "seed": 7,
            "grammar_string": "",
            "stop": ["END"]
        })),
        ..Default::default()
    };
    chat.update_settings(&mut config, &patch).unwrap();
    let samplers = sampler_pairs(&Inputs::freeze(&chat, &config).unwrap());
    assert_eq!(samplers["banned_tokens"], json!(["a", "b"]));
    assert_eq!(samplers["sampler_seed"], json!(7));
    assert_eq!(
        samplers["stop_sequence"],
        json!(["END", "User:", "Assistant:", "System:"])
    );
    assert!(samplers.get("grammar").is_none());
}

#[test]
fn openrouter_samplers_are_the_active_ones_it_takes() {
    let mut config = config();
    let chat = chat(&mut config, ProviderKey::Openrouter, None);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let expected = json!({
        "frequency_penalty": 0, "logit_bias": null, "max_tokens": 1024, "min_p": 0,
        "presence_penalty": 0, "repetition_penalty": 1, "temperature": 1, "top_a": 0,
        "top_k": 0, "top_p": 1, "verbosity": null
    });
    assert_eq!(sampler_pairs(&inputs), expected);
}

// Chat-completions messages.

fn roles(messages: &[ChatMessage]) -> Vec<Role> {
    messages.iter().map(|message| message.role).collect()
}

/// A chat-completions chat with the system prompt `Be brief.` on a context template with
/// `rows`.
fn messages_chat(config: &mut Config, rows: Value) -> Chat {
    stage_context(config, json!({"rows": rows}));
    chat(config, ProviderKey::Openrouter, Some("Be brief."))
}

fn build_messages(chat: &Chat, config: &Config, examples: &[Candidate]) -> Vec<ChatMessage> {
    Inputs::freeze(chat, config)
        .unwrap()
        .build_chat_completions_messages(&candidates(chat, config, examples))
}

fn narration() -> Candidate {
    example(0, Role::System, None, "Pure narration with no speakers.")
}

#[test]
fn squashing_merges_the_leading_system_messages() {
    let mut config = config();
    let rows =
        json!([{"section": "system_prompt"}, {"section": "persona"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(
        roles(&messages),
        [Role::System, Role::Assistant, Role::User]
    );
    assert_eq!(
        messages[0].content,
        "Be brief.\n\nA curious human.\n\nThe assistant gives helpful, detailed, and polite \
         answers to the human's questions."
    );
}

#[test]
fn squashing_leaves_example_messages_apart() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[narration()]);
    assert_eq!(roles(&messages), [Role::System, Role::System, Role::User]);
    assert_eq!(messages[1].content, "Pure narration with no speakers.");
}

#[test]
fn without_squashing_each_system_candidate_is_a_message() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "persona"}]);
    let mut chat = messages_chat(&mut config, rows);
    stage_context(&mut config, json!({"squash_system_messages": false}));
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(roles(&messages), [Role::System, Role::System, Role::User]);
}

#[test]
fn row_candidates_take_their_row_prefix_with_expanded_tokens() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "persona", "prefix": "{{user}}'s persona: "}]);
    let mut chat = messages_chat(&mut config, rows);
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(
        messages[0].content,
        "Be brief.\n\nUser's persona: A curious human."
    );
}

#[test]
fn merge_consecutive_joins_runs_of_one_role() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    stage_context(
        &mut config,
        json!({"prompt_post_processing": "merge_consecutive"}),
    );
    add_user_turn(&mut chat, "Hello.");
    add_user_turn(&mut chat, "Anyone?");
    let messages = build_messages(&chat, &config, &[narration()]);
    assert_eq!(roles(&messages), [Role::System, Role::User]);
    assert!(
        messages[0]
            .content
            .ends_with("\n\nPure narration with no speakers.")
    );
    assert_eq!(messages[1].content, "Hello.\n\nAnyone?");
}

#[test]
fn semi_strict_demotes_later_system_messages() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    stage_context(
        &mut config,
        json!({"prompt_post_processing": "semi_strict"}),
    );
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let examples = [
        example(0, Role::User, Some("User"), "A question?"),
        example(1, Role::System, None, "Pure narration with no speakers."),
    ];
    let messages = build_messages(&chat, &config, &examples);
    assert_eq!(
        roles(&messages),
        [Role::System, Role::User, Role::Assistant, Role::User]
    );
    assert_eq!(
        messages[1].content,
        "A question?\n\nPure narration with no speakers."
    );
}

#[test]
fn strict_inserts_a_leading_user_message() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "strict"}));
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(
        roles(&messages),
        [Role::System, Role::User, Role::Assistant, Role::User]
    );
    assert_eq!(messages[1].content, "[Start a new chat]");

    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(roles(&messages), [Role::System, Role::User]);
}

#[test]
fn single_user_collapses_everything_into_one_user_message() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    stage_context(
        &mut config,
        json!({"prompt_post_processing": "single_user"}),
    );
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config, &[]);
    assert_eq!(
        messages,
        [ChatMessage {
            role: Role::User,
            content: "Be brief.\n\nWelcome, traveler.\n\nHello.".to_owned()
        }]
    );
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert!(inputs.build_chat_completions_messages(&[]).is_empty());
}

// Context formatting.

#[test]
fn editing_a_message_formats_its_content_as_the_context_template_sets() {
    let mut config = config();
    stage_context(
        &mut config,
        json!({"normalize_whitespace": true, "trim_spaces": true}),
    );
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, None);
    add_user_turn(&mut chat, "Hello.");
    let id = add_model_turn(&mut chat, "A reply.");
    chat.edit_message(&config, &id, "  spaced\n\n\n\nout reply  ")
        .unwrap();
    assert_eq!(
        chat.find_message(&id).unwrap().content(),
        "spaced\n\nout reply"
    );
    assert!(chat.time_modified.is_some());
    assert!(chat.turns[1].time_modified.is_some());

    stage_context(&mut config, json!({"normalize_whitespace": false}));
    chat.edit_message(&config, &id, "  spaced\n\n\n\nout reply  ")
        .unwrap();
    assert_eq!(
        chat.find_message(&id).unwrap().content(),
        "spaced\n\n\n\nout reply"
    );
    assert!(matches!(
        chat.edit_message(&config, "zz", "x"),
        Err(chat::Error::MessageNotFound)
    ));
}

#[test]
fn formatting_output_trims_an_incomplete_last_sentence() {
    let mut config = config();
    stage_context(
        &mut config,
        json!({"trim_spaces": true, "trim_incomplete_sentences": true}),
    );
    let template = &config.context_templates[0];
    let format = |text, output| apply_context_formatting(template, text, output);
    assert_eq!(
        format("\"It holds.\" She checked the rope again and then", true),
        "\"It holds.\""
    );
    assert_eq!(format("No terminator here", true), "No terminator here");
    assert_eq!(format("Wait… “Really?”» and", true), "Wait… “Really?”»");
    assert_eq!(format(" Done. and ", false), "Done. and");
}

#[test]
fn normalizing_keeps_at_most_two_line_feeds_in_a_row_and_trims() {
    let mut config = config();
    stage_context(&mut config, json!({"normalize_whitespace": true}));
    let template = &config.context_templates[0];
    assert_eq!(
        apply_context_formatting(template, "\n a\n\n\n\nb\r\n\n\nc \t", false),
        "a\n\nb\r\n\nc"
    );
}
