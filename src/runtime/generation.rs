use std::sync::Arc;

use crate::chat::{Chat, Message, ModelReply, Result, Timestamp, token_count};
use crate::config::{Config, Kind, Protocol};
use crate::context::{Estimate, Method, Snapshot};
use crate::transport::Delta;

#[derive(Debug, Default)]
struct ReasoningParser {
    in_reasoning: bool,
    partial_delimiter: String,
    delimiters: Option<(String, String)>,
}

fn partial_delimiter_length(buffer: &str, delimiter: &str) -> usize {
    let most = buffer.len().min(delimiter.len().saturating_sub(1));
    (1..=most)
        .rev()
        .find(|&n| delimiter.is_char_boundary(n) && buffer.as_bytes().ends_with(&delimiter.as_bytes()[..n]))
        .unwrap_or(0)
}

impl ReasoningParser {
    fn new(chat: &Chat, config: &Config) -> Result<ReasoningParser> {
        let mut parser = ReasoningParser::default();
        if chat.state.protocol(config) == Some(Protocol::TextCompletions) {
            let template = chat.state.instruct_template(config)?;
            let (prefix, suffix) = (&template.reasoning_prefix, &template.reasoning_suffix);
            if !prefix.is_empty() && !suffix.is_empty() {
                parser.delimiters = Some((prefix.clone(), suffix.clone()));
            }
        }
        Ok(parser)
    }

    fn split(&mut self, text: &str) -> (String, String) {
        let Some((prefix, suffix)) = &self.delimiters else {
            return (text.to_owned(), String::new());
        };
        let mut buffer = std::mem::take(&mut self.partial_delimiter) + text;
        let (mut content, mut reasoning) = (String::new(), String::new());
        loop {
            let (delimiter, sink) = if self.in_reasoning { (suffix, &mut reasoning) } else { (prefix, &mut content) };
            if let Some(position) = buffer.find(delimiter.as_str()) {
                sink.push_str(&buffer[..position]);
                buffer.drain(..position + delimiter.len());
                self.in_reasoning = !self.in_reasoning;
            } else {
                let hold = buffer.len() - partial_delimiter_length(&buffer, delimiter);
                sink.push_str(&buffer[..hold]);
                self.partial_delimiter = buffer.split_off(hold);
                return (content, reasoning);
            }
        }
    }

    fn flush(&mut self) -> (String, String) {
        let held = std::mem::take(&mut self.partial_delimiter);
        if self.in_reasoning { (String::new(), held) } else { (held, String::new()) }
    }
}

#[derive(Debug, PartialEq)]
enum Strip {
    Pending(String),
    Spacing,
    Done,
}

#[derive(Debug)]
struct ReplyCleanup {
    strip: Strip,
    lead: String,
    persona: Option<String>,
    held: String,
    line_start: bool,
    ended: bool,
}

impl ReplyCleanup {
    fn new(chat: &Chat, config: &Config) -> Result<ReplyCleanup> {
        let template = chat.state.context_template(config)?;
        let colon = |on: bool, kind| {
            let name = chat.state.speaker(config, kind);
            (on && !name.is_empty()).then(|| format!("{name}:"))
        };
        Ok(ReplyCleanup::named(
            colon(template.strip_character_name, Kind::Character),
            colon(template.end_at_persona_line, Kind::Persona),
        ))
    }

    fn named(character: Option<String>, persona: Option<String>) -> ReplyCleanup {
        ReplyCleanup {
            strip: character.map_or(Strip::Done, Strip::Pending),
            lead: String::new(),
            persona,
            held: String::new(),
            line_start: true,
            ended: false,
        }
    }

    fn continuing(&mut self) {
        self.strip = Strip::Done;
        self.line_start = false;
    }

    fn end(&mut self, text: &str) -> String {
        let mut buffer = std::mem::take(&mut self.held) + text;
        let Some(name) = &self.persona else {
            return buffer;
        };
        let lines = buffer.match_indices('\n').map(|(at, _)| at + 1);
        let decided = (self.line_start.then_some(0).into_iter().chain(lines)).find_map(|start| {
            let line = &buffer[start..];
            let ended = line.starts_with(name.as_str());
            (ended || name.starts_with(line)).then_some((start, ended))
        });
        let Some((start, ended)) = decided else {
            self.line_start = false;
            return buffer;
        };
        let cut = start.saturating_sub(1);
        if ended {
            self.ended = true;
            buffer.truncate(cut);
        } else {
            self.line_start = start == 0;
            self.held = buffer.split_off(cut);
        }
        buffer
    }

