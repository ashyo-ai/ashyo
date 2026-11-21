use std::time::Instant;

use super::app::{Confirmation, Selection, Transcript};
use super::chat::{Blocks, Chat};
use super::transcript::Kept;

pub struct Session {
    pub chat: Chat,
    pub transcript: Transcript,
    pub kept: Option<Kept>,
    pub selection: Selection,
    pub confirmation: Option<Confirmation>,
    pub idle_since: Option<Instant>,
}

impl Session {
    pub fn new(chat: Chat, blocks: Blocks) -> Session {
        let transcript = Transcript { blocks, pinned: true, ..Transcript::default() };
        Session { chat, transcript, kept: None, selection: Selection::default(), confirmation: None, idle_since: None }
    }
}
