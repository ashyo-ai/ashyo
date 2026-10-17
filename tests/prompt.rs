use std::time::{Duration, Instant};

use ashyo::chat::{self, Chat};
use ashyo::config::{Config, Kind, PromptPostProcessing, Protocol};
use ashyo::context::{Collector, RequestType};
use ashyo::prompt::{
    Candidate, CandidateKind, ChatMessage, Inputs, InstructValues, Placement, Role, apply_context_formatting,
};
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::settings_patch;
use serde_json::{Map, Value, json};

use crate::chats;
use crate::estimate;
use crate::json;
use crate::staging;
use crate::transcript;

use chats::{chat, stage_context};
use estimate::{candidates, full_snapshot, placed};
use json::map;
use staging::golden;
use transcript::{
    SYSTEM_PROMPT, add_model_turn, add_system_turn, add_user_turn, populate_greeting_first_transcript,
    populate_long_transcript, populate_past_participant_transcript, populate_standard_transcript,
};
use uuid::Uuid;

fn config() -> Config {
    let mut config = chats::config(json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"names_as_stop_strings": false}));
    config
}

fn select_instruct_template(chat: &mut Chat, config: &mut Config, name: &str) {
    let patch = settings_patch!(instruct_template: Some(Some(name.to_owned())));
    chat.update_settings(config, &patch).unwrap();
}

fn set_instruct_value(chat: &Chat, config: &mut Config, key: &str, value: Value) {
    let name = chat.instruct_template(config).unwrap().name.clone();
    let mut values = Map::new();
    values.insert(key.to_owned(), value);
    config.update_item(Kind::InstructTemplate, &name, &values).unwrap();
}

fn set_examples(chat: &mut Chat, config: &Config, blocks: &[&str]) {
    chat.set_setting(config, Kind::Character, "example_messages", &json!(blocks)).unwrap();
}

fn render(chat: &Chat, config: &Config, continuing: bool) -> String {
    let snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    let request_type = if continuing { RequestType::CompletionContinue } else { RequestType::Completion };
    snapshot.inputs.render_text_completions_prompt(&snapshot.plan.candidates, request_type).unwrap()
}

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
        let mut chat = chat(&mut config, koboldcpp::KEY, system_prompt);
        select_instruct_template(&mut chat, &mut config, name);
        setup(&mut chat, &mut config);
        let golden_name = format!("instruct/{stem}.{case}");
        if render(&chat, &config, continuing) != golden(&golden_name) {
            mismatches.push(golden_name);
        }
    }
    assert!(mismatches.is_empty(), "mismatched goldens: {mismatches:?}");
}

#[test]
fn baseline_renders_every_template_as_its_golden() {
    check_goldens(TEMPLATES, "baseline", Some(SYSTEM_PROMPT), |chat, _| populate_standard_transcript(chat), false);
}

#[test]
fn continuing_leaves_the_last_message_open_without_a_generation_prefix() {
    check_goldens(&TEMPLATES[..2], "continue", Some(SYSTEM_PROMPT), |chat, _| populate_standard_transcript(chat), true);
}

#[test]
fn an_empty_chat_renders_the_story_string_and_prefix() {
    check_goldens(TEMPLATES, "empty-chat", Some(SYSTEM_PROMPT), |_, _| {}, false);
}

#[test]
fn an_empty_system_prompt_renders_no_story_string() {
    check_goldens(TEMPLATES, "empty-system", None, |chat, _| populate_standard_transcript(chat), false);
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

#[test]
fn a_system_message_takes_the_system_sequences_without_a_name() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_instruct_value(&chat, &mut config, "include_names", json!("always"));
    add_user_turn(&mut chat, "Hello.");
    add_system_turn(&mut chat, "The storm passes.");
    let prompt = render(&chat, &config, false);
    assert!(prompt.contains("User:\nUser: Hello.\n\nSystem:\nThe storm passes.\n\n"), "{prompt}");
}

