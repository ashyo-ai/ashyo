
use std::time::Duration;

use ashyo::runtime::{HISTORY_LIMIT, HistoryEntry};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use serde_json::Value;

use super::app::{Action, App, Capture, Command, Drag, Focus, Listing, Report, Selection, Surface};
use super::clipboard;
use super::commands::{
    CHAT, CLOSE, DELETE, INSPECTOR, KEYS, LIBRARY, MODEL, NEW, QUIT, RENAME, SETTINGS, TEMP, TREE,
};
use super::completion::{Dock, Source};
use super::editor::EditKind;
use super::field::Target;
use super::format::char_width;
use super::frame::box_areas;
use super::scroll::{WHEEL_STEP, moved};

/// The window a second Ctrl-C quits in, and a second Esc clears the composer in.
const PAIR_WINDOW: Duration = Duration::from_millis(500);

/// What a plain send with no chat open is refused with.
pub const NO_CHAT: &str = "no chat is open; press ctrl+s to pick a chat";

fn control(key: &KeyEvent, c: char) -> bool {
    key.code == KeyCode::Char(c)
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

fn plain(key: &KeyEvent, code: KeyCode) -> bool {
    key.code == code && key.modifiers.is_empty()
}

/// The byte of `text` drawn at `column`: the start of the character covering it, or the end.
fn byte_at(text: &str, column: usize) -> usize {
    let mut taken = 0;
    for (at, c) in text.char_indices() {
        taken += char_width(c);
        if taken > column {
            return at;
        }
    }
    text.len()
}

/// The byte of `text` ending the character drawn at `column`, or the end.
fn byte_after(text: &str, column: usize) -> usize {
    let mut taken = 0;
    for (at, c) in text.char_indices() {
        if taken >= column {
            return at;
        }
        taken += char_width(c);
    }
    text.len()
}

/// Where a word delete before the cursor stops in `before`, the cursor's line up to it, when the
/// word there begins with a slash: at the slash starting its last segment, so a press takes back
/// one segment, and just after a slash that slash too.
fn slash_segment(before: &str) -> Option<usize> {
    let end = before.trim_end().len();
    let start = before[..end]
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    let word = &before[start..end];
    if !word.starts_with('/') {
        return None;
    }
    let word = word.strip_suffix('/').unwrap_or(word);
    Some(start + word.rfind('/').map_or(0, |i| i + 1))
}

impl App {
    /// Take `event` from the terminal.
    pub fn handle_input(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) if !self.too_small() => {
                self.notice = None;
                self.paste(&text);
            }
            _ => {}
        }
    }

    /// Take `key`: the terminal's answer to a paste first, then, unless the terminal is too
    /// small, the quit prompt, a selection, the search prompt, the box, the dock, what
    /// is docked while it has focus, an in-place edit while the transcript has it, the global
    /// chords, and the focused region, the first that takes it.
    pub fn handle_key(&mut self, key: KeyEvent) {
        if self.capture_key(&key) || self.too_small() {
            return;
        }
        self.notice = None;
        if self.quit_prompt.is_some() {
            return self.quit_prompt_key(key);
        }
        if self.selection_key(&key) {
            return;
        }
        if self.search.is_some() {
            return self.search_key(key);
        }
        if !self.boxes.is_empty() {
            if control(&key, 'v') && self.box_takes_text() {
                return self.paste_key();
            }
            return self.box_key(key);
        }
        if self.focus == Focus::Composer && self.dock.is_some() && self.dock_key(&key) {
            return;
        }
        if self.focus == Focus::Prompt && self.docked.is_some() && self.docked_key(&key) {
            return;
        }
        if self.focus == Focus::Transcript && self.edit_key(&key) {
            return;
        }
        if control(&key, 'c') {
            return self.quit_key();
        }
        if control(&key, 'v') {
            return self.paste_key();
        }
        if control(&key, 's') {
            return self.open_picker();
        }
        if control(&key, 'p') {
            return self.request_model_picker();
        }
        if key.code == KeyCode::Char('h') && key.modifiers == KeyModifiers::ALT {
            return self.open_history_dock();
        }
        if control(&key, 'o') {
            if let Some(chat) = &mut self.chat {
                chat.toggle_reasoning(self.ui.reasoning_display);
            }
            return;
        }
        let chord = key.modifiers == KeyModifiers::CONTROL;
        let shift = key.modifiers == KeyModifiers::SHIFT;
        match key.code {
            KeyCode::Up if chord => return self.step_focus(-1),
            KeyCode::Down if chord => return self.step_focus(1),
            KeyCode::Esc if key.modifiers.is_empty() => return self.escape(),
            KeyCode::PageUp | KeyCode::PageDown if key.modifiers.is_empty() => {
                return self.page(key);
            }
            KeyCode::Up | KeyCode::Down if shift && self.focus != Focus::Composer => {
                if self.focus == Focus::Transcript {
                    self.shift_mark(if key.code == KeyCode::Up { -1 } else { 1 });
                }
                return;
            }
            KeyCode::Home | KeyCode::End if chord => {
                let first = key.code == KeyCode::Home;
                if self.focus == Focus::Prompt && self.docked_prompt() {
                    let rows = if first { isize::MIN } else { isize::MAX };
                    return self.scroll_prompt(rows);
                }
                return self.jump_end(first);
            }
            _ => {}
        }
        match self.focus {
            Focus::Transcript => self.transcript_key(key),
            Focus::Prompt => {}
            Focus::Composer => self.composer_key(key),
        }
    }

    /// A key of the terminal's answer to a Ctrl-V the clipboard tool could not serve: its
    /// escape arrives as keys, `Alt-]` opening it and `Ctrl-G` or `Alt-\` closing it.
    fn capture_key(&mut self, key: &KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match self.capture.take() {
            Some(Capture::Asked) if alt && key.code == KeyCode::Char(']') => {
                self.capture = Some(Capture::Arriving(String::new()));
                true
            }
            Some(Capture::Arriving(reply))
                if control(key, 'g') || (alt && key.code == KeyCode::Char('\\')) =>
            {
                if let Some(text) = clipboard::answer(&reply) {
                    self.paste(&text);
                }
                true
            }
            Some(Capture::Arriving(mut reply)) => match key.code {
                KeyCode::Char(c) if !alt && !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    reply.push(c);
                    self.capture = Some(Capture::Arriving(reply));
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// The quit prompt owns every key while it is docked: `y` quits, `n` and Esc keep the
    /// generation running.
    fn quit_prompt_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') if key.modifiers.is_empty() => self.quit = true,
            KeyCode::Char('n') | KeyCode::Esc if key.modifiers.is_empty() => {
                if let Some(back) = self.quit_prompt.take() {
                    // What was docked under the question and resolved meanwhile has no focus to
                    // go back to.
                    let back = if back == Focus::Prompt && self.docked.is_none() {
                        self.docked_return
                    } else {
                        back
                    };
                    self.set_focus(back);
                }
            }
            _ => {}
        }
    }

    /// Whether a selection stands: on the transcript, or in the composer.
    pub fn has_selection(&self) -> bool {
        self.selection.on || self.composer.editor.selection().is_some()
    }

    /// The selected text: the transcript's as it was said rather than as it wrapped, else the
    /// composer's.
    pub fn selected_text(&self) -> Option<String> {
        if self.selection.on {
            return Some(self.transcript_text());
        }
        self.composer.editor.selected_text().map(str::to_owned)
    }

    /// The transcript's text between the selection's ends: each text the rows show sliced from
    /// the first selected cell to the last, the texts joined by a blank line.
    fn transcript_text(&self) -> String {
        let (start, end) = self.selection_bounds();
        let rows = &self.transcript.rows;
        let mut slices: Vec<(usize, usize, usize)> = Vec::new();
        for (index, row) in rows.rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
            let Some(source) = &row.source else {
                continue;
            };
            let (from, to) = match &source.rendered {
                None => {
                    let text = &rows.texts[source.text][source.range.clone()];
                    let from = if index == start.0 {
                        byte_at(text, start.1.saturating_sub(source.indent))
                    } else {
                        0
                    };
                    let to = if index == end.0 {
                        byte_after(text, (end.1 + 1).saturating_sub(source.indent))
                    } else {
                        text.len()
                    };
                    (source.range.start + from, source.range.start + to.max(from))
                }
                Some(rendered) => {
                    let range = &source.range;
                    let from = match start.1.checked_sub(source.indent) {
                        Some(column) if index == start.0 => {
                            rendered.at(column).map_or(range.end, |said| said.start)
                        }
                        _ => range.start,
                    };
                    let to = match end.1.checked_sub(source.indent) {
                        _ if index != end.0 => range.end,
                        Some(column) => rendered.at(column).map_or(range.end, |said| said.end),
                        None => range.start,
                    };
                    (from, to.max(from))
                }
            };
            match slices.last_mut() {
                Some((text, _, last)) if *text == source.text => *last = (*last).max(to),
                _ => slices.push((source.text, from, to)),
            }
        }
        slices
            .iter()
            .filter_map(|&(text, from, to)| rows.texts[text].get(from..to))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Take the selection down.
    fn clear_selection(&mut self) {
        self.selection = Selection::default();
        self.composer.editor.clear_selection();
    }

    /// Copy the selection through the terminal, and take it down.
    fn copy(&mut self) {
        if let Some(text) = self.selected_text() {
            self.output.push(clipboard::copy(&text));
        }
        self.clear_selection();
    }

    /// A key a selection answers first: Ctrl-C and Ctrl-Shift-C copy it, Ctrl-X cuts the
    /// composer's with the composer focused, and Esc takes it down.
    fn selection_key(&mut self, key: &KeyEvent) -> bool {
        if !self.has_selection() {
            return false;
        }
        if control(key, 'c') || control(key, 'C') {
            self.copy();
            return true;
        }
        if control(key, 'x') && self.focus == Focus::Composer {
            if let Some(text) = self.composer.editor.selected_text().map(str::to_owned) {
                self.output.push(clipboard::copy(&text));
                self.composer.edit(EditKind::Other, |editor| {
                    editor.delete_selection();
                });
                self.selection = Selection::default();
                self.derive_dock();
                return true;
            }
            return false;
        }
        if plain(key, KeyCode::Esc) && self.search.is_none() {
            self.clear_selection();
            return true;
        }
        false
    }

    /// A key for the top box, which owns every key.
    fn box_key(&mut self, key: KeyEvent) {
        let visible = usize::from(box_areas(self.frame_area()).2.height);
        let command = match self.boxes.last_mut() {
            Some(Surface::Keys(offset)) => match key.code {
                KeyCode::Esc => Command::Back,
                KeyCode::Up => {
                    *offset = offset.saturating_sub(1);
                    Command::None
                }
                KeyCode::Down => {
                    *offset += 1;
                    Command::None
                }
                KeyCode::PageUp => {
                    *offset = offset.saturating_sub(visible.max(1));
                    Command::None
                }
                KeyCode::PageDown => {
                    *offset += visible.max(1);
                    Command::None
                }
                _ => Command::None,
            },
            Some(Surface::Settings(settings)) => settings.handle_key(key, visible),
            Some(Surface::Library(library)) => library.handle_key(key, visible),
            Some(Surface::Inspector(inspector)) => inspector.handle_key(key, visible),
            Some(Surface::Itemization(itemization)) => itemization.handle_key(key, visible),
            Some(Surface::Picker(picker)) => picker.handle_key(key, visible),
            Some(Surface::Tree(tree)) => tree.handle_key(key, visible),
            None => Command::None,
        };
        self.run(command);
    }

    /// The screen's area.
    fn frame_area(&self) -> Rect {
        Rect::new(0, 0, self.size.0, self.size.1)
    }

    /// A key the dock answers ahead of the composer: the arrows move, the page keys scroll, Tab
    /// takes the highlighted row, Enter takes it, and Esc closes the dock. A command taken by
    /// Enter is sent, an argument's values offered untouched sending the command as typed; a
    /// history entry is put in the composer, Tab keeping the dock up and Enter closing it; a
    /// model is set on the chat by Enter alone, the composer emptied and the dock closed.
    fn dock_key(&mut self, key: &KeyEvent) -> bool {
        let visible = usize::from(self.layout.dock).max(1);
        let Some(dock) = &mut self.dock else {
            return false;
        };
        if !key.modifiers.is_empty() {
            return false;
        }
        match key.code {
            KeyCode::Up => dock.step(-1, visible),
            KeyCode::Down => dock.step(1, visible),
            KeyCode::PageUp => dock.scroll(-(visible as isize), visible),
            KeyCode::PageDown => dock.scroll(visible as isize, visible),
            KeyCode::Tab if dock.is_models() => {}
            KeyCode::Tab => {
                let text = match dock.source {
                    Source::History => dock.rows[dock.cursor].value.clone(),
                    _ => dock.accepted(),
                };
                self.put_composer(text);
                self.derive_dock();
            }
            KeyCode::Enter => match dock.source {
                Source::Commands => {
                    if !dock.untouched() {
                        let text = dock.accepted();
                        self.put_composer(text);
                    }
                    self.dock = None;
                    self.submit();
                }
                Source::History => {
                    let text = dock.rows[dock.cursor].value.clone();
                    self.dock = None;
                    self.put_composer(text);
                }
                Source::Models(..) => {
                    let model = dock.rows.get(dock.cursor).map(|row| row.value.clone());
                    self.dock = None;
                    if let Some(model) = model {
                        self.put_composer(String::new());
                        let action = Action::Set(Target::Connection("model"), model.into());
                        self.perform(action);
                    }
                }
            },
            KeyCode::Esc => self.dock = None,
            _ => return false,
        }
        true
    }

    /// Put `text` in the composer in place of what it holds, the cursor at its end, as a step.
    fn put_composer(&mut self, text: String) {
        self.composer.edit(EditKind::Other, |editor| {
            let end = text.len();
            editor.set(text, end);
        });
    }

    /// The dock the composer's text calls for after an edit, opened only where there is room:
    /// the history or the models narrowed by it while either is up, else the commands.
    fn derive_dock(&mut self) {
        let open = self.dock.is_some();
        let temporary = self.chat.as_ref().is_some_and(|chat| chat.view.temporary);
        let inspector = self.chat.as_ref().is_some_and(|chat| chat.inspector);
        let source = self.dock.take().map(|dock| dock.source);
        let text = self.composer.text();
        self.dock = match source {
            Some(Source::History) => Dock::history(&self.history, text, self.wall_now()),
            Some(Source::Models(models, current)) => Some(Dock::models(models, current, text)),
            _ => Dock::derive(text, temporary, inspector),
        };
        if !open && self.dock_room() == 0 {
            self.dock = None;
        }
    }

    /// Alt-H with the composer focused: the history dock, narrowed by the composer's text, the
    /// history read again first, since another Ashyo may have sent since; nothing when it is up
    /// already, when there is no room, or when no entry holds the text.
    fn open_history_dock(&mut self) {
        if self.focus != Focus::Composer
            || self.dock.as_ref().is_some_and(Dock::is_history)
            || self.dock_room() == 0
        {
            return;
        }
        match self.runtime.history().read() {
            Ok(history) => self.history = history,
            Err(e) => self.history_failure(e.to_string()),
        }
        let text = self.composer.text();
        if let Some(dock) = Dock::history(&self.history, text, self.wall_now()) {
            self.dock = Some(dock);
        }
    }

    /// Ctrl-P, a bare `/model` by chord: only from an empty focused composer, a draft being
    /// what the picker would take as its filter.
    fn request_model_picker(&mut self) {
        if self.focus == Focus::Composer && self.composer.text().trim().is_empty() {
            self.open_model_picker();
        }
    }

    /// The model picker on the shown chat's connection, refused with no chat shown; a listing
    /// that fails is reported.
    fn open_model_picker(&mut self) {
        let Some(chat) = &self.chat else {
            return self.show(Report::Notice(NO_CHAT.to_owned()));
        };
        let (id, current) = (chat.id.clone(), chat.status.model.clone());
        let models = match (self.list_models)(&self.runtime, Listing::Chat(&id)) {
            Ok(models) => models,
            Err(e) => return self.fail(e.to_string()),
        };
        if self.dock_room() > 0 {
            self.dock = Some(Dock::models(models, current, self.composer.text()));
        }
    }

    /// Up or down with the composer focused, walking the input history where recall is what
    /// they mean: from an empty composer, or one holding the entry last recalled, unedited. Up
    /// recalls the next older entry, taken and doing nothing at the oldest; down the next newer,
    /// and past the newest empties the composer. Returns whether the key was taken.
    fn history_key(&mut self, up: bool) -> bool {
        if (self.recall.as_ref()).is_some_and(|(index, _)| *index >= self.history.len()) {
            self.recall = None;
        }
        let text = self.composer.text();
        if !(self.recall.as_ref()).is_some_and(|(_, recalled)| recalled == text) {
            self.recall = None;
            if !text.is_empty() {
                return false;
            }
        }
        let index = self.recall.as_ref().map(|(index, _)| *index);
        match (up, index) {
            (true, _) => {
                let next = index.map_or(0, |index| index + 1);
                if next >= self.history.len() {
                    return index.is_some();
                }
                self.recall_entry(next);
            }
            (false, None) => return false,
            (false, Some(0)) => {
                self.recall = None;
                self.put_composer(String::new());
            }
            (false, Some(index)) => self.recall_entry(index - 1),
        }
        true
    }

    /// Put the history's entry at `index` in the composer, whole, as a step, the dock closed.
    fn recall_entry(&mut self, index: usize) {
        let text = self.history[index].text.clone();
        self.dock = None;
        self.put_composer(text.clone());
        self.recall = Some((index, text));
    }

    /// Record `text`, sent from the composer, in the input history, ending any walk; the list
    /// the file reads back replaces the one held, and when the file cannot be written the text
    /// goes at the top of the one held.
    fn record_input(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.recall = None;
        let at = self.wall_now();
        match self.runtime.history().append(text, at, HISTORY_LIMIT) {
            Ok(history) => self.history = history,
            Err(e) => {
                self.history.retain(|entry| entry.text != text);
                let text = text.to_owned();
                self.history.insert(0, HistoryEntry { text, at });
                self.history.truncate(HISTORY_LIMIT);
                self.history_failure(e.to_string());
            }
        }
    }

    /// Ctrl-C: a first press arms the pair, and a second within its window quits.
    fn quit_key(&mut self) {
        let now = self.now();
        match self.quit_armed.take() {
            Some(armed) if now.saturating_duration_since(armed) <= PAIR_WINDOW => {
                self.request_quit();
            }
            _ => self.quit_armed = Some(now),
        }
    }

    /// Quit, or while a generation runs in any open chat, dock the prompt asking first.
    fn request_quit(&mut self) {
        if !self.streaming() {
            self.quit = true;
            return;
        }
        if self.quit_prompt.is_none() {
            self.quit_prompt = Some(self.focus);
            self.prompt_offset = 0;
            self.set_focus(Focus::Prompt);
        }
    }

    /// Ctrl-V: the clipboard tool's text into the composer, else ask the terminal for it.
    pub fn paste_key(&mut self) {
        match (self.read_clipboard)() {
            Ok(text) => self.paste(&text),
            Err(_) => {
                self.output.push(clipboard::QUERY.to_owned());
                self.capture = Some(Capture::Asked);
            }
        }
    }

    /// Whether the settings or the library box is up taking text: a value edited in its row, a
    /// name or a path it asks for, or the models' filter.
    fn box_takes_text(&self) -> bool {
        match self.boxes.last() {
            Some(Surface::Settings(settings)) => settings.takes_text(),
            Some(Surface::Library(library)) => library.takes_text(),
            _ => false,
        }
    }

    /// Put `text` where typing goes: what the settings or the library box takes text in, the
    /// search prompt while it is open, else the composer, in place of its selection, the
    /// composer focused. Nothing else lands while a box is up.
    pub fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) => return settings.paste(text),
            Some(Surface::Library(library)) => return library.paste(text),
            Some(_) => return,
            None => {}
        }
        if let Some(editor) = &mut self.search {
            editor.insert_str(&text.replace(['\r', '\n'], " "));
            return;
        }
        if self.quit_prompt.is_some() {
            return;
        }
        self.set_focus(Focus::Composer);
        self.composer
            .edit(EditKind::Other, |editor| editor.insert_str(text));
        self.derive_dock();
    }

    /// Move the focus a region up or down, stopping at either end; the docked prompt is a region
    /// only while it is docked.
    fn step_focus(&mut self, delta: isize) {
        let mut order = vec![Focus::Transcript];
        if self.docked_prompt() {
            order.push(Focus::Prompt);
        }
        order.push(Focus::Composer);
        let at = order
            .iter()
            .position(|&focus| focus == self.focus)
            .unwrap_or(order.len() - 1);
        let to = at.saturating_add_signed(delta).min(order.len() - 1);
        self.set_focus(order[to]);
    }

    pub fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
    }

    /// Whether anything is docked between the transcript and the composer: the quit prompt, or
    /// what a message docked.
    pub fn docked_prompt(&self) -> bool {
        self.quit_prompt.is_some() || self.docked.is_some()
    }

    /// Esc, with nothing ahead of it to close: the selection mode, then stopping the generation;
    /// with nothing to stop, the turn tree on an empty composer, and two presses within the
    /// window clearing one holding text.
    fn escape(&mut self) {
        if let Some(chat) = &mut self.chat
            && chat.selecting.is_some()
        {
            chat.selecting = None;
            return;
        }
        if self.live().is_some() {
            return self.perform(Action::Stop);
        }
        if self.composer.text().is_empty() {
            self.esc_armed = None;
            return self.open_tree();
        }
        let now = self.now();
        match self.esc_armed.take() {
            Some(armed) if now.saturating_duration_since(armed) <= PAIR_WINDOW => {
                if !self.composer.text().is_empty() {
                    self.dock = None;
                    self.composer.edit(EditKind::Other, |editor| {
                        editor.take();
                    });
                }
            }
            _ => self.esc_armed = Some(now),
        }
    }

    /// PageUp or PageDown: the docked prompt focused scrolls it, the composer focused scrolls it
    /// once it holds more than it shows, and anything else the transcript.
    fn page(&mut self, key: KeyEvent) {
        let up = key.code == KeyCode::PageUp;
        let rows = |visible: u16| {
            let rows = visible.max(1) as isize;
            if up { -rows } else { rows }
        };
        match self.focus {
            Focus::Prompt => self.scroll_prompt(rows(self.layout.prompt_content)),
            Focus::Composer if self.composer_overflows() => {
                self.scroll_composer(rows(self.layout.body));
            }
            _ => self.scroll_transcript(rows(self.layout.transcript)),
        }
    }

    pub fn scroll_transcript(&mut self, rows: isize) {
        let visible = usize::from(self.layout.transcript);
        let total = self.transcript.rows.rows.len();
        let view = &mut self.transcript;
        view.offset = moved(view.offset, rows, visible, total);
        view.pinned = view.offset >= total.saturating_sub(visible);
    }

    pub fn scroll_prompt(&mut self, rows: isize) {
        let visible = usize::from(self.layout.prompt_content);
        let total = self.prompt_lines().len();
        self.prompt_offset = moved(self.prompt_offset, rows, visible, total);
    }

    fn composer_overflows(&self) -> bool {
        self.composer.editor.rows(self.text_width()) > usize::from(self.layout.body)
    }

    /// Scroll the composer's window by `rows`, the cursor moved to the window's first row going
    /// up and its last going down; nothing when the window cannot move.
    fn scroll_composer(&mut self, rows: isize) {
        let width = self.text_width();
        let visible = usize::from(self.layout.body);
        let total = self.composer.editor.rows(width);
        let offset = self.composer_offset;
        let target = moved(offset, rows, visible, total);
        if target == offset {
            return;
        }
        let row = if rows > 0 {
            target + visible - 1
        } else {
            target
        };
        let (_, column) = self
            .composer
            .editor
            .place(width, self.composer.editor.cursor());
        let at = self
            .composer
            .editor
            .position(width, row.min(total - 1), column);
        let text = self.composer.text().to_owned();
        self.composer.editor.set(text, at);
        self.composer_offset = target;
    }

    /// A key with the composer focused: Enter sends, Ctrl-U and Ctrl-R undo and redo, up and
    /// down walk the input history, the chat answers left and right on an empty composer, a
    /// word delete in a command stops at its slash, and every other key edits.
    fn composer_key(&mut self, key: KeyEvent) {
        if self
            .chat
            .as_ref()
            .is_some_and(|chat| chat.selecting.is_some())
        {
            return;
        }
        if plain(&key, KeyCode::Enter) {
            return self.submit();
        }
        if control(&key, 'u') || control(&key, 'r') {
            if key.code == KeyCode::Char('u') {
                self.composer.undo();
            } else {
                self.composer.redo();
            }
            return self.derive_dock();
        }
        let arrow = plain(&key, KeyCode::Up) || plain(&key, KeyCode::Down);
        if arrow && self.history_key(key.code == KeyCode::Up) {
            return;
        }
        if let Some(command) =
            (self.chat.as_ref()).and_then(|chat| chat.composer_key(key, self.composer.text()))
        {
            return self.run(command);
        }
        let word_back = key.code == KeyCode::Backspace
            && (key.modifiers == KeyModifiers::CONTROL || key.modifiers == KeyModifiers::ALT);
        let editor = &self.composer.editor;
        if word_back && editor.selection().is_none() {
            let line = editor.text()[..editor.cursor()]
                .rfind('\n')
                .map_or(0, |i| i + 1);
            let cursor = editor.cursor();
            if let Some(stop) = slash_segment(&editor.text()[line..cursor]) {
                self.composer.edit(EditKind::Delete, |editor| {
                    editor.begin_selection(line + stop);
                    editor.extend_selection(cursor);
                    editor.delete_selection();
                });
                return self.derive_dock();
            }
        }
        let before = self.composer.text().to_owned();
        self.composer.handle_key(key);
        if self.composer.text() != before || self.dock.is_some() {
            self.derive_dock();
        }
    }

    fn submit(&mut self) {
        self.dock = None;
        let text = self.composer.text().trim().to_owned();
        if text.starts_with('/') || self.live().is_none() {
            self.record_input(&text);
        }
        if text.starts_with('/') {
            self.composer.take();
            let name = text.split_whitespace().next().unwrap_or_default();
            let argument = text[name.len()..].trim();
            let usage = |usage: &str| Report::Notice(format!("usage: {usage}"));
            let (open, temporary) = match &self.chat {
                Some(chat) => (true, chat.view.temporary),
                None => (false, false),
            };
            return match name {
                RENAME | CLOSE | MODEL | DELETE | INSPECTOR | TREE if !open => {
                    self.show(Report::Notice(NO_CHAT.to_owned()));
                }
                KEYS if text == KEYS => self.boxes.push(Surface::Keys(0)),
                TREE if argument.is_empty() => self.open_tree(),
                TREE => self.show(usage(TREE)),
                QUIT if text == QUIT => self.request_quit(),
                SETTINGS if text == SETTINGS => self.perform(Action::OpenSettings),
                LIBRARY if text == LIBRARY => self.perform(Action::OpenLibrary),
                CHAT if argument.is_empty() => self.open_picker(),
                CHAT if argument == TEMP => self.perform(Action::CreateTemporaryChat),
                CHAT => self.show(usage("/chat [temp]")),
                NEW if argument.is_empty() => self.perform(Action::CreateChat(None)),
                NEW => self.show(usage(NEW)),
                CLOSE if argument.is_empty() => self.perform(Action::CloseChat),
                CLOSE => self.show(usage(CLOSE)),
                MODEL if argument.is_empty() => self.open_model_picker(),
                MODEL if argument.split_whitespace().nth(1).is_some() => {
                    self.show(usage("/model <id>"));
                }
                MODEL => {
                    let model = Value::String(argument.to_owned());
                    self.perform(Action::Set(Target::Connection("model"), model));
                }
                DELETE if argument.is_empty() => self.start_selecting(),
                DELETE => self.show(usage(DELETE)),
                INSPECTOR if argument.is_empty() => {
                    if let Some(chat) = &mut self.chat {
                        chat.inspector = !chat.inspector;
                    }
                }
                INSPECTOR => self.show(usage(INSPECTOR)),
                RENAME if temporary => {}
                RENAME => self.perform(Action::RenameChat(argument.to_owned())),
                _ => self.show(Report::Notice(format!("unknown command {name}"))),
            };
        }
        let enter = KeyEvent::from(KeyCode::Enter);
        match (self.chat.as_ref()).and_then(|chat| chat.composer_key(enter, self.composer.text())) {
            Some(command) => self.run(command),
            None if !text.is_empty() => {
                self.composer.take();
                self.show(Report::Notice(NO_CHAT.to_owned()));
            }
            None => {}
        }
    }

    /// Take a mouse event: the wheel scrolls what is under the pointer, a left click focuses the
    /// region under it and starts a selection, a drag extends it, and the release ends it.
    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.too_small() {
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp => self.wheel(x, y, -WHEEL_STEP),
            MouseEventKind::ScrollDown => self.wheel(x, y, WHEEL_STEP),
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                self.click(x, y);
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(x, y),
            MouseEventKind::Up(MouseButton::Left) => self.release(),
            _ => {}
        }
    }

    /// The wheel at `x`, `y`: a box scrolls whatever the pointer is over, the settings the list
    /// under it; else the dock, the docked prompt, the composer, or anything else the
    /// transcript, by the region under it.
    fn wheel(&mut self, x: u16, y: u16, rows: isize) {
        let window = box_areas(self.frame_area()).2;
        let visible = usize::from(window.height);
        if let Some(surface) = self.boxes.last_mut() {
            match surface {
                Surface::Keys(offset) => *offset = offset.saturating_add_signed(rows),
                Surface::Settings(settings) => settings.wheel(x, y, rows, window),
                Surface::Library(library) => library.wheel(x, y, rows, window),
                Surface::Picker(picker) => picker.scroll(rows, visible),
                Surface::Tree(tree) => tree.scroll(rows, visible),
                _ => {
                    let code = if rows < 0 { KeyCode::Up } else { KeyCode::Down };
                    for _ in 0..rows.unsigned_abs() {
                        self.box_key(KeyEvent::from(code));
                    }
                }
            }
            return;
        }
        let layout = self.layout;
        if let Some(dock) = &mut self.dock
            && (layout.dock_top()..layout.status_top()).contains(&y)
        {
            return dock.scroll(rows, usize::from(layout.dock));
        }
        if self.docked_prompt() && (layout.prompt_top()..layout.composer_top()).contains(&y) {
            return self.scroll_prompt(rows);
        }
        if (layout.composer_top()..layout.dock_top()).contains(&y) {
            return self.scroll_composer(rows);
        }
        self.scroll_transcript(rows);
    }

    /// The transcript's cell under the pointer at `x`, `y`: a row of the whole transcript and a
    /// column past its gutter.
    fn transcript_cell(&self, x: u16, y: u16) -> (usize, usize) {
        let total = self.transcript.rows.rows.len();
        let row = (self.transcript.offset + usize::from(y)).min(total.saturating_sub(1));
        (row, usize::from(x.saturating_sub(2)))
    }

    /// The composer's byte under the pointer at `x`, `y`.
    fn composer_byte(&self, x: u16, y: u16) -> usize {
        let top = self.layout.composer_top() + 1;
        let row = self.composer_offset + usize::from(y.saturating_sub(top));
        let column = usize::from(x.saturating_sub(2));
        self.composer
            .editor
            .position(self.text_width(), row, column)
    }

    /// A left click at `x`, `y`: it takes any selection down and focuses the region under it,
    /// starting a selection on the transcript's drawn rows or the composer's text; the activity
    /// row focuses the transcript and selects nothing. Nothing while a box is up.
    fn click(&mut self, x: u16, y: u16) {
        if !self.boxes.is_empty() {
            return;
        }
        self.clear_selection();
        self.drag = None;
        let layout = self.layout;
        if y < layout.prompt_top() {
            self.set_focus(Focus::Transcript);
            if self.chat.is_some() && y < layout.transcript {
                let cell = self.transcript_cell(x, y);
                self.selection = Selection {
                    anchor: cell,
                    head: cell,
                    on: false,
                };
                self.drag = Some(Drag::Transcript);
            }
        } else if y < layout.composer_top() {
            self.set_focus(Focus::Prompt);
        } else if y < layout.status_top() {
            self.set_focus(Focus::Composer);
            let top = layout.composer_top() + 1;
            if (top..top + layout.body).contains(&y) {
                let at = self.composer_byte(x, y);
                self.composer.editor.begin_selection(at);
                self.drag = Some(Drag::Composer);
            }
        }
    }

    /// A drag to `x`, `y` with the button down: the composer's selection extends, and the
    /// transcript's, which scrolls a row for every motion past its bottom.
    fn drag_to(&mut self, x: u16, y: u16) {
        match self.drag {
            Some(Drag::Composer) => {
                let at = self.composer_byte(x, y);
                self.composer.editor.extend_selection(at);
            }
            Some(Drag::Transcript) => {
                let bottom = self.layout.transcript;
                let y = if y >= bottom {
                    self.scroll_transcript(1);
                    bottom.saturating_sub(1)
                } else {
                    y
                };
                self.selection.head = self.transcript_cell(x, y);
            }
            None => {}
        }
    }

    /// The button released: a transcript selection stands if it moved off the cell it began
    /// on, a release there being a click.
    fn release(&mut self) {
        if self.drag.take() == Some(Drag::Transcript) {
            self.selection.on = self.selection.anchor != self.selection.head;
        }
    }
}
