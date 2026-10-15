use std::time::Duration;

use ashyo::chat::Role;
use ashyo::runtime::{HISTORY_LIMIT, HistoryEntry};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use serde_json::Value;

use super::app::{
    Action, App, Capture, Command, Drag, End, Failure, Focus, Generate, Input, Listing, Selection, Surface,
};
use super::chat::{Chat, Rows};
use super::clipboard;
use super::commands::{
    CHAT, CLOSE, COMMANDS, DELETE, DISABLE, ENABLE, INSPECTOR, LIBRARY, MODEL, NEW, QUIT, RENAME, SEND, SENDAS,
    SETTINGS, SYS, SYSGEN, TEMP, TREE, Unnumbered, lookup, message_numbers,
};
use super::completion::{Dock, Source};
use super::editor::{EditKind, line_breaks};
use super::field::Target;
use super::format::{self, clusters};
use super::markdown::Fenced;
use super::scroll::{WHEEL_STEP, moved};

const PAIR_WINDOW: Duration = Duration::from_millis(500);

pub const NO_CHAT: &str = "no chat is open; press ctrl+s to pick a chat";

pub const OPENING: &str = "the chat is still opening";

pub const SAVING: &str = "the chat is still saving; try again in a moment";

fn control(key: &KeyEvent, c: char) -> bool {
    key.code == KeyCode::Char(c)
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

fn plain(key: &KeyEvent, code: KeyCode) -> bool {
    key.code == code && key.modifiers.is_empty()
}

fn byte_at(text: &str, column: usize) -> usize {
    let mut taken = 0;
    for (cluster, cluster_width) in clusters(text) {
        taken += cluster_width;
        if taken > column {
            return cluster.start;
        }
    }
    text.len()
}

fn byte_after(text: &str, column: usize) -> usize {
    let mut taken = 0;
    for (cluster, cluster_width) in clusters(text) {
        if taken >= column {
            return cluster.start;
        }
        taken += cluster_width;
    }
    text.len()
}

fn fenced(text: &str, fences: &[Fenced], from: usize, to: usize) -> Option<String> {
    let mut said = text.get(from..to)?.to_owned();
    for fence in fences {
        let (open, code) = (fence.open.end, &fence.code);
        let starts = (open..=code.end).contains(&from);
        let ends = (open + 1..=code.end).contains(&to);
        let whole = starts && from <= code.start && to == code.end;
        if let Some(line) = text.get(fence.open.clone())
            && starts
            && (whole || to > code.end)
        {
            said = format!("{line}\n{said}");
        }
        if let Some(line) = text.get(fence.close.clone())
            && ends
            && (whole || from < open)
        {
            said = format!("{said}\n{line}");
        }
    }
    Some(said)
}

fn needs_chat(text: &str) -> bool {
    if !text.starts_with('/') {
        return !text.is_empty();
    }
    let name = text.split_whitespace().next().unwrap_or_default();
    matches!(name, RENAME | CLOSE | MODEL | DELETE | DISABLE | ENABLE | INSPECTOR | TREE | SEND | SENDAS | SYS | SYSGEN)
}

fn usage_hinted(name: &str) -> Failure {
    let hint = lookup(COMMANDS, name).and_then(|command| command.argument).unwrap_or_default();
    Failure::refusal(format!("usage: {name} {hint}"))
}

fn slash_segment(before: &str) -> Option<usize> {
    let end = before.trim_end().len();
    let start = before[..end].rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let word = &before[start..end];
    if !word.starts_with('/') {
        return None;
    }
    let word = word.strip_suffix('/').unwrap_or(word);
    Some(start + word.rfind('/').map_or(0, |i| i + 1))
}

impl App {
    pub fn handle_input(&mut self, event: Event) {
        if !self.saving.is_empty() {
            return;
        }
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) if !self.too_small() => {
                self.set_notice(None);
                self.paste(&text);
            }
            _ => {}
        }
        self.kept = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        self.kept = None;
        if self.capture_key(&key) || self.too_small() {
            return;
        }
        self.set_notice(None);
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
        if self.focus == Focus::Composer && plain(&key, KeyCode::Esc) && self.refusal.take().is_some() {
            return;
        }
        if self.focus == Focus::Composer && self.dock.is_some() && self.dock_key(&key) {
            return;
        }
        if self.menu.is_some() && !control(&key, 'c') {
            return self.menu_key(key);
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
        match key.code {
            KeyCode::Up if chord => return self.step_focus(-1),
            KeyCode::Down if chord => return self.step_focus(1),
            KeyCode::Esc if key.modifiers.is_empty() => return self.escape(),
            KeyCode::PageUp | KeyCode::PageDown if key.modifiers.is_empty() => {
                return self.page(key);
            }
            KeyCode::Home | KeyCode::End if chord => {
                return self.jump_end(key.code == KeyCode::Home);
            }
            _ => {}
        }
        match self.focus {
            Focus::Transcript => self.transcript_key(key),
            Focus::Prompt => {}
            Focus::Composer => self.composer_key(key),
        }
    }

    fn capture_key(&mut self, key: &KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match self.capture.take() {
            Some(Capture::Asked) if alt && key.code == KeyCode::Char(']') => {
                self.capture = Some(Capture::Arriving(String::new()));
                true
            }
            Some(Capture::Arriving(reply)) if control(key, 'g') || (alt && key.code == KeyCode::Char('\\')) => {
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

    fn quit_prompt_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') if key.modifiers.is_empty() => self.leave(),
            KeyCode::Char('n') | KeyCode::Esc if key.modifiers.is_empty() => {
                if let Some(back) = self.quit_prompt.take() {
                    self.set_focus(back);
                }
            }
            _ => {}
        }
    }

    pub fn has_selection(&self) -> bool {
        if !self.boxes.is_empty() {
            return self.box_text().is_some();
        }
        self.selection.on || self.composer.editor.selection().is_some()
    }

    fn box_text(&self) -> Option<&str> {
        match self.boxes.last() {
            Some(Surface::Itemization(itemization)) => itemization.selected_text(),
            Some(Surface::Settings(settings)) => settings.selected_text(),
            Some(Surface::Library(library)) => library.selected_text(),
            _ => None,
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        if !self.boxes.is_empty() {
            return self.box_text().map(str::to_owned);
        }
        if self.selection.on {
            return Some(self.transcript_text());
        }
        self.composer.editor.selected_text().map(str::to_owned)
    }

    fn transcript_text(&self) -> String {
        let (Some(chat), Some((start, end))) = (&self.chat, self.selection_bounds()) else {
            return String::new();
        };
        let blocks = &self.transcript.blocks;
        let look = self.look();
        let built: Vec<Rows> = (start.0..=end.0).map(|at| chat.block_rows(&blocks.list()[at], &look)).collect();
        let mut slices: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (block, rows) in built.iter().enumerate() {
            for (row, each) in rows.rows.iter().enumerate() {
                let spot = (start.0 + block, row);
                let (first, last) = (spot == (start.0, start.1), spot == (end.0, end.1));
                let Some(source) =
                    each.source.as_ref().filter(|_| ((start.0, start.1)..=(end.0, end.1)).contains(&spot))
                else {
                    continue;
                };
                let (from, to) = match &source.rendered {
                    None => {
                        let text = &rows.texts[source.text][source.range.clone()];
                        let from = if first { byte_at(text, start.2.saturating_sub(source.indent)) } else { 0 };
                        let to =
                            if last { byte_after(text, (end.2 + 1).saturating_sub(source.indent)) } else { text.len() };
                        (source.range.start + from, source.range.start + to.max(from))
                    }
                    Some(rendered) => {
                        let range = &source.range;
                        let from = match start.2.checked_sub(source.indent) {
                            Some(column) if first => rendered.at(column).map_or(range.end, |said| said.start),
                            _ => range.start,
                        };
                        let to = match end.2.checked_sub(source.indent) {
                            _ if !last => range.end,
                            Some(column) => rendered.at(column).map_or(range.end, |said| said.end),
                            None => range.start,
                        };
                        (from, to.max(from))
                    }
                };
                match slices.last_mut() {
                    Some((at, text, _, kept)) if (*at, *text) == (block, source.text) => *kept = (*kept).max(to),
                    _ => slices.push((block, source.text, from, to)),
                }
            }
        }
        (slices.iter())
            .filter_map(|&(block, text, from, to)| {
                fenced(&built[block].texts[text], &built[block].fences[text], from, to)
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn clear_selection(&mut self) {
        match self.boxes.last_mut() {
            Some(Surface::Itemization(itemization)) => itemization.clear(),
            Some(Surface::Settings(settings)) => settings.clear_selection(),
            Some(Surface::Library(library)) => library.clear_selection(),
            Some(_) => {}
            None => {
                self.selection = Selection::default();
                self.composer.editor.clear_selection();
            }
        }
    }

    fn copy(&mut self) {
        if let Some(text) = self.selected_text() {
            self.output.push(clipboard::copy(&text));
        }
        self.clear_selection();
    }

    fn selection_key(&mut self, key: &KeyEvent) -> bool {
        if !self.has_selection() {
            return false;
        }
        if control(key, 'c') || control(key, 'C') {
            self.copy();
            return true;
        }
        let cut = match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) if control(key, 'x') => settings.cut(),
            Some(Surface::Library(library)) if control(key, 'x') => library.cut(),
            _ => None,
        };
        if let Some(text) = cut {
            self.output.push(clipboard::copy(&text));
            return true;
        }
        if control(key, 'x') && self.focus == Focus::Composer && self.boxes.is_empty() {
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

    fn box_key(&mut self, key: KeyEvent) {
        let visible = usize::from(self.box_content().0.height);
        let command = match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) => settings.handle_key(key, visible),
            Some(Surface::Library(library)) => library.handle_key(key, visible),
            Some(Surface::Inspector(inspector)) => inspector.handle_key(key, visible),
            Some(Surface::Itemization(itemization)) => itemization.handle_key(key, visible),
            Some(Surface::Picker(picker)) => picker.handle_key(key, visible),
            Some(Surface::Tree(tree)) => tree.handle_key(key, visible),
            Some(Surface::Files(files)) => files.handle_key(key, visible),
            None => Command::None,
        };
        self.run(command);
    }

    pub fn frame_area(&self) -> Rect {
        Rect::new(0, 0, self.size.0, self.size.1)
    }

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
                Source::Loading(..) => self.dock = None,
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

    fn put_composer(&mut self, text: String) {
        self.composer.edit(EditKind::Other, |editor| {
            let end = text.len();
            editor.set(text, end);
        });
    }

    fn derive_dock(&mut self) {
        let open = self.dock.is_some();
        let temporary = self.chat.as_ref().is_some_and(|chat| chat.view.temporary);
        let inspector = self.chat.as_ref().is_some_and(|chat| chat.inspector);
        let source = self.dock.take().map(|dock| dock.source);
        let text = self.composer.text();
        self.dock = match source {
            Some(Source::History) => Dock::history(&self.history, text, self.wall_now()),
            Some(Source::Models(models, current)) => Some(Dock::models(models, current, text)),
            Some(Source::Loading(request, current)) => Some(Dock::loading(request, current)),
            _ => Dock::derive(text, temporary, inspector),
        };
        if !open && self.dock_room() == 0 {
            self.dock = None;
        }
    }

    fn open_history_dock(&mut self) {
        if self.focus != Focus::Composer || self.dock.as_ref().is_some_and(Dock::is_history) || self.dock_room() == 0 {
            return;
        }
        match self.runtime.history().read() {
            Ok(history) => self.history = history,
            Err(e) => self.history_failure(e),
        }
        let text = self.composer.text();
        if let Some(dock) = Dock::history(&self.history, text, self.wall_now()) {
            self.dock = Some(dock);
        }
    }

    fn request_model_picker(&mut self) {
        if self.focus == Focus::Composer && self.composer.text().trim().is_empty() {
            self.open_model_picker();
        }
    }

    fn open_model_picker(&mut self) {
        let Some(chat) = &self.chat else {
            return self.fail(Failure::refusal(self.no_chat()));
        };
        if self.dock_room() == 0 {
            return;
        }
        let (id, current) = (chat.id.clone(), chat.status.model.clone());
        let request = self.start_listing(Listing::Chat(id));
        self.dock = Some(Dock::loading(request, current));
    }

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

    fn recall_entry(&mut self, index: usize) {
        let text = self.history[index].text.clone();
        self.dock = None;
        self.put_composer(text.clone());
        self.recall = Some((index, text));
    }

    fn record_input(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.recall = None;
        let at = self.wall_now();
        match self.runtime.history().append(text, at, HISTORY_LIMIT) {
            Ok(history) => {
                self.history = history;
                self.history_written();
            }
            Err(e) => {
                self.history.retain(|entry| entry.text != text);
                let text = text.to_owned();
                self.history.insert(0, HistoryEntry { text, at });
                self.history.truncate(HISTORY_LIMIT);
                self.history_failure(e);
            }
        }
    }

    fn quit_key(&mut self) {
        let now = self.now();
        match self.quit_armed.take() {
            Some(armed) if now.saturating_duration_since(armed) <= PAIR_WINDOW => {
                self.request_quit();
            }
            _ => self.quit_armed = Some(now),
        }
    }

    fn request_quit(&mut self) {
        if !self.streaming() {
            self.leave();
            return;
        }
        if self.quit_prompt.is_none() {
            self.quit_prompt = Some(self.focus);
            self.prompt_offset = 0;
            self.set_focus(Focus::Prompt);
        }
    }

    pub fn paste_key(&mut self) {
        match (self.read_clipboard)() {
            Ok(text) => self.paste(&text),
            Err(_) => {
                self.output.push(clipboard::QUERY.to_owned());
                self.capture = Some(Capture::Asked);
            }
        }
    }

    fn box_takes_text(&self) -> bool {
        match self.boxes.last() {
            Some(Surface::Settings(settings)) => settings.takes_text(),
            Some(Surface::Library(library)) => library.takes_text(),
            Some(Surface::Picker(picker)) => picker.takes_text(),
            Some(Surface::Tree(tree)) => tree.takes_text(),
            Some(Surface::Files(files)) => files.takes_text(),
            _ => false,
        }
    }

    pub fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.boxes.last_mut() {
            Some(Surface::Settings(settings)) => return settings.paste(text),
            Some(Surface::Library(library)) => return library.paste(text),
            Some(Surface::Picker(picker)) => return picker.paste(text),
            Some(Surface::Tree(tree)) => {
                tree.paste(text);
                return self.start_searches();
            }
            Some(Surface::Files(files)) => return files.paste(text),
            Some(_) => return,
            None => {}
        }
        if let Some(editor) = &mut self.search {
            editor.insert_str(&text.replace(['\r', '\n'], " "));
            return;
        }
        if self.quit_prompt.is_some() || self.menu.is_some() {
            return;
        }
        let text = line_breaks(text);
        self.set_focus(Focus::Composer);
        self.composer.edit(EditKind::Other, |editor| editor.insert_str(&text));
        self.derive_dock();
    }

    fn step_focus(&mut self, delta: isize) {
        let order = [Focus::Transcript, Focus::Composer];
        let at = order.iter().position(|&focus| focus == self.focus).unwrap_or(order.len() - 1);
        let to = at.saturating_add_signed(delta).min(order.len() - 1);
        self.set_focus(order[to]);
    }

    pub fn set_focus(&mut self, focus: Focus) {
        if focus != self.focus
            && ![focus, self.focus].contains(&Focus::Prompt)
            && let Some(chat) = &mut self.chat
        {
            chat.reset_mark(focus == Focus::Transcript);
        }
        self.focus = focus;
    }

    pub fn docked_prompt(&self) -> bool {
        self.quit_prompt.is_some()
    }

    fn escape(&mut self) {
        if let Some(chat) = self.chat.as_mut().filter(|chat| chat.anchor.is_some()) {
            chat.anchor = None;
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

    fn page(&mut self, key: KeyEvent) {
        let up = key.code == KeyCode::PageUp;
        let rows = |visible: u16| {
            let rows = visible.max(1) as isize;
            if up { -rows } else { rows }
        };
        match self.focus {
            Focus::Composer if self.composer_overflows() => {
                self.scroll_composer(rows(self.layout.body));
            }
            Focus::Transcript
                if self.chat.as_ref().is_some_and(|chat| chat.anchor.is_some() && chat.edit.is_none()) =>
            {
                self.page_mark(up);
            }
            _ => self.scroll_transcript(rows(self.layout.transcript)),
        }
    }

    pub fn scroll_prompt(&mut self, rows: isize) {
        let visible = usize::from(self.layout.prompt_content);
        let total = self.prompt_lines().len();
        self.prompt_offset = moved(self.prompt_offset, rows, visible, total);
    }

    fn composer_overflows(&self) -> bool {
        self.composer.editor.rows(self.text_width()) > usize::from(self.layout.body)
    }

    fn scroll_composer(&mut self, rows: isize) {
        let (width, visible) = (self.text_width(), usize::from(self.layout.body));
        self.composer_offset = self.composer.scroll(self.composer_offset, rows, visible, width);
    }

    fn composer_key(&mut self, key: KeyEvent) {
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
        if let Some(command) = (self.chat.as_ref()).and_then(|chat| chat.composer_key(key, self.composer.text())) {
            return self.run(command);
        }
        let word_back = key.code == KeyCode::Backspace
            && (key.modifiers == KeyModifiers::CONTROL || key.modifiers == KeyModifiers::ALT);
        let editor = &self.composer.editor;
        if word_back && editor.selection().is_none() {
            let line = editor.text()[..editor.cursor()].rfind('\n').map_or(0, |i| i + 1);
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
        self.refusal = None;
        let text = self.composer.text().trim().to_owned();
        if self.chat.is_none() && !self.opening.is_empty() && needs_chat(&text) {
            return self.refuse_command(Failure::refusal(OPENING));
        }
        if self.held(&text) {
            return;
        }
        if text.starts_with('/') || !self.chat.as_ref().is_some_and(Chat::busy) {
            self.record_input(&text);
        }
        if text.starts_with('/') {
            self.composer.take();
            let name = text.split_whitespace().next().unwrap_or_default();
            let argument = text[name.len()..].trim();
            let usage = |usage: &str| Failure::refusal(format!("usage: {usage}"));
            let (open, temporary) = match &self.chat {
                Some(chat) => (true, chat.view.temporary),
                None => (false, false),
            };
            return match name {
                _ if !open && needs_chat(&text) => self.refuse_command(Failure::refusal(NO_CHAT)),
                TREE if argument.is_empty() => self.open_tree(),
                TREE => self.refuse_command(usage(TREE)),
                QUIT if text == QUIT => self.request_quit(),
                SETTINGS if text == SETTINGS => self.command(Action::OpenSettings),
                LIBRARY if text == LIBRARY => self.command(Action::OpenLibrary),
                QUIT | SETTINGS | LIBRARY => self.refuse_command(usage(name)),
                CHAT if argument.is_empty() => self.open_picker(),
                CHAT if argument == TEMP => self.command(Action::CreateTemporaryChat),
                CHAT => self.refuse_command(usage("/chat [temp]")),
                NEW if argument.is_empty() => self.command(Action::CreateChat(None)),
                NEW => self.refuse_command(usage(NEW)),
                CLOSE if argument.is_empty() => self.command(Action::CloseChat),
                CLOSE => self.refuse_command(usage(CLOSE)),
                MODEL if argument.is_empty() => self.open_model_picker(),
                MODEL if argument.split_whitespace().nth(1).is_some() => {
                    self.refuse_command(usage("/model <id>"));
                }
                MODEL => {
                    let model = Value::String(argument.to_owned());
                    self.command(Action::Set(Target::Connection("model"), model));
                }
                DELETE | DISABLE | ENABLE => self.by_number(name, argument),
                INSPECTOR if argument.is_empty() => {
                    if let Some(chat) = &mut self.chat {
                        chat.inspector = !chat.inspector;
                    }
                }
                INSPECTOR => self.refuse_command(usage(INSPECTOR)),
                RENAME if !temporary => self.command(Action::RenameChat(argument.to_owned())),
                SEND | SENDAS | SYS | SYSGEN if argument.is_empty() => self.refuse_command(usage_hinted(name)),
                SEND => self.command(Action::AddMessage(Role::User, argument.to_owned())),
                SENDAS => self.command(Action::AddMessage(Role::Assistant, argument.to_owned())),
                SYS => self.command(Action::AddMessage(Role::System, argument.to_owned())),
                SYSGEN => {
                    let sysgen = Generate::Sysgen(argument.to_owned());
                    if let Some(Command::Do(action)) = self.chat.as_ref().map(|chat| chat.generate(sysgen)) {
                        self.command(action);
                    }
                }
                _ => self.refuse_command(Failure::refusal(format!("unknown command {name}"))),
            };
        }
        let enter = KeyEvent::from(KeyCode::Enter);
        match (self.chat.as_ref()).and_then(|chat| chat.composer_key(enter, self.composer.text())) {
            Some(command) => self.run(command),
            None if !text.is_empty() => {
                self.composer.take();
                self.refuse_command(Failure::refusal(NO_CHAT));
            }
            None => {}
        }
    }

    fn held(&self, text: &str) -> bool {
        let Some(chat) = &self.chat else {
            return false;
        };
        match text.split_whitespace().next().unwrap_or_default() {
            SEND | SENDAS | SYS | SYSGEN | DELETE | DISABLE | ENABLE => chat.busy(),
            TREE => chat.view.loading.is_some(),
            _ => false,
        }
    }

    fn by_number(&mut self, name: &str, argument: &str) {
        let Some(chat) = &self.chat else {
            return;
        };
        let messages: Vec<&str> =
            (chat.turns().iter()).filter(|turn| turn.message.is_some()).map(|turn| turn.id.as_str()).collect();
        let turns = match message_numbers(argument, messages.len()) {
            Ok(numbers) => numbers.into_iter().map(|number| messages[number - 1].to_owned()).collect(),
            Err(Unnumbered::Malformed) => return self.refuse_command(usage_hinted(name)),
            Err(Unnumbered::Missing(number)) => {
                let count = format::count(messages.len(), "message");
                return self.refuse_command(Failure::refusal(format!("no message #{number}; the chat has {count}")));
            }
        };
        self.command(match name {
            DELETE => Action::DeleteTurns(turns),
            _ => Action::SetTurnsEnabled(turns, name == ENABLE),
        });
    }

    fn refuse_command(&mut self, failure: Failure) {
        self.refuse(failure, Some(Input::Command));
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.too_small() || self.menu.is_some() {
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp => self.wheel(x, y, -WHEEL_STEP),
            MouseEventKind::ScrollDown => self.wheel(x, y, WHEEL_STEP),
            MouseEventKind::Down(MouseButton::Left) => {
                self.set_notice(None);
                self.click(x, y);
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(x, y),
            MouseEventKind::Up(MouseButton::Left) => self.release(),
            _ => {}
        }
    }

    fn wheel(&mut self, x: u16, y: u16, rows: isize) {
        let window = self.box_content().0;
        let visible = usize::from(window.height);
        if let Some(surface) = self.boxes.last_mut() {
            match surface {
                Surface::Settings(settings) => settings.wheel(x, y, rows, window),
                Surface::Library(library) => library.wheel(x, y, rows, window),
                Surface::Picker(picker) => picker.scroll(rows, visible),
                Surface::Tree(tree) => tree.scroll(rows, visible),
                Surface::Files(files) => files.scroll(rows, visible),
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
        if self.docked_prompt() && (layout.prompt_top()..layout.refusal_top()).contains(&y) {
            return self.scroll_prompt(rows);
        }
        if (layout.composer_top()..layout.dock_top()).contains(&y) {
            return self.scroll_composer(rows);
        }
        self.scroll_transcript(rows);
    }

    fn transcript_cell(&self, x: u16, y: u16) -> Option<End> {
        let blocks = &self.transcript.blocks;
        let (at, row) = blocks.locate((self.transcript.top + usize::from(y)).min(blocks.total().saturating_sub(1)))?;
        let block = &blocks.list()[at];
        let kept = self
            .kept(usize::from(self.layout.transcript))
            .and_then(|rows| rows.iter().find(|(spot, _)| *spot == (at, row)));
        let placed = match kept {
            Some((_, each)) => each.x,
            None => self.chat.as_ref().and_then(|chat| chat.block_rows(block, &self.look()).rows.get(row)?.x),
        };
        let start = placed.map_or(self.transcript_left(), |x| x as u16);
        Some(End { key: block.key.clone(), at, row, column: usize::from(x.saturating_sub(start)) })
    }

    fn composer_byte(&self, x: u16, y: u16) -> usize {
        let top = self.layout.composer_top() + 1;
        let row = self.composer_offset + usize::from(y.saturating_sub(top));
        let column = usize::from(x.saturating_sub(2));
        self.composer.editor.position(self.text_width(), row, column)
    }

    fn click(&mut self, x: u16, y: u16) {
        let window = self.box_content().0;
        if let Some(surface) = self.boxes.last_mut() {
            self.drag = None;
            let tab_row = y == window.y;
            let command = match surface {
                Surface::Itemization(itemization) => {
                    if itemization.select_at(x, y, window) {
                        self.drag = Some(Drag::Box);
                    }
                    if tab_row { itemization.click_tab(x, window) } else { Command::None }
                }
                Surface::Tree(tree) if tab_row => tree.click_tab(x, window),
                Surface::Settings(settings) => {
                    self.drag = settings.click(x, y).then_some(Drag::Box);
                    Command::None
                }
                Surface::Library(library) => {
                    self.drag = library.click(x, y).then_some(Drag::Box);
                    Command::None
                }
                _ => Command::None,
            };
            return self.run(command);
        }
        self.clear_selection();
        self.drag = None;
        let layout = self.layout;
        if y < layout.prompt_top() {
            let cell = (self.chat.is_some() && y < layout.transcript).then(|| self.transcript_cell(x, y));
            self.set_focus(Focus::Transcript);
            if let Some(cell) = cell {
                self.mark_at(y);
                self.selection = Selection { anchor: cell.clone(), head: cell, on: false };
                self.drag = Some(Drag::Transcript);
            }
        } else if y < layout.refusal_top() {
            self.set_focus(Focus::Prompt);
        } else if (layout.composer_top()..layout.status_top()).contains(&y) {
            self.set_focus(Focus::Composer);
            let top = layout.composer_top() + 1;
            if (top..top + layout.body).contains(&y) {
                let at = self.composer_byte(x, y);
                self.composer.edit(EditKind::Other, |editor| editor.begin_selection(at));
                self.drag = Some(Drag::Composer);
            }
        }
    }

    fn drag_to(&mut self, x: u16, y: u16) {
        match self.drag {
            Some(Drag::Composer) => {
                let at = self.composer_byte(x, y);
                self.composer.edit(EditKind::Other, |editor| editor.extend_selection(at));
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
                self.selection.on = self.selection.anchor != self.selection.head;
            }
            Some(Drag::Box) => {
                let window = self.box_content().0;
                match self.boxes.last_mut() {
                    Some(Surface::Itemization(itemization)) => itemization.extend_to(x, y, window),
                    Some(Surface::Settings(settings)) => settings.drag(x, y),
                    Some(Surface::Library(library)) => library.drag(x, y),
                    _ => {}
                }
            }
            None => {}
        }
    }

    fn release(&mut self) {
        if self.drag.take() == Some(Drag::Transcript) {
            self.selection.on = self.selection.anchor != self.selection.head;
        }
    }
}
