use std::collections::HashMap;
use std::time::Instant;

use ashyo::runtime::{self, Runtime};
use uuid::Uuid;

use super::app::{MessageMenu, Selection, Transcript};
use super::chat::{self, Blocks, Chat};
use super::transcript::Kept;

pub struct Session {
    pub chat: Chat,
    pub transcript: Transcript,
    pub kept: Option<Kept>,
    pub selection: Selection,
    pub menu: Option<MessageMenu>,
    pub idle_since: Option<Instant>,
}

impl Session {
    pub fn new(chat: Chat, blocks: Blocks) -> Session {
        let transcript = Transcript { blocks, pinned: true, ..Transcript::default() };
        Session { chat, transcript, kept: None, selection: Selection::default(), menu: None, idle_since: None }
    }

    pub fn park(&mut self, now: Instant) {
        self.idle_since = Some(now);
        self.kept = None;
        self.selection = Selection::default();
        self.menu = None;
    }

    pub fn reproject(&mut self, runtime: &Runtime, focused: bool) -> runtime::Result<()> {
        let Session { chat, transcript, .. } = self;
        chat.reproject(runtime)?;
        chat.reset_mark(focused);
        chat.edit = None;
        transcript.anchor = None;
        transcript.top = 0;
        transcript.pinned = true;
        self.menu = None;
        self.selection = Selection::default();
        Ok(())
    }

    pub fn rename(&mut self, renamed: &HashMap<Uuid, Uuid>) {
        let view = &mut self.transcript;
        view.blocks.rename(renamed);
        if let Some((key, _)) = &mut view.anchor {
            chat::rename(key, renamed);
        }
        for (turn, message, _) in &mut view.matches {
            for id in [turn, message] {
                if let Some(&copy) = renamed.get(id) {
                    *id = copy;
                }
            }
        }
        for end in [&mut self.selection.anchor, &mut self.selection.head].into_iter().flatten() {
            chat::rename(&mut end.key, renamed);
        }
        for turn in self.menu.iter_mut().flat_map(|menu| &mut menu.turns) {
            if let Some(&copy) = renamed.get(turn) {
                *turn = copy;
            }
        }
    }
}
