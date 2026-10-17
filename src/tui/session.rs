use super::app::Transcript;
use super::chat::{Blocks, Chat};

pub struct Session {
    pub chat: Chat,
    pub transcript: Transcript,
}

impl Session {
    pub fn new(chat: Chat, blocks: Blocks) -> Session {
        Session { chat, transcript: Transcript { blocks, pinned: true, ..Transcript::default() } }
    }
}
