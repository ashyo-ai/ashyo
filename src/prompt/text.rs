//! The story string, the messages, then the generation prefix; each prompt is logged at `trace`.

use log::trace;

use super::format::expand_participant_names;
use super::{Candidate, CandidateKind, Inputs, InstructValues, Role};
use crate::config::{ContextSection, IncludeNames};
use crate::text::{WHITESPACE, trim_whitespace};

/// Prefix and content have the persona and character tokens expanded.
pub(super) struct RowUnit {
    pub index: usize,
    pub prefix: String,
    pub content: String,
}

/// In order.
fn section_kinds(section: ContextSection) -> &'static [CandidateKind] {
    match section {
        ContextSection::SystemPrompt => &[CandidateKind::SystemPrompt],
        ContextSection::Persona => &[CandidateKind::Persona],
        ContextSection::Character => &[
            CandidateKind::CharacterDescription,
            CandidateKind::CharacterPersonality,
        ],
        ContextSection::Scenario => &[CandidateKind::Scenario],
        ContextSection::LoreEarly | ContextSection::LoreLate => &[],
    }
}

/// A candidate's, or the filler message's.
#[derive(Clone, Copy)]
struct Speech<'a> {
    kind: CandidateKind,
    role: Role,
    participant: Option<&'a str>,
    content: &'a str,
}

impl<'a> From<&'a Candidate> for Speech<'a> {
    fn from(item: &'a Candidate) -> Self {
        Speech {
            kind: item.kind,
            role: item.role,
            participant: item.participant.as_deref(),
            content: &item.content,
        }
    }
}

#[derive(Clone, Copy)]
enum Sequence {
    User,
    Assistant,
    System,
}

impl Inputs {
    /// `{{user}}` is replaced first, then `{{char}}`.
    fn expand_row_text(&self, text: &str) -> String {
        expand_participant_names(text, &self.persona, &self.character)
    }

    /// Per enabled row with a new section, its kinds' first candidates, prefixed once.
    pub(super) fn row_units(&self, items: &[Candidate]) -> Vec<RowUnit> {
        let mut units = Vec::new();
        let mut seen = Vec::new();
        for row in self.rows.iter().filter(|row| row.enabled) {
            if seen.contains(&row.section) {
                continue;
            }
            seen.push(row.section);
            let mut first = true;
            for &kind in section_kinds(row.section) {
                if let Some(index) = items.iter().position(|item| item.kind == kind) {
                    let prefix = if first { row.prefix.as_str() } else { "" };
                    units.push(RowUnit {
                        index,
                        prefix: self.expand_row_text(prefix),
                        content: self.expand_row_text(&items[index].content),
                    });
                    first = false;
                }
            }
        }
        units
    }

    /// A line feed between row units.
    fn render_rows(&self, items: &[Candidate]) -> String {
        self.row_units(items)
            .iter()
            .map(|unit| format!("{}{}", unit.prefix, unit.content))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// With the line feed after it unless it is the last row unit; none when no row renders it.
    pub fn render_context_row_item(&self, items: &[Candidate], index: usize) -> Option<String> {
        let units = self.row_units(items);
        let position = units.iter().position(|unit| unit.index == index)?;
        let unit = &units[position];
        let newline = if position + 1 < units.len() { "\n" } else { "" };
        Some(format!("{}{}{newline}", unit.prefix, unit.content))
    }

    /// The participant, else the persona for `user`, the character for `assistant`, else `System`.
    fn speaker_name<'a>(&'a self, role: Role, item: Option<Speech<'a>>) -> &'a str {
        match item.and_then(|item| item.participant) {
            Some(name) => name,
            None => match role {
                Role::User => &self.persona,
                Role::Assistant => &self.character,
                Role::System => "System",
            },
        }
    }

    /// Against the persona for a `user` candidate, else against the character.
    fn past_participant(&self, item: Speech) -> bool {
        let current = match item.role {
            Role::User => &self.persona,
            Role::System | Role::Assistant => &self.character,
        };
        item.participant
            .is_some_and(|participant| participant != current)
    }

    fn include_speaker_name(&self, instruct: &InstructValues, item: Speech) -> bool {
        matches!(item.role, Role::User | Role::Assistant)
            && match instruct.include_names {
                IncludeNames::Always => true,
                IncludeNames::PastParticipants => self.past_participant(item),
                IncludeNames::Never => false,
            }
    }
}

impl InstructValues {
    /// Only when sequences are wrapped.
    fn separator(&self) -> &'static str {
        if self.wrap_sequences_with_newlines {
            "\n"
        } else {
            ""
        }
    }

