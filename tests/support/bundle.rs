//! Pieces of the chat bundles the tests build: timestamps, the state of a chat selecting only its
//! participants, and writing a bundle where a runtime finds it.

#![allow(dead_code)]

use ashyo::chat::{
    Bundle, ParticipantSelection, Participants, Prompt, SamplerSelection, Samplers, Selection,
    State, TemplateSelection, Timestamp,
};
use ashyo::runtime::Paths;
use serde_json::Map;

/// The timestamp `text` in RFC 3339.
pub fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

/// A selection of no preset and no overrides.
pub fn selection() -> Selection {
    Selection {
        preset: None,
        overrides: Map::new(),
    }
}

/// A sampler selection of no preset, no overrides, and no hidden groups.
pub fn sampler_selection() -> SamplerSelection {
    SamplerSelection {
        preset: None,
        overrides: Map::new(),
        hidden_groups: Vec::new(),
    }
}

/// A selection of the participant `name` with no overrides.
pub fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection {
        preset: name.to_owned(),
        overrides: Map::new(),
    }
}

/// The state of a chat selecting `persona` and `character` and nothing else, with no leaf.
pub fn participants_state(persona: &str, character: &str) -> State {
    State {
        connection: selection(),
        samplers: Samplers {
            chat_completions: sampler_selection(),
            text_completions: sampler_selection(),
        },
        prompt: Prompt {
            system_prompt: selection(),
            context_template: TemplateSelection { preset: None },
            instruct_template: TemplateSelection { preset: None },
        },
        participants: Participants {
            persona: participant(persona),
            character: participant(character),
        },
        leaf: None,
    }
}

/// Write `bundle` into the chats directory of `paths`.
pub fn write(paths: &Paths, bundle: &Bundle) {
    bundle
        .write(&paths.chats_dir.join(&bundle.meta.id))
        .unwrap();
}