#[test]
fn a_sysgen_prompt_follows_the_history_and_the_reply_opens_as_the_system() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_instruct_value(&chat, &mut config, "include_names", json!("always"));
    set_instruct_value(&chat, &mut config, "user_filler_message", json!("Begin."));
    let prompt =
        Candidate::new(CandidateKind::SysgenPrompt, Role::System, "Set the scene.".to_owned(), 0, Collector::Sysgen);
    let render = |chat: &Chat| {
        let mut items = candidates(chat, &config);
        items.push(prompt.clone());
        Inputs::freeze(chat, &config).unwrap().render_text_completions_prompt(&items, RequestType::Sysgen).unwrap()
    };
    let tail = "System:\nSet the scene.\n\nAssistant:\nSystem: ";
    let empty = render(&chat);
    assert!(empty.ends_with(&format!("User:\nUser: Begin.\n\n{tail}")), "the filler ends the empty history: {empty}");
    add_user_turn(&mut chat, "Hello.");
    let after = render(&chat);
    assert!(after.ends_with(&format!("User:\nUser: Hello.\n\n{tail}")), "{after}");
}

#[test]
fn the_history_is_built_from_the_path_after_a_switch() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&mut chat);
    let story = render(&chat, &config, false);
    let (first_reply, tail) = (chat.path()[1].id, chat.path()[3].id);
    chat.switch_leaf(Some(first_reply)).unwrap();
    add_user_turn(&mut chat, "Tell me about the moon instead.");

    let mut branch = self::chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    add_user_turn(&mut branch, "Hello there. How are you today?");
    add_model_turn(&mut branch, "I'm doing well, thank you! How can I help?  \n");
    add_user_turn(&mut branch, "Tell me about the moon instead.");
    let rendered = render(&chat, &config, false);
    assert_eq!(rendered, render(&branch, &config, false));
    assert!(!rendered.contains("café"), "{rendered}");

    chat.switch_leaf(Some(tail)).unwrap();
    assert_eq!(render(&chat, &config, false), story, "the old branch is kept");
}

fn render_placed(chat: &Chat, config: &Config, placed: &[Candidate], request_type: RequestType) -> String {
    let prompt =
        Candidate::new(CandidateKind::SysgenPrompt, Role::System, "Set the scene.".into(), 0, Collector::Sysgen);
    let prompt = (request_type == RequestType::Sysgen).then_some(prompt);
    let items = [placed, &candidates(chat, config), prompt.as_slice()].concat();
    Inputs::freeze(chat, config).unwrap().render_text_completions_prompt(&items, request_type).unwrap()
}

#[test]
fn inserted_items_land_by_depth_from_the_newest_message_and_join_by_role() {
    let mut config = config();
    stage_context(&mut config, json!({"chat_start": "---"}));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    set_instruct_value(&chat, &mut config, "include_names", json!("always"));
    add_user_turn(&mut chat, "Hello.");
    add_model_turn(&mut chat, "Welcome.");
    add_user_turn(&mut chat, "Tell me more.");
    let items = [
        placed(Role::System, Placement::Depth(0), "Rain falls."),
        placed(Role::Assistant, Placement::Depth(0), "Assistant is wary of User."),
        placed(Role::User, Placement::Depth(0), "Ask about the moon."),
        placed(Role::System, Placement::Depth(0), "Night comes."),
        placed(Role::System, Placement::AfterHistory, "Reply briefly."),
        placed(Role::System, Placement::Depth(2), "The inn is warm."),
        placed(Role::System, Placement::Depth(3), "Earlier."),
        placed(Role::System, Placement::Depth(7), "Long ago."),
    ];
    let expected = "---\nSystem:\nLong ago.\n\nSystem:\nEarlier.\n\nUser:\nUser: Hello.\n\n\
                    System:\nThe inn is warm.\n\nAssistant:\nAssistant: Welcome.\n\nUser:\nUser: Tell me more.\n\n\
                    Assistant:\nAssistant: Assistant is wary of User.\n\nUser:\nUser: Ask about the moon.\n\n\
                    System:\nRain falls.\nNight comes.\n\nSystem:\nReply briefly.\n\nAssistant:\nAssistant: ";
    assert_eq!(render_placed(&chat, &config, &items, RequestType::Completion), expected);
}