    /// `system` takes the user prefix when the system uses the user format; the filler is `user`.
    fn prefix_sequence(&self, item: Speech) -> Sequence {
        match item.role {
            Role::User => Sequence::User,
            _ if item.kind == CandidateKind::UserFillerMessage => Sequence::User,
            Role::Assistant => Sequence::Assistant,
            Role::System if self.system_uses_user_format => Sequence::User,
            Role::System => Sequence::System,
        }
    }

    /// By role, as for the prefix.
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

    /// An empty suffix is a line feed when wrapped; nothing without a prefix or non-blank content.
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

    /// An empty suffix is a line feed when wrapped; an open message has no suffix.
    fn message_parts(&self, inputs: &Inputs, item: Speech, open: bool) -> (String, String) {
        let name = inputs.speaker_name(item.role, Some(item));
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

    /// Content whitespace-trimmed for `assistant`.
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

    /// If the template has one.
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

    /// The filler goes before a first message not from `user`, or at the end when there is none.
    fn write_messages(
        &self,
        out: &mut String,
        inputs: &Inputs,
        items: &[&Candidate],
        open_tail: bool,
    ) {
        let mut chat_message_seen = false;
        let mut previous_example_parent: Option<&str> = None;
        for (index, item) in items.iter().enumerate() {
            if item.kind == CandidateKind::CharacterExampleMessages {
                if !inputs.example_separator.is_empty()
                    && item.parent_id.as_deref() != previous_example_parent
                {
                    out.push_str(&inputs.example_separator);
                    out.push('\n');
                }
                previous_example_parent = item.parent_id.as_deref();
            }
            if item.kind == CandidateKind::ChatMessage && !chat_message_seen {
                chat_message_seen = true;
                if !inputs.chat_start.is_empty() {
                    out.push_str(&inputs.chat_start);
                    out.push('\n');
                }
                if item.role != Role::User {
                    self.write_filler_message(out, inputs);
                }
            }
            let open = open_tail && index + 1 == items.len();
            self.write_message(out, inputs, Speech::from(*item), open);
        }
        if !chat_message_seen {
            self.write_filler_message(out, inputs);
        }
    }

    /// The turn-end assistant prefix, else the assistant one; any empty reasoning block; the name.
    fn write_generation_prefix(&self, out: &mut String, inputs: &Inputs) {
        let name = inputs.speaker_name(Role::Assistant, None);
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

impl InstructValues {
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

    /// `items` hold no candidate a row renders; `open_tail` leaves the last message open.
    pub fn render_messages(
        &self,
        inputs: &Inputs,
        items: &[&Candidate],
        open_tail: bool,
    ) -> String {
        let mut out = String::new();
        self.write_messages(&mut out, inputs, items, open_tail);
        out
    }

    pub fn render_generation_prefix(&self, inputs: &Inputs) -> String {
        let mut out = String::new();
        self.write_generation_prefix(&mut out, inputs);
        out
    }
}

impl Inputs {
    /// `continuing` leaves the last message open, with no generation prefix; none for chat inputs.
    pub fn render_text_completions_prompt(
        &self,
        selected: &[Candidate],
        continuing: bool,
    ) -> Option<String> {
        let instruct = self.instruct.as_ref()?;
        let items: Vec<&Candidate> = selected
            .iter()
            .filter(|item| !item.kind.is_context_row())
            .collect();
        let mut out = instruct.render_story_string(self, selected);
        instruct.write_messages(&mut out, self, &items, continuing);
        if !continuing {
            instruct.write_generation_prefix(&mut out, self);
        }
        trace!("Rendered the text-completions prompt: {out}");
        Some(out)
    }
}
