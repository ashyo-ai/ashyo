use serde_json::{Map, Value};

use super::card::field;
use super::lore::repoint;
use super::world_info::number;
use super::{Config, PatternMacros, RegexMode, RegexScript, RegexTarget};
use crate::text::trim_whitespace;

pub const REGEX_SCRIPTS: &str = "regex_scripts";

const PLACEMENTS: [(f64, RegexTarget); 4] = [
    (1.0, RegexTarget::YourMessages),
    (2.0, RegexTarget::Replies),
    (5.0, RegexTarget::LoreContent),
    (6.0, RegexTarget::Reasoning),
];

fn card_script(script: &Map<String, Value>, name: String) -> RegexScript {
    let flag = |key| script.get(key).and_then(Value::as_bool).unwrap_or(false);
    let listed = |key| script.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let placed = |at| listed("placement").iter().any(|placement| placement.as_f64() == Some(at));
    let mode = match (flag("markdownOnly"), flag("promptOnly")) {
        (true, true) => RegexMode::DisplayAndPrompt,
        (true, false) => RegexMode::DisplayOnly,
        (false, true) => RegexMode::PromptOnly,
        (false, false) => RegexMode::Rewrite,
    };
    let macros_in_pattern = match script.get("substituteRegex") {
        Some(Value::Bool(true)) => PatternMacros::Raw,
        value => match number(value) {
            Some(1) => PatternMacros::Raw,
            Some(2) => PatternMacros::Escaped,
            _ => PatternMacros::None,
        },
    };
    let bound = |key| number(script.get(key)).filter(|depth| *depth >= 0);
    RegexScript {
        name,
        enabled: !flag("disabled"),
        global: false,
        pattern: script.get("findRegex").and_then(Value::as_str).unwrap_or_default().to_owned(),
        replacement: field(script, "replaceString"),
        trim_strings: listed("trimStrings").iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        applies_to: PLACEMENTS.into_iter().filter(|&(at, _)| placed(at)).map(|(_, target)| target).collect(),
        mode,
        min_depth: bound("minDepth"),
        max_depth: bound("maxDepth"),
        run_on_edit: flag("runOnEdit"),
        macros_in_pattern,
    }
}

pub(super) fn card_scripts(content: &Map<String, Value>, character: &str) -> Vec<RegexScript> {
    let extensions = content.get("extensions").and_then(Value::as_object);
    let listed = extensions.and_then(|extensions| extensions.get(REGEX_SCRIPTS)).and_then(Value::as_array);
    let mut unnamed = 0;
    (listed.into_iter().flatten().filter_map(Value::as_object))
        .map(|script| {
            let name = match trim_whitespace(&field(script, "scriptName")) {
                "" => {
                    unnamed += 1;
                    format!("{character} regex {unnamed}")
                }
                name => name.to_owned(),
            };
            card_script(script, name)
        })
        .collect()
}

impl Config {
    pub fn regex_script(&self, name: &str) -> Option<&RegexScript> {
        self.regex_scripts.iter().find(|script| script.name == name)
    }

    pub(super) fn repoint_regex_script(&mut self, name: &str, to: Option<&str>) {
        for character in &mut self.characters {
            repoint(&mut character.regex_scripts, name, to);
        }
    }
}
