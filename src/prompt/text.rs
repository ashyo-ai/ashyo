use std::borrow::Cow;

use log::trace;

use super::placement::arrange_items;
use super::{Candidate, CandidateKind, Inputs, OutletFeed, Role};
use crate::chat::SYSTEM_NAME;
use crate::config::{ContextSection, IncludeNames, InstructTemplate};
use crate::context::RequestType;
use crate::text::{WHITESPACE, trim_whitespace};

pub(super) struct RowUnit<'a> {
    pub index: usize,
    pub prefix: &'a str,
}

fn section_kinds(section: ContextSection) -> &'static [CandidateKind] {
    match section {
        ContextSection::SystemPrompt => &[CandidateKind::SystemPrompt],
        ContextSection::Persona => &[CandidateKind::Persona],
        ContextSection::Character => &[CandidateKind::CharacterDescription, CandidateKind::CharacterPersonality],
        ContextSection::Scenario => &[CandidateKind::Scenario],
        ContextSection::LoreEarly => &[CandidateKind::LoreEarly],
        ContextSection::LoreLate => &[CandidateKind::LoreLate],
    }
}

#[derive(Clone, Copy)]
struct Speech<'a> {
    kind: CandidateKind,
    role: Role,
    participant: Option<&'a str>,
    content: &'a str,
}

impl<'a> From<&'a Candidate> for Speech<'a> {
    fn from(item: &'a Candidate) -> Self {
        Speech { kind: item.kind, role: item.role, participant: item.participant.as_deref(), content: &item.content }
    }
}

#[derive(Clone, Copy)]
enum Sequence {
    User,
    Assistant,
    System,
}

impl Inputs {
    fn row_items(&self, items: &[Candidate]) -> Vec<(usize, Vec<usize>)> {
        let found: Vec<(usize, CandidateKind)> = (items.iter().enumerate())
            .filter(|(_, item)| item.is_context_row())
            .map(|(at, item)| (at, item.kind))
            .collect();
        let mut rows = Vec::new();
        let mut seen = Vec::new();
        for (at, row) in self.rows.iter().enumerate().filter(|(_, row)| row.is_on()) {
            if seen.contains(&row.section) {
                continue;
            }
            seen.push(row.section);
            let kinds = section_kinds(row.section).iter();
            let indexes = kinds.flat_map(|&kind| found.iter().filter(move |(_, found)| *found == kind));
            rows.push((at, indexes.map(|&(index, _)| index).collect()));
        }
        rows
    }

    pub(crate) fn row_heads(&self, items: &[Candidate]) -> Vec<(usize, usize)> {
        self.row_items(items).into_iter().filter_map(|(row, indexes)| Some((row, *indexes.first()?))).collect()
    }

    pub(crate) fn head_outlets(&self, items: &[Candidate]) -> Vec<(usize, &OutletFeed)> {
        let heads = self.row_heads(items).into_iter();
        let fed = |(row, head)| {
            (self.prefix_outlets.iter().filter(move |(at, _)| *at == row)).map(move |(_, feeds)| (head, feeds))
        };
        heads.flat_map(fed).flat_map(|(head, feeds)| feeds.iter().map(move |feed| (head, feed))).collect()
    }

    pub(super) fn row_units(&self, items: &[Candidate]) -> Vec<RowUnit<'_>> {
        let mut units = Vec::new();
        for (row, indexes) in self.row_items(items) {
            let mut prefix = self.rows[row].prefix.as_str();
            for index in indexes {
                units.push(RowUnit { index, prefix });
                prefix = "";
            }
        }
        units
    }

    pub(super) fn render_row_unit(&self, items: &[Candidate], unit: &RowUnit) -> String {
        format!("{}{}", unit.prefix, items[unit.index].content)
    }

    fn render_rows(&self, items: &[Candidate]) -> String {
        let units = self.row_units(items);
        units.iter().map(|unit| self.render_row_unit(items, unit)).collect::<Vec<_>>().join("\n")
    }

    pub fn render_context_row_item(&self, items: &[Candidate], index: usize) -> Option<String> {
        let units = self.row_units(items);
        let position = units.iter().position(|unit| unit.index == index)?;
        let newline = if position + 1 < units.len() { "\n" } else { "" };
        Some(format!("{}{newline}", self.render_row_unit(items, &units[position])))
    }

    pub(super) fn speaker_name<'a>(&'a self, role: Role, participant: Option<&'a str>) -> &'a str {
        match participant {
            Some(name) => name,
            None => match role {
                Role::User => &self.persona,
                Role::Assistant => &self.character,
                Role::System => SYSTEM_NAME,
            },
        }
    }

    fn past_participant(&self, item: Speech) -> bool {
        let current = match item.role {
            Role::User => &self.persona,
            Role::System | Role::Assistant => &self.character,
        };
        item.participant.is_some_and(|participant| participant != current)
    }

    fn include_speaker_name(&self, instruct: &InstructTemplate, item: Speech) -> bool {
        matches!(item.role, Role::User | Role::Assistant)
            && match instruct.include_names {
                IncludeNames::Always => true,
                IncludeNames::PastParticipants => self.past_participant(item),
                IncludeNames::Never => false,
            }
    }
}

