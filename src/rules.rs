use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

use fancy_regex::{Captures, Regex, RegexBuilder};
use log::warn;

use crate::chat::{self, Chat, Role, State};
use crate::config::{
    Character, Config, Kind, PatternMacros, REGEX_FLAGS, RegexMode, RegexScript, RegexTarget, builtin,
};
use crate::context::Transcript;
use crate::prompt::Macros;
use crate::report::Chain;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Stored { edited: bool },
    Shown,
    Sent,
}

pub(crate) fn build(pattern: &str, flags: &str) -> Result<Regex, Box<fancy_regex::Error>> {
    let pattern = if flags.contains('y') { format!("\\G(?:{pattern})") } else { pattern.to_owned() };
    RegexBuilder::new(&pattern)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .oniguruma_mode(true)
        .build()
        .map_err(Box::new)
}

pub(crate) fn valid_flags(flags: &str) -> bool {
    let repeated = flags.char_indices().any(|(at, flag)| flags[..at].contains(flag));
    flags.chars().all(|flag| REGEX_FLAGS.contains(flag)) && !repeated
}

fn split(text: &str) -> (&str, &str) {
    if let Some(rest) = text.strip_prefix('/')
        && let Some(close) = rest.rfind('/')
        && close > 0
        && valid_flags(&rest[close + 1..])
    {
        return (&rest[..close], &rest[close + 1..]);
    }
    (text, "")
}

fn compile(text: &str) -> Result<(Regex, bool), Box<fancy_regex::Error>> {
    let (pattern, flags) = split(text);
    Ok((build(pattern, flags)?, flags.contains('g')))
}

fn escape(value: &str) -> String {
    fancy_regex::escape(value).replace('/', "\\/")
}

fn pattern(script: &RegexScript, macros: &Macros) -> String {
    match script.macros_in_pattern {
        PatternMacros::None => script.pattern.clone(),
        PatternMacros::Raw => macros.expand(&script.pattern),
        PatternMacros::Escaped => macros.expand_escaping(&script.pattern, escape),
    }
}

pub(crate) fn check_pattern(script: &RegexScript) -> Result<(), String> {
    if script.pattern.is_empty() {
        return Ok(());
    }
    let macros = Macros::new(builtin::DEFAULT_PERSONA, builtin::DEFAULT_CHARACTER, "", std::iter::empty());
    let reason = |error: Box<fancy_regex::Error>| error.to_string().trim_end_matches('.').to_owned();
    compile(&pattern(script, &macros)).map(drop).map_err(reason)
}

pub fn target(role: Role) -> Option<RegexTarget> {
    match role {
        Role::User => Some(RegexTarget::YourMessages),
        Role::Assistant => Some(RegexTarget::Replies),
        Role::System => None,
    }
}

fn group<'t>(captures: &Captures<'t>, template: &str) -> Option<(usize, Option<&'t str>)> {
    let digits = template.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let found = template[..digits].parse().ok().and_then(|index| captures.get(index));
        return Some((digits, found.map(|found| found.as_str())));
    }
    let name = template.strip_prefix('<')?;
    let close = name.find('>').filter(|&close| close > 0)?;
    Some((close + 2, captures.name(&name[..close]).map(|found| found.as_str())))
}

fn replacement(script: &RegexScript, captures: &Captures, (macros, trims): (&Macros, &[String])) -> String {
    let template = &script.replacement;
    let mut out = String::with_capacity(template.len());
    let mut at = 0;
    while let Some(next) = template[at..].find(['$', '{']) {
        let start = at + next;
        out.push_str(&template[at..start]);
        let rest = &template[start..];
        let (taken, value) = match rest.strip_prefix('$').and_then(|rest| group(captures, rest)) {
            Some((taken, value)) => (taken + 1, value),
            None if rest.get(..9).is_some_and(|head| head.eq_ignore_ascii_case("{{match}}")) => {
                (9, captures.get(0).map(|found| found.as_str()))
            }
            None => {
                out.push_str(&rest[..1]);
                at = start + 1;
                continue;
            }
        };
        let mut value = value.unwrap_or_default().to_owned();
        for trim in trims {
            value = value.replace(trim, "");
        }
        out.push_str(&value);
        at = start + taken;
    }
    out.push_str(&template[at..]);
    macros.expand(&out)
}

