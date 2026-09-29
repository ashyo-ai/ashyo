//! The text-completions prompt: the story string the context-template rows render, wrapped in
//! the instruct template's story-string sequences, then the messages in the instruct template's
//! turn sequences, then the generation prefix. Each prompt rendered is logged at `trace`.

use log::trace;

use super::format::expand_participant_names;
use super::{Candidate, CandidateKind, Inputs, InstructValues, Role};
use crate::config::{ContextSection, IncludeNames};
use crate::text::{WHITESPACE, trim_whitespace};

/// What a row renders: the candidate at `index`, its prefix, and its content, each with the
/// persona and character tokens expanded.
pub(super) struct RowUnit {
    pub index: usize,
    pub prefix: String,
    pub content: String,
}

/// The candidate kinds a row of `section` renders, in order.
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

/// What a message renders from: a candidate's kind, role, participant, and content, or the
/// filler message's.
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

/// The instruct sequence a message prefix or suffix is.
#[derive(Clone, Copy)]
enum Sequence {
    User,
    Assistant,
    System,
}

impl Inputs {
    /// `text` with `{{user}}` replaced by the persona's name, then `{{char}}` by the
    /// character's.
    fn expand_row_text(&self, text: &str) -> String {
        expand_participant_names(text, &self.persona, &self.character)
    }

    /// What the rows render from `items`: for each enabled row whose section no earlier enabled
    /// row has, the first candidate of each of its section's kinds, the row's prefix before the
    /// first of them only.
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

    /// The story string's content: each row unit's prefix and content, a line feed between.
    fn render_rows(&self, items: &[Candidate]) -> String {
        self.row_units(items)
            .iter()
            .map(|unit| format!("{}{}", unit.prefix, unit.content))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What the rows render of the candidate at `index` in `items`: its row prefix and content,
    /// and the line feed after it unless it is the last row unit. None when no row renders it.
    pub fn render_context_row_item(&self, items: &[Candidate], index: usize) -> Option<String> {
        let units = self.row_units(items);
        let position = units.iter().position(|unit| unit.index == index)?;
        let unit = &units[position];
        let newline = if position + 1 < units.len() { "\n" } else { "" };
        Some(format!("{}{}{newline}", unit.prefix, unit.content))
    }

    /// The name shown for a speaker with `role`: the candidate's participant, else the persona's
    /// name for `user`, the character's for `assistant`, and `System` for `system`.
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

    /// Whether the candidate's participant differs from the selected persona, for a `user`
    /// candidate, or else from the selected character.
    fn past_participant(&self, item: Speech) -> bool {
        let current = match item.role {
            Role::User => &self.persona,
            Role::System | Role::Assistant => &self.character,
        };
        item.participant
            .is_some_and(|participant| participant != current)
    }

    /// Whether a `user` or `assistant` candidate is prefixed with its speaker's name.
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
    /// The line feed between a sequence and what follows it, when sequences are wrapped.
    fn separator(&self) -> &'static str {
        if self.wrap_sequences_with_newlines {
            "\n"
        } else {
            ""
        }
    }

    /// The sequence the candidate's prefix is: the user prefix for `user` and the filler
    /// message, the assistant prefix for `assistant`, and for `system` the user prefix when the
    /// system uses the user format, else the system prefix.
    fn prefix_sequence(&self, item: Speech) -> Sequence {
        match item.role {
            Role::User => Sequence::User,
            _ if item.kind == CandidateKind::UserFillerMessage => Sequence::User,
            Role::Assistant => Sequence::Assistant,
            Role::System if self.system_uses_user_format => Sequence::User,
            Role::System => Sequence::System,
        }
    }

    /// The sequence the candidate's suffix is, by its role as for the prefix.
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

    /// The story string: its prefix and the rows' content, then its suffix, or a line feed for
    /// an empty suffix when sequences are wrapped. Nothing without a prefix or any content
    /// beyond whitespace.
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

    /// The text before and after a message's content: its prefix sequence and, as the template
    /// includes names, the speaker's name; its suffix sequence, a line feed for an empty suffix
    /// when sequences are wrapped, or nothing when the message is left open.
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

    /// A message: its prefix, its content, whitespace-trimmed for `assistant`, and its suffix.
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

    /// The user filler message as a `user` message, if the template has one.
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

    /// The messages: the example separator before each example block, the chat start before
    /// the first chat message, the filler message before a first chat message not from `user`
    /// or at the end when there is no chat message, and the last message left open when
    /// `open_tail`.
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

    /// The generation prefix: the turn-end assistant prefix, else the assistant prefix; a line
    /// feed when sequences are wrapped; an empty reasoning block when the template emits one;
    /// and, when names are always included, the character's name, after a space when the
    /// sequence does not end in whitespace and sequences are not wrapped.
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
    /// The story string of the `selected` candidates: its prefix, the content the rows render
    /// from them, and its suffix.
    pub fn render_story_string(&self, inputs: &Inputs, selected: &[Candidate]) -> String {
        let mut out = String::new();
        self.write_story_string(&mut out, &inputs.render_rows(selected));
        out
    }

    /// The text around the candidate's content as a closed message: its prefix, and its suffix.
    pub fn render_message_parts(&self, inputs: &Inputs, item: &Candidate) -> (String, String) {
        self.message_parts(inputs, item.into(), false)
    }

    /// The candidate as a closed message: its prefix, content, and suffix.
    pub fn render_message(&self, inputs: &Inputs, item: &Candidate) -> String {
        let mut out = String::new();
        self.write_message(&mut out, inputs, item.into(), false);
        out
    }

    /// The messages of `items`, which hold no candidate a row renders, with the separators and
    /// the filler message; `open_tail` leaves the last message open.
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

    /// The generation prefix.
    pub fn render_generation_prefix(&self, inputs: &Inputs) -> String {
        let mut out = String::new();
        self.write_generation_prefix(&mut out, inputs);
        out
    }
}

impl Inputs {
    /// The text-completions prompt for the `selected` candidates: the story string the rows
    /// render from them, the rest as messages, then the generation prefix. `continuing` leaves
    /// the last message open for the model to continue, without a generation prefix. None when
    /// the inputs were frozen for chat completions, which have no instruct template.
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