impl InstructTemplate {
    fn separator(&self) -> &'static str {
        if self.wrap_sequences_with_newlines { "\n" } else { "" }
    }

    fn prefix_sequence(&self, item: Speech) -> Sequence {
        match item.role {
            Role::User => Sequence::User,
            _ if item.kind == CandidateKind::UserFillerMessage => Sequence::User,
            Role::Assistant => Sequence::Assistant,
            Role::System if self.system_uses_user_format => Sequence::User,
            Role::System => Sequence::System,
        }
    }

    fn suffix_sequence(&self, item: Speech) -> Sequence {
        match item.role {
            Role::User => Sequence::User,
            Role::Assistant => Sequence::Assistant,
            Role::System if self.system_uses_user_format => Sequence::User,
            Role::System => Sequence::System,
        }
    }

    fn prefix(&self, sequence: Sequence) -> &str {
        match sequence {
            Sequence::User => &self.user_prefix,
            Sequence::Assistant => &self.assistant_prefix,
            Sequence::System => &self.system_prefix,
        }
    }

    fn suffix(&self, sequence: Sequence) -> &str {
        match sequence {
            Sequence::User => &self.user_suffix,
            Sequence::Assistant => &self.assistant_suffix,
            Sequence::System => &self.system_suffix,
        }
    }

    fn write_story_string(&self, out: &mut String, context: &str) {
        let prefix = &self.story_string_prefix;
        let suffix = &self.story_string_suffix;
        if prefix.is_empty() && trim_whitespace(context).is_empty() {
            return;
        }
        if !prefix.is_empty() {
            out.push_str(prefix);
            out.push_str(self.separator());
        }
        out.push_str(context);
        if suffix.is_empty() && self.wrap_sequences_with_newlines {
            out.push('\n');
        } else {
            out.push_str(suffix);
        }
    }

    fn message_parts(&self, inputs: &Inputs, item: Speech, open: bool) -> (String, String) {
        let name = inputs.speaker_name(item.role, item.participant);
        let prefix_sequence = self.prefix(self.prefix_sequence(item));
        let suffix_sequence = self.suffix(self.suffix_sequence(item));
        let mut prefix = String::new();
        if !prefix_sequence.is_empty() {
            prefix.push_str(prefix_sequence);
            prefix.push_str(self.separator());
        }
        if inputs.include_speaker_name(self, item) && !name.is_empty() {
            prefix.push_str(name);
            prefix.push_str(": ");
        }
        let suffix = if open {
            ""
        } else if suffix_sequence.is_empty() && self.wrap_sequences_with_newlines {
            "\n"
        } else {
            suffix_sequence
        };
        (prefix, suffix.to_owned())
    }

    fn write_message(&self, out: &mut String, inputs: &Inputs, item: Speech, open: bool) {
        let (prefix, suffix) = self.message_parts(inputs, item, open);
        out.push_str(&prefix);
        if item.role == Role::Assistant {
            out.push_str(trim_whitespace(item.content));
        } else {
            out.push_str(item.content);
        }
        out.push_str(&suffix);
    }

    fn write_filler_message(&self, out: &mut String, inputs: &Inputs) {
        if !self.user_filler_message.is_empty() {
            let filler = Speech {
                kind: CandidateKind::UserFillerMessage,
                role: Role::User,
                participant: None,
                content: &self.user_filler_message,
            };
            self.write_message(out, inputs, filler, false);
        }
    }

    fn write_messages(&self, out: &mut String, inputs: &Inputs, items: &[&Candidate], open_tail: bool) {
        let order = arrange_items(items, open_tail);
        let turns: Vec<&[usize]> = order
            .chunk_by(|&a, &b| {
                let (a, b) = (items[a], items[b]);
                !a.placement.is_top() && a.placement == b.placement && a.role == b.role
            })
            .collect();
        let mut history_seen = false;
        let mut previous_example_parent: Option<&str> = None;
        for (index, turn) in turns.iter().enumerate() {
            let item = items[turn[0]];
            if item.kind == CandidateKind::SysgenPrompt && !history_seen {
                history_seen = true;
                self.write_filler_message(out, inputs);
            }
            if item.kind.is_example() {
                if !inputs.example_separator.is_empty() && item.parent_id.as_deref() != previous_example_parent {
                    out.push_str(&inputs.example_separator);
                    out.push('\n');
                }
                previous_example_parent = item.parent_id.as_deref();
            }
            if (item.kind == CandidateKind::ChatMessage || !item.placement.is_top()) && !history_seen {
                history_seen = true;
                if !inputs.chat_start.is_empty() {
                    out.push_str(&inputs.chat_start);
                    out.push('\n');
                }
                if item.role != Role::User {
                    self.write_filler_message(out, inputs);
                }
            }
            let open = open_tail && index + 1 == turns.len();
            let content = match turn {
                [_] => Cow::Borrowed(item.content.as_str()),
                _ => Cow::Owned(turn.iter().map(|&at| items[at].content.as_str()).collect::<Vec<_>>().join("\n")),
            };
            self.write_message(out, inputs, Speech { content: &content, ..Speech::from(item) }, open);
        }
        if !history_seen {
            self.write_filler_message(out, inputs);
        }
    }

    fn write_generation_prefix(&self, out: &mut String, inputs: &Inputs, speaker: Role) {
        let name = inputs.speaker_name(speaker, None);
        let sequence = if self.turn_end_assistant_prefix.is_empty() {
            &self.assistant_prefix
        } else {
            &self.turn_end_assistant_prefix
        };
        let wrap = self.wrap_sequences_with_newlines;
        let name_separator = match sequence.chars().last() {
            Some(last) if !wrap && !WHITESPACE.contains(&last) => " ",
            _ => "",
        };
        out.push_str(sequence);
        out.push_str(self.separator());
        if self.generation_emits_empty_reasoning {
            out.push_str(&self.reasoning_prefix);
            out.push_str(&self.reasoning_suffix);
        }
        if self.include_names == IncludeNames::Always && !name.is_empty() {
            out.push_str(name_separator);
            out.push_str(name);
            out.push_str(": ");
        }
    }
}