#[test]
fn the_continued_message_and_the_sysgen_prompt_stay_below_inserted_items() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let items = [
        placed(Role::System, Placement::AfterHistory, "Last."),
        placed(Role::System, Placement::Depth(0), "Newest."),
        placed(Role::System, Placement::Depth(1), "Above one."),
    ];
    let rendered = render_placed(&chat, &config, &items, RequestType::Sysgen);
    let expected = "System:\nAbove one.\n\nUser:\nHello.\n\nSystem:\nNewest.\n\nSystem:\nLast.\n\n\
                    System:\nSet the scene.\n\nAssistant:\n";
    assert_eq!(rendered, expected);
    add_model_turn(&mut chat, "The road runs on");
    let rendered = render_placed(&chat, &config, &items, RequestType::CompletionContinue);
    let expected = "User:\nHello.\n\nSystem:\nAbove one.\n\nSystem:\nNewest.\n\nSystem:\nLast.\n\n\
                    Assistant:\nThe road runs on";
    assert_eq!(rendered, expected);
}

#[test]
fn without_history_inserted_items_form_it_deepest_first() {
    let mut config = config();
    stage_context(&mut config, json!({"chat_start": "---"}));
    let chat = chat(&mut config, koboldcpp::KEY, None);
    set_instruct_value(&chat, &mut config, "user_filler_message", json!("Begin."));
    let items = [
        placed(Role::System, Placement::AfterHistory, "Last."),
        placed(Role::User, Placement::Depth(0), "Near."),
        placed(Role::System, Placement::Depth(4), "Deep."),
    ];
    let expected = "---\nUser:\nBegin.\n\nSystem:\nDeep.\n\nUser:\nNear.\n\nSystem:\nLast.\n\nAssistant:\n";
    assert_eq!(render_placed(&chat, &config, &items, RequestType::Completion), expected);
}

