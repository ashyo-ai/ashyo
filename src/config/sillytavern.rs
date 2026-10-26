use serde_json::{Map, Value};

use super::item::with_items;
use super::item_file::{ROOT, import};
use super::node::{Node, decode_field};
use super::value::normalize;
use super::{Config, Error, ImportedItem, InstructTemplate, Kind, Result, SystemPrompt, TextCompletionsPreset};
use crate::text::series;

type Fields = [(&'static str, &'static [&'static str])];

const INSTRUCT: &[&str] = &["name", "input_sequence", "output_sequence"];

const CONTEXT: &[&str] = &["name", "story_string"];

const SYSTEM_PROMPT: &[&str] = &["name", "content"];

const SAMPLERS: &[&str] = &["temp", "top_k", "top_p", "rep_pen"];

const REASONING: &[&str] = &["name", "prefix", "suffix", "separator"];

const CHAT_COMPLETION: [&str; 2] = ["prompts", "chat_completion_source"];

const SECTIONS: [&str; 6] = ["instruct", "context", "sysprompt", "preset", "reasoning", "srw"];

const INSTRUCT_FIELDS: &Fields = &[
    ("user_prefix", &["input_sequence"]),
    ("user_suffix", &["input_suffix"]),
    ("assistant_prefix", &["output_sequence"]),
    ("assistant_suffix", &["output_suffix"]),
    ("system_prefix", &["system_sequence"]),
    ("system_suffix", &["system_suffix"]),
    ("turn_end_assistant_prefix", &["last_output_sequence"]),
    ("story_string_prefix", &["story_string_prefix"]),
    ("story_string_suffix", &["story_string_suffix"]),
    ("stop_sequence", &["stop_sequence"]),
    ("wrap_sequences_with_newlines", &["wrap"]),
    ("sequences_as_stop_strings", &["sequences_as_stop_strings"]),
    ("system_uses_user_format", &["system_same_as_user"]),
    ("user_filler_message", &["user_alignment_message"]),
];

const REASONING_FIELDS: &Fields = &[("reasoning_prefix", &["prefix"]), ("reasoning_suffix", &["suffix"])];

const SYSTEM_PROMPT_FIELDS: &Fields = &[("content", &["content"])];

const SAMPLER_FIELDS: &Fields = &[
    ("max_tokens", &["genamt"]),
    ("min_p", &["min_p"]),
    ("top_p", &["top_p"]),
    ("top_k", &["top_k"]),
    ("top_a", &["top_a"]),
    ("typical_p", &["typical_p", "typical"]),
    ("tfs", &["tfs"]),
    ("top_n_sigma", &["nsigma"]),
    ("xtc_threshold", &["xtc_threshold"]),
    ("xtc_probability", &["xtc_probability"]),
    ("dry_multiplier", &["dry_multiplier"]),
    ("dry_base", &["dry_base"]),
    ("dry_allowed_length", &["dry_allowed_length"]),
    ("dry_penalty_last_n", &["dry_penalty_last_n"]),
    ("mirostat_mode", &["mirostat_mode", "mirostat"]),
    ("mirostat_tau", &["mirostat_tau"]),
    ("mirostat_eta", &["mirostat_eta"]),
    ("repetition_penalty", &["rep_pen"]),
    ("repetition_penalty_range", &["rep_pen_range"]),
    ("repetition_penalty_slope", &["rep_pen_slope"]),
    ("presence_penalty", &["presence_pen"]),
    ("smoothing_factor", &["smoothing_factor"]),
    ("smoothing_curve", &["smoothing_curve"]),
    ("adaptive_target", &["adaptive_target"]),
    ("adaptive_decay", &["adaptive_decay"]),
    ("dynamic_temperature_exponent", &["dynatemp_exponent"]),
    ("ban_eos_token", &["ban_eos_token", "use_default_badwordsids"]),
    ("ignore_eos_token", &["ignore_eos_token"]),
    ("grammar_string", &["grammar_string", "grammar"]),
];

const DYNAMIC_TEMPERATURE: [(&str, f64); 2] = [("min_temp", 0.0), ("max_temp", 2.0)];

type File = Map<String, Value>;

fn holds(file: &File, keys: &[&str]) -> bool {
    keys.iter().all(|key| file.contains_key(*key))
}

pub(super) fn is_sillytavern(file: &File) -> bool {
    [INSTRUCT, CONTEXT, SYSTEM_PROMPT, SAMPLERS, REASONING].into_iter().any(|keys| holds(file, keys))
        || CHAT_COMPLETION.iter().any(|key| file.contains_key(*key))
        || SECTIONS.iter().any(|key| file.get(*key).is_some_and(Value::is_object))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(switch) => *switch,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn migrated(template: &File) -> File {
    let mut template = template.clone();
    if let Some(separator) = template.get("separator_sequence") {
        let suffix = if truthy(separator) { separator.clone() } else { Value::from("") };
        template.insert("output_suffix".to_owned(), suffix);
    }
    if let Some(names) = template.get("names") {
        let forced = template.get("names_force_groups").is_some_and(truthy);
        let behavior = if truthy(names) {
            "always"
        } else if forced {
            "force"
        } else {
            "none"
        };
        template.insert("names_behavior".to_owned(), Value::from(behavior));
    }
    template
}

fn include_names(behavior: &Value) -> Value {
    match behavior.as_str() {
        Some("always") => Value::from("always"),
        Some("force") => Value::from("past_participants"),
        Some("none") => Value::from("never"),
        _ => Value::Null,
    }
}

fn breakers(value: &Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| text.split(',').collect()),
        other => other.clone(),
    }
}

#[derive(Default)]
struct Notice {
    imported: Vec<(Kind, String)>,
    skipped: Vec<String>,
}

impl Notice {
    fn text(&self) -> String {
        let items: Vec<String> = self.imported.iter().map(|(kind, name)| format!("{kind} \"{name}\"")).collect();
        let mut clauses = vec![format!("Imported {}", series(&items))];
        if !self.skipped.is_empty() {
            clauses.push(format!("skipped {}", series(&self.skipped)));
        }
        clauses.join("; ") + "."
    }
}

struct Draft {
    decode: fn(&str, &Value, &str) -> Option<Result<Value>>,
    values: File,
}

impl Draft {
    fn new<T: Node>(name: Value) -> Self {
        Draft { decode: decode_field::<T>, values: File::from_iter([("name".to_owned(), name)]) }
    }

    fn set(&mut self, key: &str, value: Value) {
        if let Some(Ok(value)) = (self.decode)(key, &normalize(value), ROOT) {
            self.values.insert(key.to_owned(), value);
        }
    }

    fn copy(&mut self, section: &File, fields: &Fields) {
        for &(key, spellings) in fields {
            if let Some(value) = spellings.iter().find_map(|spelling| section.get(*spelling)) {
                self.set(key, value.clone());
            }
        }
    }

    fn temperature(&mut self, preset: &File) {
        let (temperature, range) = if preset.get("dynatemp").and_then(Value::as_bool) == Some(true) {
            let [low, high] =
                DYNAMIC_TEMPERATURE.map(|(key, unset)| preset.get(key).map_or(Some(unset), Value::as_f64));
            match low.zip(high) {
                Some((low, high)) => (Some(Value::from(low.midpoint(high))), Value::from((high - low) / 2.0)),
                None => (Some(Value::Null), Value::Null),
            }
        } else {
            (preset.get("temp").cloned(), Value::from(0))
        };
        if let Some(temperature) = temperature {
            self.set("temperature", temperature);
        }
        self.set("dynamic_temperature_range", range);
    }

    fn banned_tokens(&mut self, preset: &File) {
        let Some(bans) = preset.get("banned_tokens") else { return };
        let Value::String(text) = bans else { return self.set("banned_tokens", bans.clone()) };
        let mut kept: Vec<&str> = Vec::new();
        for line in text.split('\n') {
            if line.starts_with('[') && line.ends_with(']') {
                continue;
            }
            let ban = line.strip_prefix('"').and_then(|ban| ban.strip_suffix('"')).unwrap_or(line);
            if !ban.is_empty() && !kept.contains(&ban) {
                kept.push(ban);
            }
        }
        self.set("banned_tokens", Value::from(kept));
    }

    fn logit_bias(&mut self, preset: &File) {
        let Some(Value::Array(entries)) = preset.get("logit_bias") else { return };
        let mut biases = File::new();
        for entry in entries {
            let text = entry.get("text").and_then(Value::as_str).map_or("", str::trim);
            if text.is_empty() {
                continue;
            }
            let Ok(ids) = serde_json::from_str::<Vec<i64>>(text) else { continue };
            let bias = entry.get("value").cloned().unwrap_or_default();
            for id in ids {
                biases.insert(id.to_string(), bias.clone());
            }
        }
        if !biases.is_empty() {
            self.set("logit_bias", Value::Object(biases));
        }
    }
}

#[derive(Default)]
struct Sections<'a> {
    instruct: Option<&'a File>,
    context: bool,
    system_prompt: Option<&'a File>,
    samplers: Option<(&'a File, &'a str)>,
    reasoning: Option<&'a File>,
}

impl<'a> Sections<'a> {
    fn read(file: &'a File, stem: &'a str) -> Result<Self> {
        let only = Sections::default();
        Ok(if holds(file, INSTRUCT) {
            Sections { instruct: Some(file), ..only }
        } else if holds(file, CONTEXT) {
            return Err(Error::SillyTavernContextTemplate);
        } else if holds(file, SYSTEM_PROMPT) {
            Sections { system_prompt: Some(file), ..only }
        } else if holds(file, SAMPLERS) {
            Sections { samplers: Some((file, stem)), ..only }
        } else if holds(file, REASONING) {
            return Err(Error::SillyTavernReasoningTemplate);
        } else if CHAT_COMPLETION.iter().any(|key| file.contains_key(*key)) {
            return Err(Error::SillyTavernChatCompletionPreset);
        } else {
            let section = move |key: &str, keys: &[&str]| {
                file.get(key).and_then(Value::as_object).filter(|section| holds(section, keys))
            };
            let named = |preset: &'a File| (preset, preset.get("name").and_then(Value::as_str).unwrap_or(stem));
            Sections {
                instruct: section("instruct", INSTRUCT),
                context: section("context", CONTEXT).is_some(),
                system_prompt: section("sysprompt", SYSTEM_PROMPT),
                samplers: section("preset", SAMPLERS).map(named),
                reasoning: section("reasoning", REASONING),
            }
        })
    }
}

fn instruct(template: &File, reasoning: Option<&File>) -> File {
    let mut draft = Draft::new::<InstructTemplate>(template["name"].clone());
    draft.copy(template, INSTRUCT_FIELDS);
    if let Some(behavior) = template.get("names_behavior") {
        draft.set("include_names", include_names(behavior));
    }
    if let Some(reasoning) = reasoning {
        draft.copy(reasoning, REASONING_FIELDS);
    }
    draft.values
}

fn system_prompt(prompt: &File) -> File {
    let mut draft = Draft::new::<SystemPrompt>(prompt["name"].clone());
    draft.copy(prompt, SYSTEM_PROMPT_FIELDS);
    draft.values
}

fn samplers(preset: &File, name: &str) -> File {
    let mut draft = Draft::new::<TextCompletionsPreset>(Value::from(name));
    draft.copy(preset, SAMPLER_FIELDS);
    draft.temperature(preset);
    if let Some(breakers) = preset.get("dry_sequence_breakers").map(breakers) {
        draft.set("dry_sequence_breakers", breakers);
    }
    draft.banned_tokens(preset);
    draft.logit_bias(preset);
    draft.values
}

impl Config {
    fn add(&mut self, kind: Kind, values: File, notice: &mut Notice) -> Result<()> {
        let name = with_items!(self, kind, &mut items => import(items, values))?;
        notice.imported.push((kind, name));
        Ok(())
    }

    pub(super) fn import_sillytavern(&mut self, stem: &str, file: &File) -> Result<ImportedItem> {
        let sections = Sections::read(file, stem)?;
        let mut notice = Notice::default();
        if let Some(template) = sections.instruct.map(migrated) {
            let values = instruct(&template, sections.reasoning);
            self.add(Kind::InstructTemplate, values, &mut notice)?;
            if let Some(Value::String(prompt)) = template.get("system_prompt")
                && !prompt.is_empty()
            {
                let content = Value::from(prompt.as_str());
                let values =
                    File::from_iter([("name".to_owned(), template["name"].clone()), ("content".to_owned(), content)]);
                self.add(Kind::SystemPrompt, values, &mut notice)?;
            }
        }
        if sections.context {
            notice.skipped.push("the context template".to_owned());
        }
        if let Some(prompt) = sections.system_prompt {
            let values = system_prompt(prompt);
            self.add(Kind::SystemPrompt, values, &mut notice)?;
        }
        if let Some((preset, name)) = sections.samplers {
            let values = samplers(preset, name);
            self.add(Kind::TextCompletions, values, &mut notice)?;
        }
        if sections.reasoning.is_some() && sections.instruct.is_none() {
            notice.skipped.push("the reasoning template".to_owned());
        }
        let Some((kind, name)) = notice.imported.first().cloned() else {
            return Err(Error::SillyTavernNothingImportable);
        };
        Ok(ImportedItem { kind, name, notice: Some(notice.text()) })
    }
}
