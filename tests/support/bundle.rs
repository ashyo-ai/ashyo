#![allow(dead_code)]

use ashyo::chat::{
    Bundle, ParticipantSelection, Participants, Prompt, SamplerSelection, Samplers, Selection,
    State, TemplateSelection, Timestamp,
};
use ashyo::runtime::Paths;
use serde_json::Map;

/// `text` in RFC 3339.
pub fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

pub fn selection() -> Selection {
    Selection {
        preset: None,
        overrides: Map::new(),
    }
}

pub fn sampler_selection() -> SamplerSelection {
    SamplerSelection {
        preset: None,
        overrides: Map::new(),
        hidden_groups: Vec::new(),
    }
}

pub fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection {
        preset: name.to_owned(),
        overrides: Map::new(),
    }
}

/// Selects nothing else, and has no leaf.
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

pub fn write(paths: &Paths, bundle: &Bundle) {
    bundle
        .write(&paths.chats_dir.join(&bundle.meta.id))
        .unwrap();
}