fn rows_chat(config: &mut Config, rows: Value) -> Chat {
    stage_context(config, json!({"rows": rows}));
    config
        .update_item(Kind::InstructTemplate, "Raw role labels", &map(json!({"story_string_suffix": "\n\n"})))
        .unwrap();
    chat(config, koboldcpp::KEY, Some("Stay in character."))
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
    for (key, value) in [("personality", "Warm and wry."), ("scenario", "A rainy border town.")] {
        chat.set_setting(&config, Kind::Character, key, &json!(value)).unwrap();
    }
    add_user_turn(&mut chat, "Hello.");
    set_examples(&mut chat, &config, &["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]);
    assert_eq!(render(&chat, &config, false), golden("instruct/rows.injection-order-and-newlines"));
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
    assert_eq!(render(&chat, &config, false), golden("instruct/rows.disabled-and-empty-rows-emit-nothing"));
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
    assert_eq!(render(&chat, &config, false), golden("instruct/rows.no-emitted-rows-suppress-wrap"));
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
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    set_examples(&mut chat, &config, &["{{user}}: One?\n{{char}}: Two.", "Narration."]);
    let expected = "The assistant gives helpful, detailed, and polite answers to the human's \
                    questions.***\nUser:\nOne?\n\nAssistant:\nTwo.\n\n***\nSystem:\nNarration.\
                    \n\n---\nUser:\nHello.\n\nAssistant:\n";
    assert_eq!(render(&chat, &config, false), expected);
}

fn instruct_values(config: &Config, name: &str) -> InstructValues {
    let template = config.instruct_templates.iter().find(|template| template.name == name).unwrap();
    template.into()
}

#[test]
fn freezing_takes_the_selected_templates_and_participants() {
    let mut config = config();
    config.create_item(Kind::Persona, None, "Ada", &map(json!({"description": "Me."}))).unwrap();
    config.create_item(Kind::Character, None, "Aria", &map(json!({"description": "Her."}))).unwrap();
    stage_context(
        &mut config,
        json!({"example_separator": "***", "chat_start": "---",
               "squash_system_messages": false, "prompt_post_processing": "strict"}),
    );
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    select_instruct_template(&mut chat, &mut config, "Alpaca");
    let patch = settings_patch!(
        persona: Some("Ada".to_owned()),
        character: Some("Aria".to_owned()),
    );
    chat.update_settings(&mut config, &patch).unwrap();

    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!(inputs.provider, koboldcpp::KEY);
    assert_eq!(inputs.model, None);
    assert_eq!(inputs.protocol, Protocol::TextCompletions);
    assert_eq!(inputs.instruct, Some(instruct_values(&config, "Alpaca")));
    assert_eq!(inputs.rows, chat.context_template(&config).unwrap().rows);
    assert_eq!(inputs.example_separator, "***");
    assert_eq!(inputs.chat_start, "---");
    assert!(!inputs.squash_system_messages);
    assert_eq!(inputs.prompt_post_processing, PromptPostProcessing::None);
    assert_eq!(inputs.persona, "Ada");
    assert_eq!(inputs.character, "Aria");

    let mut chat = self::chat(&mut config, openrouter::KEY, None);
    chat.set_setting(&config, Kind::Connection, "model", &json!("test/model-1")).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!(inputs.provider, openrouter::KEY);
    assert_eq!(inputs.model.as_deref(), Some("test/model-1"));
    assert_eq!(inputs.protocol, Protocol::ChatCompletions);
    assert_eq!(inputs.instruct, None);
    assert_eq!(inputs.prompt_post_processing, PromptPostProcessing::Strict);
    assert_eq!(inputs.render_text_completions_prompt(&[], RequestType::Completion), None);
}

#[test]
fn a_participant_s_display_name_speaks_for_it_wherever_its_name_did() {
    let mut config = config();
    let rows = json!([{"section": "persona", "prefix": "About {{user}}: "}]);
    stage_context(&mut config, json!({"rows": rows, "names_as_stop_strings": true}));
    for (name, description) in [("Ada (work)", "Busy."), ("Ada (home)", "Calm.")] {
        let values = map(json!({"display_name": "Ada", "description": description}));
        config.create_item(Kind::Persona, None, name, &values).unwrap();
    }
    let values =
        map(json!({"display_name": "Nyx", "description": "Her.", "greetings": ["{{char}} waves at {{user}}."]}));
    config.create_item(Kind::Character, None, "Nyx (2)", &values).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    set_instruct_value(&chat, &mut config, "include_names", json!("past_participants"));
    let select =
        |persona: &str| settings_patch!(persona: Some(persona.to_owned()), character: Some("Nyx (2)".to_owned()));
    chat.update_settings(&mut config, &select("Ada (work)")).unwrap();
    transcript::add_turn(&mut chat, |chat| {
        chat::Message::Human(chat::HumanMessage::new(chat, &config, "Hi.".to_owned()))
    });
    transcript::add_turn(&mut chat, |chat| {
        let mut message = chat::HumanMessage::new(chat, &config, "Hello.".to_owned());
        message.participant = "Bea".into();
        chat::Message::Human(message)
    });
    chat.update_settings(&mut config, &select("Ada (home)")).unwrap();
    let speakers: Vec<&str> = chat.path().iter().map(|turn| turn.active().unwrap().participant()).collect();
    assert_eq!(speakers, ["Nyx", "Ada", "Bea"], "each message recorded the display name it was spoken under");
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!((inputs.persona.as_str(), inputs.character.as_str()), ("Ada", "Nyx"));
    assert_eq!(chat.text_completions_stop_sequences(&config).unwrap(), ["User:", "Assistant:", "System:", "\nAda:"]);
    let expected = "About Ada: Calm.Assistant:\nNyx waves at Ada.\n\nUser:\nHi.\n\nUser:\nBea: Hello.\n\nAssistant:\n";
    assert_eq!(render(&chat, &config, false), expected, "the same display name is one speaker for past participants");
}

#[test]
fn frozen_inputs_ignore_later_changes() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&mut chat);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let selected = candidates(&chat, &config);
    set_instruct_value(&chat, &mut config, "user_prefix", json!("Human:\n"));
    stage_context(&mut config, json!({"rows": []}));
    let rendered = inputs.render_text_completions_prompt(&selected, RequestType::Completion).unwrap();
    assert_eq!(rendered, golden("instruct/raw-role-labels.baseline"));
    assert_ne!(render(&chat, &config, false), rendered);
}