    fn strip(&mut self, text: &str) -> String {
        let mut lead = std::mem::take(&mut self.lead) + text;
        let mut out = String::new();
        if let Strip::Pending(name) = &self.strip {
            let body = lead.trim_start();
            if let Some(rest) = body.strip_prefix(name.as_str()) {
                let rest = rest.to_owned();
                lead.truncate(lead.len() - body.len());
                out = std::mem::replace(&mut lead, rest);
                self.strip = Strip::Spacing;
            } else if name.starts_with(body) {
                self.lead = lead;
                return String::new();
            } else {
                self.strip = Strip::Done;
            }
        }
        if self.strip == Strip::Spacing {
            lead.drain(..lead.len() - lead.trim_start().len());
            if lead.is_empty() {
                return out;
            }
            self.strip = Strip::Done;
        }
        out + &lead
    }

    fn release(&mut self) -> String {
        self.strip = Strip::Done;
        std::mem::take(&mut self.lead)
    }

    fn push(&mut self, text: &str) -> String {
        if self.ended {
            return String::new();
        }
        let text = self.end(text);
        let out = self.strip(&text);
        if self.ended { out + &self.release() } else { out }
    }

    fn flush(&mut self, text: &str) -> String {
        let out = self.push(text);
        let held = std::mem::take(&mut self.held);
        out + &self.strip(&held) + &self.release()
    }
}

fn seconds_between(later: Timestamp, earlier: Timestamp) -> f64 {
    later.jiff().duration_since(earlier.jiff()).as_secs_f64()
}

#[derive(Debug)]
pub(super) struct GenerationState {
    content_duration_base: f64,
    reasoning_duration_base: f64,
    completion_tokens_base: u32,
    pub(super) reasoning_tokens_base: u32,
    generation_start: Option<Timestamp>,
    reasoning_end: Option<Timestamp>,
    seen_reasoning: bool,
    parser: ReasoningParser,
    cleanup: ReplyCleanup,
}

impl GenerationState {
    pub(super) fn new(chat: &Chat, config: &Config) -> Result<GenerationState> {
        Ok(GenerationState {
            content_duration_base: 0.0,
            reasoning_duration_base: 0.0,
            completion_tokens_base: 0,
            reasoning_tokens_base: 0,
            generation_start: None,
            reasoning_end: None,
            seen_reasoning: false,
            parser: ReasoningParser::new(chat, config)?,
            cleanup: ReplyCleanup::new(chat, config)?,
        })
    }

    pub(super) fn seed(&mut self, model: &ModelReply) {
        self.content_duration_base = model.timing.content_duration;
        self.reasoning_duration_base = model.timing.reasoning_duration;
        self.completion_tokens_base = model.completion_tokens;
        self.reasoning_tokens_base = model.reasoning_tokens;
        self.cleanup.continuing();
    }

    pub(super) fn ended(&self) -> bool {
        self.cleanup.ended
    }

    fn update_durations(&self, model: &mut ModelReply, now: Timestamp) {
        let mut content = self.content_duration_base;
        let mut reasoning = self.reasoning_duration_base;
        match (self.generation_start, self.reasoning_end) {
            (None, _) => {}
            (Some(start), Some(end)) => {
                content += seconds_between(now, end);
                reasoning += seconds_between(end, start);
            }
            (Some(start), None) if self.seen_reasoning => {
                reasoning += seconds_between(now, start);
            }
            (Some(start), None) => content += seconds_between(now, start),
        }
        model.timing.content_duration = content;
        model.timing.reasoning_duration = reasoning;
    }

