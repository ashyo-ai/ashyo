use ashyo::config::{
    Config, ImportedItem, IncludeNames, InstructTemplate, Kind, StopSequence, SystemPrompt, TextCompletionsSamplers,
};
use serde_json::json;

use crate::card::strings;
use crate::item_file::refusal;
use crate::world_info::import;

fn imported(kind: Kind, name: &str, notice: &str) -> ImportedItem {
    ImportedItem { kind, name: name.to_owned(), notice: Some(notice.to_owned()) }
}

fn instruct<'a>(config: &'a Config, name: &str) -> &'a InstructTemplate {
    config.instruct_templates.iter().find(|template| template.name == name).unwrap()
}

fn system_prompt<'a>(config: &'a Config, name: &str) -> &'a SystemPrompt {
    config.system_prompts.iter().find(|prompt| prompt.name == name).unwrap()
}

fn samplers<'a>(config: &'a Config, name: &str) -> &'a TextCompletionsSamplers {
    &config.sampler_presets.text_completions.iter().find(|preset| preset.name == name).unwrap().samplers
}

#[test]
fn an_instruct_template_maps_its_sequences_and_names_what_it_leaves_out() {
    let mut file = json!({
        "name": "ChatML-Names", "input_sequence": "<|im_start|>{{name}}", "input_suffix": "<|im_end|>\n",
        "output_sequence": "<|im_start|>{{name}}", "output_suffix": "<|eot|>\n", "system_sequence": "<|system|>",
        "system_suffix": "<|sys_end|>\n", "last_output_sequence": "<|last|>", "story_string_prefix": "<|story|>{{user}}",
        "story_string_suffix": "<|story_end|>", "stop_sequence": "<|im_end|>", "wrap": true,
        "sequences_as_stop_strings": false, "names_behavior": "always", "system_same_as_user": true,
        "user_alignment_message": "Go on, {{char}}.", "first_output_sequence": "", "first_input_sequence": "<|first|>",
        "last_system_sequence": "<|system|>", "macro": true, "skip_examples": false, "activation_regex": "",
        "derived": true
    });
    let mut config = Config::default();
    let notice = "Imported instruct template \"ChatML-Names\"; left out: first user prefix, last system prefix; \
                  its sequences hold SillyTavern macros Ashyo doesn't expand: {{name}}, {{user}}, {{char}}.";
    assert_eq!(import(&mut config, "file", &file), imported(Kind::InstructTemplate, "ChatML-Names", notice));
    let expected = InstructTemplate {
        name: "ChatML-Names".to_owned(),
        sequences_as_stop_strings: false,
        wrap_sequences_with_newlines: true,
        include_names: IncludeNames::Always,
        system_uses_user_format: true,
        user_prefix: "<|im_start|>{{name}}".to_owned(),
        user_suffix: "<|im_end|>\n".to_owned(),
        user_filler_message: "Go on, {{char}}.".to_owned(),
        assistant_prefix: "<|im_start|>{{name}}".to_owned(),
        assistant_suffix: "<|eot|>\n".to_owned(),
        turn_end_assistant_prefix: "<|last|>".to_owned(),
        system_prefix: "<|system|>".to_owned(),
        system_suffix: "<|sys_end|>\n".to_owned(),
        story_string_prefix: "<|story|>{{user}}".to_owned(),
        story_string_suffix: "<|story_end|>".to_owned(),
        stop_sequence: Some(StopSequence::Text("<|im_end|>".to_owned())),
        ..InstructTemplate::default()
    };
    assert_eq!(instruct(&config, "ChatML-Names"), &expected);
    file["macro"] = json!(false);
    let notice = "Imported instruct template \"ChatML-Names\"; left out: first user prefix, last system prefix; \
                  its sequences hold SillyTavern macros Ashyo doesn't expand: {{user}}, {{char}}.";
    let off = import(&mut Config::default(), "file", &file).notice;
    assert_eq!(off.as_deref(), Some(notice), "the switch off, only the fields SillyTavern always expands");
}

#[test]
fn an_older_instruct_template_is_migrated_as_sillytavern_does_and_brings_its_system_prompt() {
    let (always, force, never) = (IncludeNames::Always, IncludeNames::PastParticipants, IncludeNames::Never);
    let cases = [
        (json!({"separator_sequence": "\n\n", "names": true, "system_prompt": "Be brief."}), "\n\n", always),
        (json!({"separator_sequence": null, "names": false, "names_force_groups": true}), "", force),
        (json!({"names": false, "names_force_groups": false, "system_prompt": ""}), "</s>", never),
        (json!({"names_behavior": "sometimes"}), "</s>", force),
    ];
    let notices = [
        "Imported instruct template \"Old\" and system prompt \"Old\".",
        "Imported instruct template \"Old\".",
        "Imported instruct template \"Old\".",
        "Imported instruct template \"Old\"; left out: include names.",
    ];
    for ((extra, suffix, names), notice) in cases.into_iter().zip(notices) {
        let mut file = json!({"name": "Old", "input_sequence": "U:", "output_sequence": "A:", "output_suffix": "</s>"});
        file.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut config = Config::default();
        assert_eq!(import(&mut config, "file", &file), imported(Kind::InstructTemplate, "Old", notice));
        let template = instruct(&config, "Old");
        assert_eq!((template.assistant_suffix.as_str(), template.include_names), (suffix, names), "{file}");
        let prompt = config.system_prompts.iter().find(|prompt| prompt.name == "Old");
        assert_eq!(
            prompt.map(|prompt| prompt.content.as_str()),
            file["system_prompt"].as_str().filter(|text| !text.is_empty())
        );
    }
}