#[test]
fn freezing_needs_a_provider() {
    let config = config();
    let chat = Chat::new(None);
    assert!(matches!(Inputs::freeze(&chat, &config), Err(chat::Error::NoProvider)));
}

fn sampler_pairs(inputs: &Inputs) -> Value {
    let mut object = Map::new();
    for (name, value) in &inputs.samplers {
        object.insert(name.clone(), value.clone());
    }
    Value::Object(object)
}

#[test]
fn koboldcpp_samplers_are_the_active_ones_under_its_names() {
    let mut config = config();
    let chat = chat(&mut config, koboldcpp::KEY, None);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let expected = json!({
        "max_length": 1024, "temperature": 1, "min_p": 0.01, "top_p": 0.95, "top_k": 0,
        "top_a": 0, "typical": 1, "tfs": 1, "nsigma": 0, "xtc_threshold": 0.1, "xtc_probability": 0,
        "dry_multiplier": 0, "dry_base": 1.75, "dry_allowed_length": 2, "dry_penalty_last_n": -1,
        "dry_sequence_breakers": ["\n", ":", "\"", "*"], "logit_bias": null,
        "stop_sequence": ["User:", "Assistant:", "System:"], "mirostat": 0, "mirostat_tau": 5,
        "mirostat_eta": 0.1, "rep_pen": 1.1, "rep_pen_range": 0, "rep_pen_slope": 1,
        "presence_penalty": 0, "smoothing_factor": 0, "smoothing_curve": 1, "adaptive_target": -0.01,
        "adaptive_decay": 0.9, "dynatemp_range": 0, "dynatemp_exponent": 1, "ban_eos_token": false,
        "bypass_eos": false, "grammar_retain_state": false, "sampler_order": [6, 0, 1, 3, 4, 2, 5],
        "render_special": false, "trim_stop": true
    });
    assert_eq!(sampler_pairs(&inputs), expected);
    let names: Vec<&str> = inputs.samplers.iter().map(|(n, _)| n.as_str()).collect();
    let expected_names: Vec<&str> = expected.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    assert_eq!(names, expected_names);
}

#[test]
fn koboldcpp_takes_the_dynamic_temperature_range_and_logit_bias_object() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    let patch = settings_patch!(
        sampler_overrides: map(json!({"dynamic_temperature_range": 0.5, "logit_bias": {"1": 5}})),
    );
    chat.update_settings(&mut config, &patch).unwrap();
    let samplers = sampler_pairs(&Inputs::freeze(&chat, &config).unwrap());
    assert_eq!(samplers["dynatemp_range"], json!(0.5));
    assert_eq!(samplers["logit_bias"], json!({"1": 5}));
}

#[test]
fn samplers_read_overrides_and_join_the_global_banned_tokens_first() {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["a".to_owned()]),
        sampler_overrides: map(json!({
            "banned_tokens": ["b"],
            "seed": 7,
            "grammar_string": "",
            "stop": ["END"]
        })),
    );
    chat.update_settings(&mut config, &patch).unwrap();
    let samplers = sampler_pairs(&Inputs::freeze(&chat, &config).unwrap());
    assert_eq!(samplers["banned_tokens"], json!(["a", "b"]));
    assert_eq!(samplers["sampler_seed"], json!(7));
    assert_eq!(samplers["stop_sequence"], json!(["END", "User:", "Assistant:", "System:"]));
    assert!(samplers.get("grammar").is_none());
}

#[test]
fn openrouter_samplers_are_the_active_ones_it_takes() {
    let mut config = config();
    let chat = chat(&mut config, openrouter::KEY, None);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let expected = json!({
        "frequency_penalty": 0, "logit_bias": null, "max_tokens": 1024, "min_p": 0,
        "presence_penalty": 0, "reasoning.effort": null, "repetition_penalty": 1, "temperature": 1, "top_a": 0,
        "top_k": 0, "top_p": 1, "verbosity": null
    });
    assert_eq!(sampler_pairs(&inputs), expected);
}

fn roles(messages: &[ChatMessage]) -> Vec<Role> {
    messages.iter().map(|message| message.role).collect()
}

fn messages_chat(config: &mut Config, rows: Value) -> Chat {
    stage_context(config, json!({"rows": rows}));
    chat(config, openrouter::KEY, Some("Be brief."))
}