    fn time_chunk(&mut self, model: &mut ModelReply, content: &str, reasoning: &str, now: Timestamp) {
        if self.generation_start.is_none() && !(content.is_empty() && reasoning.is_empty()) {
            self.generation_start = Some(now);
            model.timing.reply_received_time.get_or_insert(now);
        }
        if !reasoning.is_empty() {
            self.seen_reasoning = true;
        }
        if !content.is_empty() && self.seen_reasoning && self.reasoning_end.is_none() {
            self.reasoning_end = Some(now);
        }
        self.update_durations(model, now);
    }

    pub(super) fn apply_delta(
        &mut self,
        message: &mut Message,
        snapshot: &mut Snapshot,
        delta: &Delta,
        now: Timestamp,
    ) -> Option<(String, String)> {
        let (content, reasoning) = if self.parser.delimiters.is_some() {
            self.parser.split(&delta.content)
        } else {
            (delta.content.clone(), delta.reasoning.clone())
        };
        let model = message.reply_mut();
        if let Some(reason) = &delta.finish_reason {
            model.finish_reason = Some(reason.clone());
        }
        if delta.completion_tokens > 0 {
            model.completion_tokens =
                token_count(u64::from(self.completion_tokens_base).saturating_add(delta.completion_tokens));
        }
        if delta.reasoning_tokens > 0 {
            model.reasoning_tokens =
                token_count(u64::from(self.reasoning_tokens_base).saturating_add(delta.reasoning_tokens));
        }
        if delta.prompt_tokens > 0 {
            let count = i64::try_from(delta.prompt_tokens).ok();
            snapshot.measured_count = count.map(|count| Estimate::measured(count, Method::TokenCount));
        }
        let named = |name: &Option<String>| name.clone().filter(|name| !name.is_empty());
        if let Some(model) = named(&delta.model) {
            snapshot.served_model = Some(model);
        }
        if let Some(provider) = named(&delta.provider) {
            snapshot.served_provider = Some(provider);
        }
        if content.is_empty() && reasoning.is_empty() {
            return None;
        }
        self.time_chunk(model, &content, &reasoning, now);
        let content = self.cleanup.push(&content);
        if content.is_empty() && reasoning.is_empty() {
            return None;
        }
        snapshot.streamed_reasoning |= !reasoning.is_empty();
        Arc::make_mut(&mut model.reasoning).push_str(&reasoning);
        Arc::make_mut(&mut message.content).push_str(&content);
        Some((content, reasoning))
    }

    pub(super) fn flush(&mut self, message: &mut Message, snapshot: &mut Snapshot) -> Option<(String, String)> {
        let (content, reasoning) = self.parser.flush();
        let content = self.cleanup.flush(&content);
        if content.is_empty() && reasoning.is_empty() {
            return None;
        }
        snapshot.streamed_reasoning |= !reasoning.is_empty();
        Arc::make_mut(&mut message.content).push_str(&content);
        Arc::make_mut(&mut message.reply_mut().reasoning).push_str(&reasoning);
        Some((content, reasoning))
    }

