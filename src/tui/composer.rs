
use crossterm::event::KeyEvent;

use super::editor::{EditKind, Editor};

/// Every keystroke is at most one step, so this is far more typing than a message holds.
const HISTORY_LIMIT: usize = 500;

/// The composer at one moment: its text, and where its cursor was.
type State = (String, usize);

#[derive(Debug, Default)]
pub struct Composer {
    pub editor: Editor,
    undo: Vec<State>,
    redo: Vec<State>,
    /// How the last change edited, for coalescing; none once a move ended the run.
    last: Option<EditKind>,
}

impl Composer {
    pub fn text(&self) -> &str {
        self.editor.text()
    }

    fn state(&self) -> State {
        (self.editor.text().to_owned(), self.editor.cursor())
    }

    /// Record the change from `before` made by an edit of `kind`, if the text changed: a new step
    /// unless it continues the run; a move that changed nothing ends the run.
    fn record(&mut self, before: State, kind: EditKind) {
        if before.0 == self.editor.text() {
            if before.1 != self.editor.cursor() {
                self.last = None;
            }
            return;
        }
        let joins = kind != EditKind::Other
            && (Some(kind) == self.last
                || (kind == EditKind::Space && self.last == Some(EditKind::Word)));
        if !joins {
            self.undo.push(before);
            if self.undo.len() > HISTORY_LIMIT {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last = Some(kind);
    }

    /// Apply `key` to the editor, recording what it changed; returns whether it is bound.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let before = self.state();
        let Some(kind) = self.editor.handle_key(key) else {
            return false;
        };
        self.record(before, kind);
        true
    }

    /// Change the text by `edit`, recorded as an edit of `kind`: a paste, a cut, a completion,
    /// or a clear is a step of its own.
    pub fn edit(&mut self, kind: EditKind, edit: impl FnOnce(&mut Editor)) {
        let before = self.state();
        edit(&mut self.editor);
        self.record(before, kind);
    }

    /// Take the text, sent, leaving the editor and its history empty.
    pub fn take(&mut self) -> String {
        self.undo.clear();
        self.redo.clear();
        self.last = None;
        self.editor.take()
    }

    /// Take back the last step, if there is one.
    pub fn undo(&mut self) {
        self.step(false);
    }

    /// Put back the last step taken back, if there is one.
    pub fn redo(&mut self) {
        self.step(true);
    }

    fn step(&mut self, forward: bool) {
        let (from, to) = if forward {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some((text, cursor)) = from.pop() else {
            return;
        };
        to.push((self.editor.text().to_owned(), self.editor.cursor()));
        self.editor.set(text, cursor);
        self.last = None;
    }
}