impl InstructTemplate {
    pub fn render_story_string(&self, inputs: &Inputs, selected: &[Candidate]) -> String {
        let mut out = String::new();
        self.write_story_string(&mut out, &inputs.render_rows(selected));
        out
    }

    pub fn render_message_parts(&self, inputs: &Inputs, item: &Candidate) -> (String, String) {
        self.message_parts(inputs, item.into(), false)
    }

    pub fn render_message(&self, inputs: &Inputs, item: &Candidate) -> String {
        let mut out = String::new();
        self.write_message(&mut out, inputs, item.into(), false);
        out
    }

    pub fn render_filler_message(&self, inputs: &Inputs) -> String {
        let mut out = String::new();
        self.write_filler_message(&mut out, inputs);
        out
    }

    pub fn render_messages(&self, inputs: &Inputs, items: &[&Candidate], open_tail: bool) -> String {
        let mut out = String::new();
        self.write_messages(&mut out, inputs, items, open_tail);
        out
    }

    pub fn render_generation_prefix(&self, inputs: &Inputs, speaker: Role) -> String {
        let mut out = String::new();
        self.write_generation_prefix(&mut out, inputs, speaker);
        out
    }
}

impl Inputs {
    pub fn render_text_completions_prompt(&self, selected: &[Candidate], request_type: RequestType) -> Option<String> {
        let instruct = self.instruct.as_ref()?;
        let items: Vec<&Candidate> = selected.iter().filter(|item| !item.is_context_row()).collect();
        let mut out = instruct.render_story_string(self, selected);
        let speaker = request_type.speaker();
        instruct.write_messages(&mut out, self, &items, speaker.is_none());
        if let Some(speaker) = speaker {
            instruct.write_generation_prefix(&mut out, self, speaker);
        }
        trace!("Rendered the text-completions prompt: {out}");
        Some(out)
    }
}