#[test]
fn a_text_completion_preset_is_named_after_its_file_and_maps_its_samplers() {
    let preset = json!({
        "temp": 0.7, "temperature_last": false, "top_p": 0.9, "top_k": 40, "top_a": 0.2, "tfs": 0.95,
        "epsilon_cutoff": 0, "typical_p": 0.8, "typical": 0.5, "min_p": 5, "rep_pen": 1.15, "rep_pen_range": 2048.0,
        "rep_pen_slope": 0.7, "freq_pen": 0, "presence_pen": 0.3, "num_beams": 1, "do_sample": false,
        "dynatemp": false, "min_temp": 0.5, "max_temp": 1.5, "dynatemp_exponent": 1.2, "smoothing_factor": 0.25,
        "smoothing_curve": 1.5, "dry_multiplier": 0.8, "dry_base": 1.5, "dry_allowed_length": 3,
        "dry_penalty_last_n": 512, "dry_sequence_breakers": "[\"\\n\", \"*\"]", "xtc_threshold": 0.15,
        "xtc_probability": 0.5, "nsigma": 1.5, "mirostat_mode": 2, "mirostat": 1, "mirostat_tau": 4,
        "mirostat_eta": 0.2, "adaptive_target": 0.5, "adaptive_decay": 0.8, "ban_eos_token": false,
        "use_default_badwordsids": true, "ignore_eos_token": true, "grammar_string": "root ::= \"x\"",
        "grammar": "root ::= \"y\"", "sampler_order": [5, 6, 0, 1, 2, 3, 4],
        "banned_tokens": "\"Hello\"\n[1, 2]\nworld\n\nworld",
        "logit_bias": [{"text": "[5, 6]", "value": -2}, {"text": "cat", "value": 3}, {"text": " ", "value": 1}],
        "negative_prompt": "Be dull.", "json_schema": null, "genamt": 300, "max_length": 8192, "rep_pen_size": 3
    });
    let mut config = Config::default();
    let notice = "Imported text-completions sampler preset \"Universal-Light\"; left out: min P, banned token IDs, \
                  logit bias written as text, temperature last, negative prompt.";
    assert_eq!(
        import(&mut config, "Universal-Light", &preset),
        imported(Kind::TextCompletions, "Universal-Light", notice)
    );
    let expected = TextCompletionsSamplers {
        max_tokens: 300,
        temperature: 0.7,
        top_p: 0.9,
        top_k: 40,
        top_a: 0.2,
        typical_p: 0.8,
        tfs: 0.95,
        top_n_sigma: 1.5,
        xtc_threshold: 0.15,
        xtc_probability: 0.5,
        dry_multiplier: 0.8,
        dry_base: 1.5,
        dry_allowed_length: 3,
        dry_penalty_last_n: 512,
        dry_sequence_breakers: strings(&["\n", "*"]),
        banned_tokens: strings(&["Hello", "world"]),
        logit_bias: Some([("5".to_owned(), -2.0), ("6".to_owned(), -2.0)].into()),
        mirostat_mode: 2,
        mirostat_tau: 4.0,
        mirostat_eta: 0.2,
        repetition_penalty: 1.15,
        repetition_penalty_range: 2048,
        repetition_penalty_slope: 0.7,
        presence_penalty: 0.3,
        smoothing_factor: 0.25,
        smoothing_curve: 1.5,
        adaptive_target: 0.5,
        adaptive_decay: 0.8,
        dynamic_temperature_exponent: 1.2,
        ignore_eos_token: true,
        grammar_string: "root ::= \"x\"".to_owned(),
        sampler_order: vec![5, 6, 0, 1, 2, 3, 4],
        ..TextCompletionsSamplers::default()
    };
    assert_eq!(samplers(&config, "Universal-Light"), &expected);
    let kobold = json!({"temp": 0.9, "rep_pen": 1.1, "top_p": 0.92, "top_k": 0, "typical": 0.7, "mirostat": 2,
                        "use_default_badwordsids": true, "grammar": "root ::= \"y\"", "json_schema": {}});
    let notice = "Imported text-completions sampler preset \"Kobold\".";
    assert_eq!(import(&mut config, "Kobold", &kobold).notice.as_deref(), Some(notice));
    let read = samplers(&config, "Kobold");
    let mapped = (read.typical_p, read.mirostat_mode, read.ban_eos_token, read.grammar_string.as_str());
    assert_eq!(mapped, (0.7, 2, true, "root ::= \"y\""), "KoboldAI's spellings");
    let dynamic = json!({"temp": 3, "top_k": 0, "top_p": 1, "rep_pen": 1, "dynatemp": true, "min_temp": 0.5,
                         "max_temp": 1.5, "dry_sequence_breakers": "a,b", "json_schema": {},
                         "json_schema_allow_empty": true});
    let notice = "Imported text-completions sampler preset \"Dynamic\"; left out: JSON schema.";
    assert_eq!(import(&mut config, "Dynamic", &dynamic).notice.as_deref(), Some(notice), "an empty schema it sends");
    let read = samplers(&config, "Dynamic");
    let dynamic = (read.temperature, read.dynamic_temperature_range, read.dry_sequence_breakers.clone());
    assert_eq!(dynamic, (1.0, 0.5, strings(&["a", "b"])), "the midpoint, half the spread, and comma-separated text");
}