    pub(super) fn finish(&self, model: &mut ModelReply, now: Timestamp) {
        if model.timing.reply_received_time.is_none() {
            model.timing.reply_received_time = self.generation_start;
        }
        if self.cleanup.ended {
            model.finish_reason = Some("stop".to_owned());
        }
        self.update_durations(model, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Patch;
    use crate::config::{ContextTemplate, InstructTemplate, Provider, builtin};
    use crate::context::{Plan, RequestType};
    use crate::prompt::Inputs;
    use crate::settings_patch;

    fn delimited(prefix: &str, suffix: &str) -> (Chat, Config) {
        let mut config = Config::default();
        let default = |template: &&mut InstructTemplate| template.name == builtin::DEFAULT_INSTRUCT_TEMPLATE;
        let template = config.instruct_templates.iter_mut().find(default).unwrap();
        (template.reasoning_prefix, template.reasoning_suffix) = (prefix.to_owned(), suffix.to_owned());
        let completing = |provider: &&Provider| provider.protocol(None) == Some(Protocol::TextCompletions);
        let provider = config.providers.iter().find(completing).unwrap().key;
        let mut chat = Chat::new(None);
        chat.update_settings(&mut config, &settings_patch!(connection_provider: Patch::Set(provider))).unwrap();
        (chat, config)
    }

    fn generating(chat: &Chat, config: &Config) -> (GenerationState, Message, Snapshot) {
        let inputs = Inputs::freeze(chat, config).unwrap();
        let snapshot = Snapshot::from_plan(Plan::new(Vec::new()), inputs, None, RequestType::Completion, None);
        (GenerationState::new(chat, config).unwrap(), Message::model(chat, config), snapshot)
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_microsecond(1_800_000_000_000_000 + second * 1_000_000).unwrap()
    }

    fn said(content: &str) -> Delta {
        Delta { content: content.to_owned(), ..Delta::default() }
    }

    fn split(content: &str, reasoning: &str) -> (String, String) {
        (content.to_owned(), reasoning.to_owned())
    }

    #[test]
    fn reasoning_is_split_from_the_content_across_chunks_and_both_are_timed() {
        let (chat, config) = delimited("<think>", "</think>");
        let (mut state, mut message, mut snapshot) = generating(&chat, &config);
        let mut shown = Vec::new();
        for (second, chunk) in (0..).zip(["<thi", "nk>Plan", " it.</th", "ink>Answer."]) {
            shown.push(state.apply_delta(&mut message, &mut snapshot, &said(chunk), at(second)));
            if second == 1 {
                let timing = message.reply_mut().timing;
                assert_eq!((timing.reasoning_duration, timing.reply_received_time), (0.0, Some(at(1))), "at its first");
            }
        }
        assert_eq!(shown, [None, Some(split("", "Plan")), Some(split("", " it.")), Some(split("Answer.", ""))]);
        state.finish(message.reply_mut(), at(6));
        let model = message.reply.as_deref().unwrap();
        assert_eq!((message.content.as_str(), model.reasoning.as_str()), ("Answer.", "Plan it."));
        let timing = model.timing;
        assert_eq!((timing.reasoning_duration, timing.content_duration), (2.0, 3.0));
        assert!(snapshot.streamed_reasoning);
    }

    #[test]
    fn a_partial_delimiter_is_flushed_at_the_stream_s_end_to_its_side_and_nothing_splits_without_both_delimiters() {
        let (chat, config) = delimited("<think>", "</think>");
        let (mut state, mut message, mut snapshot) = generating(&chat, &config);
        assert_eq!(state.apply_delta(&mut message, &mut snapshot, &said("Hi <th"), at(0)), Some(split("Hi ", "")));
        assert_eq!(state.flush(&mut message, &mut snapshot), Some(split("<th", "")));
        assert_eq!(message.content.as_str(), "Hi <th");
        let (mut state, mut message, mut snapshot) = generating(&chat, &config);
        for chunk in ["<think>", "</th"] {
            assert_eq!(state.apply_delta(&mut message, &mut snapshot, &said(chunk), at(0)), None);
        }
        assert!(!snapshot.streamed_reasoning);
        assert_eq!(state.flush(&mut message, &mut snapshot), Some(split("", "</th")));
        assert_eq!(message.reply_mut().reasoning.as_str(), "</th");
        assert!(snapshot.streamed_reasoning, "the reasoning held to the end is counted");
        let (chat, config) = delimited("<think>", "");
        let (mut state, mut message, mut snapshot) = generating(&chat, &config);
        let shown = state.apply_delta(&mut message, &mut snapshot, &said("<think>Plan."), at(0));
        assert_eq!((shown, state.flush(&mut message, &mut snapshot)), (Some(split("<think>Plan.", "")), None));
    }

    #[test]
    fn a_stream_s_reported_prompt_tokens_become_the_measured_total_and_its_served_names_are_kept_on_the_snapshot() {
        let (chat, config) = delimited("", "");
        let (mut state, mut message, mut snapshot) = generating(&chat, &config);
        let measured = |count| Some(Estimate::measured(count, Method::TokenCount));
        snapshot.measured_count = measured(100);
        state.apply_delta(&mut message, &mut snapshot, &said("OK."), at(0));
        let kept = |snapshot: &Snapshot| {
            (snapshot.measured_count, snapshot.served_model.clone(), snapshot.served_provider.clone())
        };
        assert_eq!(kept(&snapshot), (measured(100), None, None), "no usage yet");
        let named = |name: &str| Some(name.to_owned());
        let usage =
            Delta { prompt_tokens: 112, model: named("test/model-1b"), provider: named("DeepInfra"), ..said("") };
        state.apply_delta(&mut message, &mut snapshot, &usage, at(1));
        let unnamed = Delta { model: named(""), provider: named(""), ..said("") };
        state.apply_delta(&mut message, &mut snapshot, &unnamed, at(2));
        assert_eq!(kept(&snapshot), (measured(112), named("test/model-1b"), named("DeepInfra")));
    }

    #[test]
    fn a_reply_cleanup_strips_the_characters_name_and_ends_at_the_personas_unless_the_template_switches_them_off() {
        let (chat, mut config) = (Chat::new(None), Config::default());
        let cleanup = ReplyCleanup::new(&chat, &config).unwrap();
        assert_eq!(
            (cleanup.strip, cleanup.persona),
            (Strip::Pending("Assistant:".to_owned()), Some("User:".to_owned()))
        );
        let default = |template: &&mut ContextTemplate| template.name == builtin::DEFAULT_CONTEXT_TEMPLATE;
        let template = config.context_templates.iter_mut().find(default).unwrap();
        (template.strip_character_name, template.end_at_persona_line) = (false, false);
        let cleanup = ReplyCleanup::new(&chat, &config).unwrap();
        assert_eq!((cleanup.strip, cleanup.persona), (Strip::Done, None));
    }

    fn cleanup(character: Option<&str>, persona: Option<&str>) -> ReplyCleanup {
        let colon = |name: Option<&str>| name.map(|name| format!("{name}:"));
        ReplyCleanup::named(colon(character), colon(persona))
    }

    fn streamed(cleanup: &mut ReplyCleanup, chunks: &[&str]) -> Vec<String> {
        let mut shown: Vec<String> = chunks.iter().map(|chunk| cleanup.push(chunk)).collect();
        shown.push(cleanup.flush(""));
        shown
    }

    #[test]
    fn a_leading_character_name_is_stripped_before_any_of_it_shows() {
        for (chunks, shown) in [
            (&["  Sera", "phina", ":", " ", " Hi."][..], &["", "", "  ", "", "Hi.", ""][..]),
            (&["Seraphina:\n", "Hi."], &["", "Hi.", ""]),
            (&["Sera", "phim waves."], &["", "Seraphim waves.", ""]),
            (&["Sera"], &["", "Sera"]),
            (&["seraphina: Hi."], &["seraphina: Hi.", ""]),
            (&["Hi.", " Seraphina: Bye."], &["Hi.", " Seraphina: Bye.", ""]),
        ] {
            assert_eq!(streamed(&mut cleanup(Some("Seraphina"), None), chunks), shown, "{chunks:?}");
        }
    }

    #[test]
    fn a_reply_ends_before_a_line_that_opens_with_the_persona_name() {
        for (chunks, shown, ended) in [
            (&["Hi.", "\n", "Ada", ": Bye.", " More."][..], &["Hi.", "", "", "", "", ""][..], true),
            (&["Ada: Hi."], &["", ""], true),
            (&["Hi.\n", "There."], &["Hi.", "\nThere.", ""], false),
            (&["Hi.\nAda", "m: Bye."], &["Hi.", "\nAdam: Bye.", ""], false),
            (&["Hi.\n ada: Bye.\n Ada: Bye."], &["Hi.\n ada: Bye.\n Ada: Bye.", ""], false),
            (&["Sera", "\nAda: Bye."], &["", "Sera", ""], true),
        ] {
            let mut ending = cleanup(Some("Seraphina"), Some("Ada"));
            assert_eq!(streamed(&mut ending, chunks), shown, "{chunks:?}");
            assert_eq!(ending.ended, ended, "{chunks:?}");
        }
    }

    #[test]
    fn a_continuation_keeps_its_start_and_still_ends_at_the_persona() {
        let mut continuing = cleanup(Some("Seraphina"), Some("Ada"));
        continuing.continuing();
        assert_eq!(streamed(&mut continuing, &["Seraphina: Ada: Hi.", "\nAda: Bye."]), ["Seraphina: Ada: Hi.", "", ""]);
        assert!(continuing.ended);
    }
}