fn rewrite<'t>(
    script: &RegexScript,
    (regex, global): (&Regex, bool),
    (text, from): (&'t str, usize),
    macros: &Macros,
) -> Cow<'t, str> {
    let trims: Vec<String> =
        script.trim_strings.iter().map(|trim| macros.expand(trim)).filter(|trim| !trim.is_empty()).collect();
    let mut out = String::new();
    let (mut at, mut last) = (0, None);
    while at <= text.len() {
        let captures = match regex.captures_from_pos(text, at) {
            Ok(Some(captures)) => captures,
            Ok(None) => break,
            Err(error) => {
                warn!("Left the text unchanged by regex script {:?}: {}", script.name, Chain(&error));
                return Cow::Borrowed(text);
            }
        };
        let found = captures.get(0).expect("a match holds its whole match");
        at = match text[found.end()..].chars().next() {
            _ if found.start() < found.end() => found.end(),
            Some(next) => found.end() + next.len_utf8(),
            None => text.len() + 1,
        };
        if found.start() >= from {
            out.push_str(&text[last.unwrap_or(0)..found.start()]);
            out.push_str(&replacement(script, &captures, (macros, &trims)));
            last = Some(found.end());
        }
        if !global {
            break;
        }
    }
    match last {
        Some(last) => {
            out.push_str(&text[last..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(text),
    }
}

fn staged(script: &RegexScript, target: RegexTarget, stage: Stage) -> bool {
    let (mode, lore) = (script.mode, target == RegexTarget::LoreContent);
    script.applies_to.contains(&target)
        && match stage {
            Stage::Stored { edited } => mode == RegexMode::Rewrite && !lore && (!edited || script.run_on_edit),
            Stage::Shown => matches!(mode, RegexMode::DisplayOnly | RegexMode::DisplayAndPrompt) && !lore,
            Stage::Sent if lore => mode != RegexMode::DisplayOnly,
            Stage::Sent => {
                target != RegexTarget::Reasoning && matches!(mode, RegexMode::PromptOnly | RegexMode::DisplayAndPrompt)
            }
        }
}

fn within(script: &RegexScript, depth: i64) -> bool {
    script.min_depth.is_none_or(|min| depth >= min) && script.max_depth.is_none_or(|max| depth <= max)
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    scripts: Vec<RegexScript>,
    compiled: RefCell<HashMap<String, Option<(Regex, bool)>>>,
}

impl Rules {
    pub fn new(config: &Config, character: &Character) -> Rules {
        let global = config.regex_scripts.iter().filter(|script| script.global);
        let listed = (character.regex_scripts.iter())
            .filter_map(|name| config.regex_script(name))
            .filter(|script| !script.global);
        let live =
            |script: &&RegexScript| script.enabled && !script.pattern.is_empty() && !script.applies_to.is_empty();
        Rules { scripts: global.chain(listed).filter(live).cloned().collect(), compiled: RefCell::default() }
    }

    pub fn of(state: &State, config: &Config) -> chat::Result<Rules> {
        Ok(Rules::new(config, state.character(config)?))
    }

    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty()
    }

    pub fn apply<'t>(
        &self,
        text: &'t str,
        (target, stage): (RegexTarget, Stage),
        depth: Option<i64>,
        macros: &Macros,
    ) -> Cow<'t, str> {
        self.run((text, 0), (target, stage), depth, macros)
    }

    fn run<'t>(
        &self,
        (text, from): (&'t str, usize),
        (target, stage): (RegexTarget, Stage),
        depth: Option<i64>,
        macros: &Macros,
    ) -> Cow<'t, str> {
        if text.len() == from {
            return Cow::Borrowed(text);
        }
        let mut text = Cow::Borrowed(text);
        let runs = |script: &&RegexScript| staged(script, target, stage) && depth.is_none_or(|at| within(script, at));
        for script in self.scripts.iter().filter(runs) {
            let mut compiled = self.compiled.borrow_mut();
            let regex = compiled.entry(pattern(script, macros)).or_insert_with_key(|pattern| {
                compile(pattern)
                    .inspect_err(|error| warn!("Skipped regex script {:?}: {}", script.name, Chain(&**error)))
                    .ok()
            });
            let Some((regex, global)) = regex else {
                continue;
            };
            if let Cow::Owned(changed) = rewrite(script, (regex, *global), (&text, from), macros) {
                text = Cow::Owned(changed);
            }
        }
        text
    }

    pub(crate) fn stored<'t>(
        &self,
        text: &'t str,
        target: Option<RegexTarget>,
        edited: bool,
        macros: &Macros,
    ) -> Cow<'t, str> {
        match target {
            Some(target) => self.apply(text, (target, Stage::Stored { edited }), None, macros),
            None => Cow::Borrowed(text),
        }
    }

    pub(crate) fn added<'t>(&self, text: &'t str, from: usize, target: RegexTarget, macros: &Macros) -> Cow<'t, str> {
        self.run((text, from), (target, Stage::Stored { edited: false }), None, macros)
    }
}