#[test]
fn a_master_file_imports_its_sections_and_names_what_it_skips() {
    let file = json!({
        "instruct": {"name": "Gemma", "input_sequence": "<start_of_turn>user", "output_sequence": "<start_of_turn>model"},
        "context": {"name": "Gemma", "story_string": "{{system}}"},
        "sysprompt": {"name": "Actor", "content": "You are {{char}}.", "post_history": "Stay in character."},
        "preset": {"name": "Warm", "temp": 1.25, "top_k": 0, "top_p": 1, "rep_pen": 1},
        "reasoning": {"name": "DeepSeek", "prefix": "<think>\n", "suffix": "\n</think>", "separator": "\n\n"},
        "srw": {"value": "Sure,", "show": true}
    });
    let mut config = Config::default();
    let notice = "Imported instruct template \"Gemma\", system prompt \"Actor\" and text-completions sampler preset \
                  \"Warm\"; skipped the context template; left out: reasoning separator, post-history instructions, \
                  Start Reply With.";
    assert_eq!(import(&mut config, "Bundle", &file), imported(Kind::InstructTemplate, "Gemma", notice));
    let gemma = instruct(&config, "Gemma");
    assert_eq!((gemma.reasoning_prefix.as_str(), gemma.reasoning_suffix.as_str()), ("<think>\n", "\n</think>"));
    assert_eq!(system_prompt(&config, "Actor").content, "You are {{char}}.");
    assert_eq!(samplers(&config, "Warm").temperature, 1.25);
    let file = json!({
        "sysprompt": {"name": "Actor", "content": "Hi."},
        "preset": {"temp": 1, "top_k": 0, "top_p": 1, "rep_pen": 1},
        "reasoning": {"name": "DeepSeek", "prefix": "<think>", "suffix": "</think>", "separator": "\n"},
        "srw": {"value": "", "show": false}
    });
    let notice = "Imported system prompt \"Actor (2)\" and text-completions sampler preset \"Bundle\"; \
                  skipped the reasoning template.";
    assert_eq!(import(&mut config, "Bundle", &file), imported(Kind::SystemPrompt, "Actor (2)", notice));
}

#[test]
fn a_file_is_told_apart_by_sillytavern_s_own_keys_and_refused_when_ashyo_has_no_kind_for_it() {
    let mut config = Config::default();
    let file = json!({"name": "Actor", "content": "Hi.", "post_history": ""});
    let notice = "Imported system prompt \"Actor\".";
    assert_eq!(import(&mut config, "file", &file), imported(Kind::SystemPrompt, "Actor", notice));
    assert_eq!(
        refusal(json!({"name": "Default", "story_string": "{{system}}"})),
        "SillyTavern context templates can't be imported: Ashyo's context template is a list of rows."
    );
    assert_eq!(
        refusal(json!({"name": "DeepSeek", "prefix": "<think>", "suffix": "</think>", "separator": "\n"})),
        "A SillyTavern reasoning template has no Ashyo kind; its prefix and suffix import with an instruct template \
         in a master file."
    );
    for file in [json!({"prompts": []}), json!({"chat_completion_source": "openai", "temperature": 1})] {
        assert_eq!(refusal(file), "SillyTavern Chat Completion presets can't be imported.");
    }
    let nothing = [
        json!({"context": {"name": "Default", "story_string": ""}, "srw": {"value": "Sure", "show": true}}),
        json!({"instruct": {"name": "Half", "input_sequence": "U:"}}),
        json!({"reasoning": {"name": "DeepSeek", "prefix": "", "suffix": "", "separator": ""}}),
    ];
    for file in nothing {
        assert_eq!(refusal(file), "This SillyTavern file holds nothing Ashyo imports.");
    }
}