fn build_messages(chat: &Chat, config: &Config) -> Vec<ChatMessage> {
    let snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    snapshot.inputs.build_chat_completions_messages(&snapshot.plan.candidates)
}

const NARRATION: &str = "Pure narration with no speakers.";

#[test]
fn squashing_merges_the_leading_system_messages() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "persona"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::Assistant, Role::User]);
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
    set_examples(&mut chat, &config, &[NARRATION]);
    let messages = build_messages(&chat, &config);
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
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::System, Role::User]);
}

#[test]
fn row_candidates_take_their_row_prefix_with_expanded_tokens() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "persona", "prefix": "{{user}}'s persona: "}]);
    let mut chat = messages_chat(&mut config, rows);
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config);
    assert_eq!(messages[0].content, "Be brief.\n\nUser's persona: A curious human.");
}

#[test]
fn merge_consecutive_joins_runs_of_one_role() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    stage_context(&mut config, json!({"prompt_post_processing": "merge_consecutive"}));
    add_user_turn(&mut chat, "Hello.");
    add_user_turn(&mut chat, "Anyone?");
    set_examples(&mut chat, &config, &[NARRATION]);
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::User]);
    assert!(messages[0].content.ends_with("\n\nPure narration with no speakers."));
    assert_eq!(messages[1].content, "Hello.\n\nAnyone?");
}

#[test]
fn semi_strict_demotes_later_system_messages() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    let mut chat = messages_chat(&mut config, rows);
    stage_context(&mut config, json!({"prompt_post_processing": "semi_strict"}));
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    set_examples(&mut chat, &config, &["{{user}}: A question?", NARRATION]);
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::User, Role::Assistant, Role::User]);
    assert_eq!(messages[1].content, "A question?\n\nPure narration with no speakers.");
}

#[test]
fn strict_inserts_a_leading_user_message() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "strict"}));
    add_model_turn(&mut chat, "Welcome, traveler.");
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::User, Role::Assistant, Role::User]);
    assert_eq!(messages[1].content, "[Start a new chat]");

    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    add_user_turn(&mut chat, "Hello.");
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::User]);
}

#[test]
fn single_user_collapses_everything_into_one_user_message_labelled_by_speaker() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}, {"section": "character"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "single_user"}));
    set_examples(&mut chat, &config, &["{{user}}: Any rooms?\n{{char}}: One, upstairs.", NARRATION]);
    populate_past_participant_transcript(&mut chat);
    add_system_turn(&mut chat, "Night falls.");
    add_model_turn(&mut chat, "Assistant: Rest here.");
    let sysgen =
        Candidate::new(CandidateKind::SysgenPrompt, Role::System, "Set the scene.".into(), 0, Collector::Sysgen);
    let items = [candidates(&chat, &config), vec![sysgen]].concat();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let content = [
        "Be brief.",
        "The assistant gives helpful, detailed, and polite answers to the human's questions.",
        "User: Any rooms?",
        "Assistant: One, upstairs.",
        NARRATION,
        "Wanderer: The road forks ahead.",
        "Nyx: Take the left path, past the old mill.",
        "User: And after the mill?",
        "Assistant: A stone bridge, then the village.",
        "Night falls.",
        "Assistant: Rest here.",
        "Set the scene.",
    ]
    .join("\n\n");
    assert_eq!(inputs.build_chat_completions_messages(&items), [ChatMessage { role: Role::User, content }]);
    assert!(inputs.build_chat_completions_messages(&[]).is_empty());
}

