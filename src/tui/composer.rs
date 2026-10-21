use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::editor::{EditKind, Editor};
use super::scroll::moved;

type State = (String, usize);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    at: usize,
    removed: String,
    inserted: String,
    before: usize,
    after: usize,
}

impl Step {
    fn between(old: &str, new: &str, before: usize, after: usize) -> Step {
        let at = old.floor_char_boundary(old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count());
        let (old, new) = (&old[at..], &new[at..]);
        let same = old.bytes().rev().zip(new.bytes().rev()).take_while(|(a, b)| a == b).count();
        let kept = old.len() - old.ceil_char_boundary(old.len() - same);
        Step {
            at,
            removed: old[..old.len() - kept].to_owned(),
            inserted: new[..new.len() - kept].to_owned(),
            before,
            after,
        }
    }

    fn splice(&self, forward: bool) -> (Range<usize>, &str, usize) {
        if forward {
            (self.at..self.at + self.removed.len(), &self.inserted, self.after)
        } else {
            (self.at..self.at + self.inserted.len(), &self.removed, self.before)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    pub editor: Editor,
    undo: Vec<Step>,
    redo: Vec<Step>,
    last: Option<EditKind>,
}

impl Composer {
    pub fn text(&self) -> &str {
        self.editor.text()
    }

    fn state(&self) -> State {
        (self.editor.text().to_owned(), self.editor.cursor())
    }

    fn record(&mut self, (mut text, mut before): State, kind: EditKind) {
        if text == self.editor.text() {
            if before != self.editor.cursor() {
                self.last = None;
            }
            return;
        }
        let joins = kind != EditKind::Other
            && (Some(kind) == self.last || (kind == EditKind::Space && self.last == Some(EditKind::Word)));
        if joins && let Some(step) = self.undo.pop() {
            let (range, removed, cursor) = step.splice(false);
            text.replace_range(range, removed);
            before = cursor;
        }
        self.undo.push(Step::between(&text, self.editor.text(), before, self.editor.cursor()));
        self.redo.clear();
        self.last = Some(kind);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let before = self.state();
        let Some(kind) = self.editor.handle_key(key) else {
            return false;
        };
        self.record(before, kind);
        true
    }

    pub fn edit(&mut self, kind: EditKind, edit: impl FnOnce(&mut Editor)) {
        let before = self.state();
        edit(&mut self.editor);
        self.record(before, kind);
    }

    pub fn scroll(&mut self, offset: usize, rows: isize, visible: usize, width: usize) -> usize {
        let editor = &self.editor;
        let total = editor.rows(width);
        let target = moved(offset, rows, visible, total);
        if target == offset {
            return offset;
        }
        let row = if rows > 0 { target + visible - 1 } else { target };
        let (_, column) = editor.place(width, editor.cursor());
        let at = editor.position(width, row.min(total - 1), column);
        self.edit(EditKind::Other, |editor| editor.go(at, false));
        target
    }

    pub fn take(&mut self) -> String {
        self.undo.clear();
        self.redo.clear();
        self.last = None;
        self.editor.take()
    }

    pub fn replace(&mut self, text: String) {
        self.take();
        let end = text.len();
        self.editor.set(text, end);
    }

    pub fn step_key(&mut self, key: &KeyEvent) -> bool {
        let control = key.modifiers == KeyModifiers::CONTROL;
        let shifted = key.modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let forward = match key.code {
            KeyCode::Char('z') if shifted => true,
            KeyCode::Char('Z') if control || shifted => true,
            KeyCode::Char('r') if control => true,
            KeyCode::Char('z') if control => false,
            _ => return false,
        };
        let (from, to) = if forward { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(step) = from.pop() {
            let (range, put, cursor) = step.splice(forward);
            self.editor.splice(range, put, cursor);
            to.push(step);
            self.last = None;
        }
        true
    }
}