pub(crate) fn chat_macros(chat: &Chat, config: &Config) -> Macros {
    let transcript = Transcript::new(chat, None, None);
    let speaker = |kind| chat.state.speaker(config, kind);
    Macros::new(&speaker(Kind::Persona), &speaker(Kind::Character), &chat.id, transcript.messages())
}

#[derive(Clone)]
pub struct Shown {
    rules: Rules,
    macros: Macros,
    names: [String; 3],
}

impl PartialEq for Shown {
    fn eq(&self, other: &Shown) -> bool {
        self.rules.scripts == other.rules.scripts && self.names == other.names
    }
}

impl Shown {
    pub(crate) fn new(chat: &Chat, config: &Config) -> chat::Result<Shown> {
        let mut rules = Rules::of(&chat.state, config)?;
        let targets = [RegexTarget::YourMessages, RegexTarget::Replies, RegexTarget::Reasoning];
        rules.scripts.retain(|script| targets.iter().any(|&target| staged(script, target, Stage::Shown)));
        let speaker = |kind| chat.state.speaker(config, kind);
        let names = [speaker(Kind::Persona), speaker(Kind::Character), chat.id.clone()];
        let macros = Macros::new(&names[0], &names[1], &names[2], std::iter::empty());
        Ok(Shown { rules, macros, names })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn horizon(&self) -> Option<usize> {
        let bounds = self.rules.scripts.iter().flat_map(|script| [script.min_depth, script.max_depth]);
        bounds.flatten().map(|bound| usize::try_from(bound).unwrap_or(0)).max()
    }

    pub fn class(&self, depth: usize) -> Vec<bool> {
        let depth = i64::try_from(depth).unwrap_or(i64::MAX);
        self.rules.scripts.iter().map(|script| within(script, depth)).collect()
    }

    pub fn text<'t>(&self, text: &'t str, role: Role, reasoning: bool, depth: usize) -> Cow<'t, str> {
        let target = target(role).map(|target| if reasoning { RegexTarget::Reasoning } else { target });
        match target {
            Some(target) => {
                let depth = i64::try_from(depth).unwrap_or(i64::MAX);
                self.rules.apply(text, (target, Stage::Shown), Some(depth), &self.macros)
            }
            None => Cow::Borrowed(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use strum::VariantArray;

    use super::*;

    fn rules(scripts: &Value, listed: &[&str]) -> Rules {
        let mut config = Config::default();
        for script in scripts.as_array().unwrap() {
            let mut values = script.as_object().unwrap().clone();
            let name = values.shift_remove("name").unwrap();
            config.create_item(Kind::RegexScript, None, name.as_str().unwrap(), &values).unwrap();
        }
        let listed = json!({"regex_scripts": listed});
        config.update_item(Kind::Character, "Assistant", listed.as_object().unwrap()).unwrap();
        Rules::new(&config, &config.characters[0])
    }

    fn macros(persona: &str) -> Macros {
        Macros::new(persona, "Nyx", "chat", std::iter::empty())
    }

    fn reply(rules: &Rules, text: &str) -> String {
        rules.apply(text, (RegexTarget::Replies, Stage::Stored { edited: false }), None, &macros("Ada")).into_owned()
    }

    #[test]
    fn a_pattern_reads_as_sillytavern_reads_it_and_the_replacement_fills_groups_trims_them_and_expands_last() {
        for (pattern, replacement, text, rewritten) in [
            ("/a/b/g", "x", "a/b a/b", "x x"),
            ("/a/b/", "x", "a/b a/b", "x a/b"),
            ("/o/x", "0", "/o/x /o/x", "0 /o/x"),
            ("/o/gg", "0", "/o/gg", "0"),
            ("Bob", "Al", "Bob and Bob", "Al and Bob"),
            ("/b*/g", "-", "abc", "-a--c-"),
            ("/a/gy", "X", "aaba", "XXba"),
            (r"/\<b\>/g", "*", "<b>bold</b>", "*bold</b>"),
            (r"/\bcat\b/gi", "dog", "Cat catalog cat", "dog catalog dog"),
            (
                r"/(\w+) (?<last>\w+)/",
                "{{MATCH}}|$1|$<last>|$3|$<none>|$x|{{user}}",
                "Ada Lovelace",
                "Ada Lovelace|Ada|Lovelace|||$x|Ada",
            ),
        ] {
            let script = json!([{"name": "R", "global": true, "pattern": pattern, "replacement": replacement, "applies_to": ["replies"]}]);
            assert_eq!(reply(&rules(&script, &[]), text), rewritten, "{pattern}");
        }
        let trimmed = json!([{"name": "R", "global": true, "pattern": "/(.+)/", "replacement": "[$1]",
                              "trim_strings": ["{{char}}", "!"], "applies_to": ["replies"]}]);
        assert_eq!(reply(&rules(&trimmed, &[]), "Nyx says hi!"), "[ says hi]");
    }

    #[test]
    fn a_continue_rewrites_only_matches_starting_in_the_added_text_as_found_over_the_whole_message() {
        for (pattern, (text, from), rewritten) in [
            ("/aa/g", ("aaaaa", 1), "aaXa"),
            ("/a/gy", ("baa", 1), "baa"),
            (r"/\*/", ("waves* hi *smiles*", 9), "waves* hi *smiles*"),
        ] {
            let script = json!([{"name": "R", "global": true, "pattern": pattern, "replacement": "X", "applies_to": ["replies"]}]);
            let added = rules(&script, &[]).added(text, from, RegexTarget::Replies, &macros("Ada")).into_owned();
            assert_eq!(added, rewritten, "{pattern}");
        }
    }

    #[test]
    fn macros_in_a_pattern_expand_raw_or_escaped_to_match_literally() {
        for (macros_in_pattern, rewritten) in
            [("none", "_ AxB A.B"), ("raw", "{{user}} _ _"), ("escaped", "{{user}} AxB _")]
        {
            let script = json!([{"name": "R", "global": true, "pattern": "/{{user}}/g", "replacement": "_",
                                 "macros_in_pattern": macros_in_pattern, "applies_to": ["replies"]}]);
            let stage = (RegexTarget::Replies, Stage::Stored { edited: false });
            let applied = rules(&script, &[]).apply("{{user}} AxB A.B", stage, None, &macros("A.B"));
            assert_eq!(applied, rewritten, "{macros_in_pattern}");
        }
    }

    #[test]
    fn global_rules_run_first_in_name_order_then_the_character_s_in_its_order_each_once() {
        let rule = |name: &str, global: bool| json!({"name": name, "global": global, "pattern": "/$/", "replacement": name, "applies_to": ["replies"]});
        let disabled = json!({"name": "D", "global": true, "enabled": false, "pattern": "/$/", "replacement": "D",
                              "applies_to": ["replies"]});
        let scripts = json!([rule("C", true), rule("Z", false), rule("A", true), rule("B", false), disabled]);
        let rules = rules(&scripts, &["Z", "B", "A"]);
        assert_eq!((reply(&rules, "x"), reply(&rules, "")), ("xACZB".to_owned(), String::new()), "empty text is left");
    }

    #[test]
    fn each_mode_runs_at_its_stages_on_the_targets_it_applies_to() {
        let stages = [Stage::Stored { edited: false }, Stage::Stored { edited: true }, Stage::Shown, Stage::Sent];
        let runs = |mode: RegexMode, run_on_edit: bool| -> Vec<String> {
            let script =
                RegexScript { mode, run_on_edit, applies_to: RegexTarget::VARIANTS.to_vec(), ..RegexScript::default() };
            (stages.iter().flat_map(|&stage| RegexTarget::VARIANTS.iter().map(move |&target| (stage, target))))
                .filter(|&(stage, target)| staged(&script, target, stage))
                .map(|(stage, target)| format!("{stage:?} {target:?}"))
                .collect()
        };
        let stored = [
            "Stored { edited: false } YourMessages",
            "Stored { edited: false } Replies",
            "Stored { edited: false } Reasoning",
        ];
        let edited = [
            "Stored { edited: true } YourMessages",
            "Stored { edited: true } Replies",
            "Stored { edited: true } Reasoning",
        ];
        let shown = ["Shown YourMessages", "Shown Replies", "Shown Reasoning"];
        let sent = ["Sent YourMessages", "Sent Replies", "Sent LoreContent"];
        assert_eq!(runs(RegexMode::Rewrite, false), [&stored[..], &["Sent LoreContent"]].concat());
        assert_eq!(runs(RegexMode::Rewrite, true), [&stored[..], &edited, &["Sent LoreContent"]].concat());
        assert_eq!(runs(RegexMode::DisplayOnly, true), shown);
        assert_eq!(runs(RegexMode::PromptOnly, true), sent);
        assert_eq!(runs(RegexMode::DisplayAndPrompt, true), [&shown[..], &sent].concat());
        let bounded = RegexScript { min_depth: Some(1), max_depth: Some(3), ..RegexScript::default() };
        let admitted: Vec<bool> = (-1..5).map(|depth| within(&bounded, depth)).collect();
        assert_eq!(admitted, [false, false, true, true, true, false]);
    }
}