#[test]
fn each_inserted_item_is_its_own_message_where_it_lands() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"squash_system_messages": false}));
    add_user_turn(&mut chat, "Hello.");
    add_model_turn(&mut chat, "Welcome.");
    let inserted = [
        placed(Role::System, Placement::AfterHistory, "Reply briefly."),
        placed(Role::System, Placement::Depth(1), "Rain falls."),
        placed(Role::User, Placement::Depth(1), "User asks Assistant about the moon."),
        placed(Role::System, Placement::Depth(1), "Night comes."),
    ];
    let items = [&inserted[..], &candidates(&chat, &config)].concat();
    let messages = Inputs::freeze(&chat, &config).unwrap().build_chat_completions_messages(&items);
    let contents: Vec<(Role, &str)> = messages.iter().map(|message| (message.role, message.content.as_str())).collect();
    let expected = [
        (Role::System, "Be brief."),
        (Role::User, "Hello."),
        (Role::User, "User asks Assistant about the moon."),
        (Role::System, "Rain falls."),
        (Role::System, "Night comes."),
        (Role::Assistant, "Welcome."),
        (Role::System, "Reply briefly."),
    ];
    assert_eq!(contents, expected);
    stage_context(&mut config, json!({"prompt_post_processing": "single_user"}));
    let waved = [placed(Role::User, Placement::Depth(0), "User: I wave.")];
    let messages = Inputs::freeze(&chat, &config).unwrap().build_chat_completions_messages(&waved);
    assert_eq!(messages[0].content, "User: I wave.", "the text already carries its speaker label");
}

#[test]
fn a_system_message_is_sent_in_place() {
    let mut config = config();
    let mut chat = messages_chat(&mut config, json!([{"section": "system_prompt"}]));
    add_user_turn(&mut chat, "Hello.");
    add_system_turn(&mut chat, "The storm passes.");
    add_system_turn(&mut chat, "Night falls.");
    add_model_turn(&mut chat, "Welcome, traveler.");
    let messages = build_messages(&chat, &config);
    assert_eq!(roles(&messages), [Role::System, Role::User, Role::System, Role::Assistant]);
    assert_eq!(messages[2].content, "The storm passes.\n\nNight falls.");
}

#[test]
fn editing_a_message_applies_the_context_formatting() {
    let mut config = config();
    stage_context(&mut config, json!({"normalize_whitespace": true, "trim_spaces": true}));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let id = add_model_turn(&mut chat, "A reply.");
    let turn = chat.turns[1].id;
    chat.edit_message(&config, turn, id, "  spaced\n\n\n\nout reply  ").unwrap();
    assert_eq!(chat.find_message(id).unwrap().content(), "spaced\n\nout reply");
    assert!(chat.time_modified.is_some());
    assert!(chat.turns[1].time_modified.is_some());

    stage_context(&mut config, json!({"normalize_whitespace": false}));
    chat.edit_message(&config, turn, id, "  spaced\n\n\n\nout reply  ").unwrap();
    assert_eq!(chat.find_message(id).unwrap().content(), "spaced\n\n\n\nout reply");
    assert!(matches!(chat.edit_message(&config, turn, Uuid::nil(), "x"), Err(chat::Error::MessageNotFound)));
}

#[test]
fn formatting_output_trims_an_incomplete_last_sentence() {
    let mut config = config();
    stage_context(&mut config, json!({"trim_spaces": true, "trim_incomplete_sentences": true}));
    let template = &config.context_templates[0];
    let format = |text, output| apply_context_formatting(template, text, output);
    assert_eq!(format("\"It holds.\" She checked the rope again and then", true), "\"It holds.\"");
    assert_eq!(format("No terminator here", true), "No terminator here");
    assert_eq!(format("Wait… “Really?”» and", true), "Wait… “Really?”»");
    assert_eq!(format(" Done. and ", false), "Done. and");
}

#[test]
fn normalizing_caps_line_feed_runs_at_two_and_trims() {
    let mut config = config();
    stage_context(&mut config, json!({"normalize_whitespace": true}));
    let template = &config.context_templates[0];
    assert_eq!(apply_context_formatting(template, "\n a\n\n\n\nb\r\n\n\nc \t", false), "a\n\nb\r\n\nc");
}

#[test]
fn rendering_each_chat_completions_item_does_not_scan_the_whole_prompt() {
    let mut config = chats::config(json!([{"section": "system_prompt"}, {"section": "scenario"}]));
    let mut chat = chat(&mut config, openrouter::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 20_000);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let items = candidates(&chat, &config);
    let started = Instant::now();
    let rendered: usize = (0..items.len()).map(|index| inputs.render_chat_completions_item(&items, index).len()).sum();
    assert!(rendered > 0);
    assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
}
