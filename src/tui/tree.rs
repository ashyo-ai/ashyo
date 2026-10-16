use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ashyo::chat::{LABEL_LIMIT, Role, Spot, TreeViewKind, collapse_extra_whitespace};
use ashyo::view::TreeView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::format::{self, clusters, spans_width, width};
use super::frame::Footer;
use super::popup::{Outcome, Popup};
use super::scroll::{MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_window, follow_row, moved};
use super::search::Search;
use super::tabs;
use super::theme::{P, fg};

const ROOT: usize = 0;

const ROOT_LABEL: &str = "chat";

const VIEWS: [(TreeViewKind, &str); 2] = [(TreeViewKind::All, "All"), (TreeViewKind::ActiveBranch, "Active branch")];

const TABS: [(&str, bool); 2] = [(VIEWS[0].1, true), (VIEWS[1].1, true)];

#[cfg(not(test))]
const PATIENCE: Duration = Duration::from_millis(30);

const SEARCHING: &str = "(searching…)";

#[cfg(test)]
thread_local! {
    pub static LAID_TREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static DRAWN_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static LOWERED_TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fold {
    None,
    Closed,
    Open,
}

impl Fold {
    fn glyph(self) -> &'static str {
        match self {
            Fold::None => " ",
            Fold::Closed => "▶",
            Fold::Open => "▼",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeRow {
    node: usize,
    branch: bool,
    rails: Vec<bool>,
    on_path: bool,
    fold: Fold,
}

struct Found {
    rows: Vec<TreeRow>,
    #[cfg(test)]
    spent: (usize, usize),
}

struct Lineage {
    parents: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    order: Vec<usize>,
}

struct Pending {
    request: Option<u64>,
    was: Option<String>,
}

pub struct Tree {
    tree: Arc<TreeView>,
    pub built: (u64, Option<String>),
    pub view: TreeViewKind,
    pub search: Search,
    expanded: HashSet<String>,
    rows: Vec<TreeRow>,
    lowered: Arc<OnceLock<Vec<String>>>,
    lineage: Arc<OnceLock<Lineage>>,
    pub cursor: usize,
    pub offset: usize,
    popup: Option<Popup>,
    labeling: Option<Spot>,
    moved: Option<(String, String)>,
    drawn: Option<(Shape, Vec<Line<'static>>)>,
    searching: Option<Pending>,
    #[cfg(test)]
    pub hold: Arc<std::sync::Mutex<()>>,
}

type Shape = (usize, usize, usize);

impl Tree {
    pub fn new(tree: TreeView, built: (u64, Option<String>)) -> Tree {
        let mut this = Tree {
            view: tree.kind,
            tree: Arc::new(tree),
            built,
            search: Search::default(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            lowered: Arc::default(),
            lineage: Arc::default(),
            cursor: 0,
            offset: 0,
            popup: None,
            labeling: None,
            moved: None,
            drawn: None,
            searching: None,
            #[cfg(test)]
            hold: Arc::default(),
        };
        this.rows = this.laid();
        let leaf = this.leaf();
        this.cursor = this.rows.iter().position(|row| row.node == leaf).unwrap_or(0);
        this.offset = this.cursor;
        this
    }

    pub fn refresh(&mut self, tree: TreeView) {
        if self.tree.turns == tree.turns && self.tree.leaf == tree.leaf {
            return;
        }
        self.narrow(|this| {
            let same = this.tree.turns.iter().map(|turn| &turn.content).eq(tree.turns.iter().map(|turn| &turn.content));
            if !same {
                this.lowered = Arc::default();
            }
            this.lineage = Arc::default();
            this.tree = Arc::new(tree);
        });
    }

    fn spot(&self, node: usize) -> Option<Spot> {
        let turn = &self.tree.turns[node.checked_sub(1)?];
        Some(Spot { turn: turn.id.clone(), via: turn.via.clone() })
    }

    fn key(&self, node: usize) -> String {
        self.spot(node).as_ref().map(key).unwrap_or_default()
    }

    fn content(&self, node: usize) -> &str {
        node.checked_sub(1).map_or("", |i| self.tree.turns[i].content.as_str())
    }

    fn label_of(&self, node: usize) -> Option<&str> {
        node.checked_sub(1).and_then(|i| self.tree.turns[i].label.as_deref())
    }

    fn role(&self, node: usize) -> Option<Role> {
        node.checked_sub(1).and_then(|i| self.tree.turns[i].role)
    }

    fn says(&self, node: usize, words: &[(String, bool)]) -> bool {
        let in_order = |text: &str, lowered: &str| {
            let after = |at: usize, (word, exact): &(String, bool)| {
                (if *exact { text } else { lowered })[at..].find(word.as_str()).map(|found| at + found + word.len())
            };
            words.iter().try_fold(0, after).is_some()
        };
        let texts = node.checked_sub(1).zip(self.lowered.get());
        texts.is_some_and(|(i, lowered)| in_order(&self.tree.turns[i].content, &lowered[i]))
            || self.label_of(node).is_some_and(|label| in_order(label, &lower(label)))
    }

    fn parents(&self) -> Vec<Option<usize>> {
        let index: HashMap<(&str, Option<&str>), usize> = (self.tree.turns.iter().enumerate())
            .map(|(i, turn)| ((turn.id.as_str(), turn.via.as_deref()), i + 1))
            .collect();
        let turns = self.tree.turns.iter().map(|turn| {
            let parent = turn.parent.as_ref().and_then(|spot| index.get(&(spot.turn.as_str(), spot.via.as_deref())));
            Some(parent.copied().unwrap_or(ROOT))
        });
        std::iter::once(None).chain(turns).collect()
    }

    fn leaf(&self) -> usize {
        let shown = |turn: &&ashyo::view::TreeTurnView, leaf: &Spot| turn.id == leaf.turn && turn.via == leaf.via;
        (self.tree.leaf.as_ref())
            .and_then(|leaf| self.tree.turns.iter().position(|turn| shown(&turn, leaf)))
            .map_or(ROOT, |i| i + 1)
    }

    fn lineage(&self) -> &Lineage {
        self.lineage.get_or_init(|| {
            let parents = self.parents();
            let mut children = vec![Vec::new(); parents.len()];
            for (node, parent) in parents.iter().enumerate() {
                if let Some(parent) = parent {
                    children[*parent].push(node);
                }
            }
            let mut order = Vec::with_capacity(parents.len());
            let mut stack = vec![ROOT];
            while let Some(node) = stack.pop() {
                order.push(node);
                stack.extend(children[node].iter().rev());
            }
            Lineage { parents, children, order }
        })
    }

    fn laid(&self) -> Vec<TreeRow> {
        #[cfg(test)]
        LAID_TREES.with(|count| count.set(count.get() + 1));
        let count = self.tree.turns.len() + 1;
        let Lineage { parents, children, order } = self.lineage();
        let leaf = self.leaf();
        let mut on_path = vec![false; count];
        let mut step = Some(leaf);
        while let Some(node) = step.filter(|&node| !on_path[node]) {
            on_path[node] = true;
            step = parents[node];
        }
        let shows = |node: usize| self.view == TreeViewKind::All || on_path[node];
        let exact = |word: &str| word.chars().any(char::is_uppercase);
        let typed = self.search.text().split_whitespace().map(|word| (word, exact(word)));
        let words: Vec<(String, bool)> =
            typed.map(|(word, exact)| (if exact { word.to_owned() } else { lower(word) }, exact)).collect();
        let searching = !words.is_empty();
        let mut said = vec![false; count];
        let mut hit = vec![false; count];
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &node in order.iter().rev() {
            kids[node] = (children[node].iter()).copied().filter(|&child| hit[child]).collect();
            said[node] = shows(node) && (!searching || self.says(node, &words));
            hit[node] = said[node] || !kids[node].is_empty();
        }
        let main = |node: usize| {
            if node == leaf {
                return None;
            }
            let below = &kids[node];
            let keeper = below.iter().position(|&child| on_path[child]).or(below.len().checked_sub(1));
            keeper.map(|at| below[at])
        };
        let open = |fork: usize| searching || self.expanded.contains(&self.key(fork));
        let mut rows = Vec::new();
        let mut work: Vec<(usize, bool, Vec<bool>)> =
            if hit[ROOT] { vec![(ROOT, false, Vec::new())] } else { Vec::new() };
        while let Some((node, branch, rails)) = work.pop() {
            let below = &kids[node];
            let fork = below.len() > 1 || node == leaf && !below.is_empty();
            let fold = if !fork {
                Fold::None
            } else if open(node) {
                Fold::Open
            } else {
                Fold::Closed
            };
            let keeper = main(node);
            if let Some(keeper) = keeper {
                work.push((keeper, false, rails.clone()));
            }
            if fold == Fold::Open {
                let branches: Vec<usize> = below.iter().copied().filter(|&child| Some(child) != keeper).collect();
                let last = branches.len() - 1;
                work.extend(branches.into_iter().enumerate().rev().map(|(at, child)| {
                    let mut rails = rails.clone();
                    rails.push(keeper.is_some() || at < last);
                    (child, true, rails)
                }));
            }
            if !searching {
                rows.push(TreeRow { node, branch, rails, on_path: on_path[node], fold });
            } else if said[node] {
                rows.push(TreeRow { node, branch: false, rails: Vec::new(), on_path: on_path[node], fold: Fold::None });
            }
        }
        rows
    }

    fn narrow(&mut self, change: impl FnOnce(&mut Tree)) {
        let was = match self.searching.take() {
            Some(search) => search.was,
            None => self.rows.get(self.cursor).map(|row| self.key(row.node)),
        };
        let was = match (was, self.moved.take()) {
            (Some(was), Some((old, new))) if was == old => Some(new),
            (was, _) => was,
        };
        change(self);
        if self.search.text().trim().is_empty() {
            self.rows = self.laid();
            return self.place(was);
        }
        self.rows = Vec::new();
        self.searching = Some(Pending { request: None, was });
    }

    pub fn job(&self) -> Option<impl FnOnce() -> Box<dyn Any + Send> + Send + 'static> {
        self.searching.as_ref().filter(|search| search.request.is_none())?;
        let this = self.copy();
        Some(move || -> Box<dyn Any + Send> {
            #[cfg(test)]
            drop(this.hold.lock());
            this.lowered.get_or_init(|| {
                #[cfg(test)]
                LOWERED_TEXTS.with(|count| count.set(count.get() + this.tree.turns.len()));
                this.tree.turns.iter().map(|turn| lower(&turn.content)).collect()
            });
            let rows = this.laid();
            Box::new(Found {
                rows,
                #[cfg(test)]
                spent: (LAID_TREES.with(std::cell::Cell::get), LOWERED_TEXTS.with(std::cell::Cell::get)),
            })
        })
    }

    pub fn started(&mut self, request: u64) {
        if let Some(search) = &mut self.searching {
            search.request = Some(request);
        }
    }

    pub fn awaits(&self, request: u64) -> bool {
        self.searching.as_ref().is_some_and(|search| search.request == Some(request))
    }

    #[cfg(not(test))]
    pub fn patience(&self) -> Duration {
        PATIENCE
    }

    #[cfg(test)]
    pub fn patience(&self) -> Duration {
        if self.hold.try_lock().is_ok() { Duration::from_secs(10) } else { Duration::ZERO }
    }

    fn copy(&self) -> Tree {
        Tree {
            tree: Arc::clone(&self.tree),
            built: self.built.clone(),
            view: self.view,
            search: self.search.clone(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            lowered: Arc::clone(&self.lowered),
            lineage: Arc::clone(&self.lineage),
            cursor: 0,
            offset: 0,
            popup: None,
            labeling: None,
            moved: None,
            drawn: None,
            searching: None,
            #[cfg(test)]
            hold: Arc::clone(&self.hold),
        }
    }

    pub fn answered(&mut self, found: Option<Box<dyn Any + Send>>) {
        let was = self.searching.take().and_then(|search| search.was);
        let Some(found) = found.and_then(|found| found.downcast::<Found>().ok()) else {
            return;
        };
        #[cfg(test)]
        {
            LAID_TREES.with(|count| count.set(count.get() + found.spent.0));
            LOWERED_TEXTS.with(|count| count.set(count.get() + found.spent.1));
        }
        self.rows = found.rows;
        self.place(was);
    }

    fn place(&mut self, was: Option<String>) {
        self.drawn = None;
        let at = self.rows.iter().position(|row| Some(self.key(row.node)) == was);
        self.cursor = at.unwrap_or(0);
    }

    pub fn searching(&self) -> bool {
        self.searching.is_some()
    }

    fn step(&mut self, delta: isize) {
        self.cursor = self.cursor.saturating_add_signed(delta).min(self.rows.len().saturating_sub(1));
    }

    pub fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    pub fn refuse(&mut self, text: &str) -> bool {
        let Some(popup) = &mut self.popup else {
            return false;
        };
        popup.error = Some(text.to_owned());
        true
    }

    pub fn labelled(&mut self, now: &Spot) {
        self.popup = None;
        if let Some(old) = self.labeling.take() {
            self.moved = Some((key(&old), key(now)));
        }
    }

    pub fn takes_text(&self) -> bool {
        self.popup.as_ref().is_none_or(Popup::takes_text)
    }

    pub fn paste(&mut self, text: &str) {
        match &mut self.popup {
            Some(popup) => popup.paste(text),
            None => self.narrow(|this| this.search.paste(text)),
        }
    }

    fn listed(&self, visible: usize) -> usize {
        self.search.listed(visible.saturating_sub(1))
    }

    fn show(&mut self, view: TreeViewKind) -> Command {
        self.narrow(|this| this.view = view);
        Command::Do(Action::SetTreeView(view))
    }

    pub fn click_tab(&mut self, x: u16, window: Rect) -> Command {
        match tabs::hit(tabs::split(window).0, &TABS, index(self.view), x) {
            Some(at) if self.popup.is_none() => self.show(VIEWS[at].0),
            _ => Command::None,
        }
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.popup().is_some() {
            return;
        }
        let visible = self.listed(visible);
        let total = self.rows.len();
        self.offset = moved(self.offset, rows, visible, total);
        self.cursor = drag_row(self.cursor, self.offset, visible, total);
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let control = |c: char| key.code == KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;
        if self.popup.is_some() {
            return self.label_key(key);
        }
        let chosen = self.rows.get(self.cursor).cloned();
        match key.code {
            KeyCode::Esc if self.search.is_empty() => return Command::Back,
            KeyCode::Esc => self.narrow(|this| this.search.clear()),
            KeyCode::Tab | KeyCode::BackTab
                if key.modifiers.is_empty() || key.code == KeyCode::BackTab && key.modifiers == KeyModifiers::SHIFT =>
            {
                return self.show(toggled(self.view));
            }
            _ if control('l') => {
                if let Some(node) = chosen.map(|row| row.node).filter(|&node| node != ROOT) {
                    let label = self.label_of(node).unwrap_or_default().to_owned();
                    self.labeling = self.spot(node);
                    self.popup = Some(Popup { columns: Some(LABEL_LIMIT), ..Popup::field("Label", label) });
                }
            }
            _ if control('f') => {
                if let Some(spot) = chosen.and_then(|row| self.spot(row.node)) {
                    return Command::Do(Action::ForkChat(spot));
                }
            }
            KeyCode::Enter => match chosen {
                Some(row) if row.node == ROOT => return Command::Do(Action::RestartChat),
                Some(row) if row.node == self.leaf() => return Command::Back,
                Some(row) => return Command::Do(Action::SwitchLeaf(self.spot(row.node))),
                None => {}
            },
            _ => match self.search.handle_key(key) {
                Some(true) => self.narrow(|_| {}),
                Some(false) => {}
                None => self.row_key(key.code, chosen, visible),
            },
        }
        Command::None
    }

    fn row_key(&mut self, code: KeyCode, chosen: Option<TreeRow>, visible: usize) {
        let listed = self.listed(visible);
        match code {
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::Left | KeyCode::Right => {
                let shows = code == KeyCode::Right;
                let Some(row) = chosen.filter(|row| row.fold == if shows { Fold::Closed } else { Fold::Open }) else {
                    return;
                };
                let key = self.key(row.node);
                self.narrow(|this| {
                    if shows {
                        this.expanded.insert(key);
                    } else {
                        this.expanded.remove(&key);
                    }
                });
            }
            KeyCode::Home => {
                self.cursor = 0;
                self.offset = 0;
            }
            KeyCode::End => {
                self.cursor = self.rows.len().saturating_sub(1);
                self.offset = self.rows.len().saturating_sub(listed);
            }
            KeyCode::PageUp => self.scroll(-(listed.max(1) as isize), visible),
            KeyCode::PageDown => self.scroll(listed.max(1) as isize, visible),
            _ => {}
        }
    }

    fn label_key(&mut self, key: KeyEvent) -> Command {
        let Some(popup) = &mut self.popup else {
            return Command::None;
        };
        let text = match popup.handle_key(key) {
            Outcome::Gave(text) => text,
            Outcome::Back => {
                self.popup = None;
                return Command::None;
            }
            Outcome::None | Outcome::Chose(_) => return Command::None,
        };
        let Some(turn) = self.labeling.clone() else {
            self.popup = None;
            return Command::None;
        };
        let text = text.trim();
        let labelled = |shown: &&ashyo::view::TreeTurnView| {
            shown.id == turn.turn && shown.via == turn.via && shown.label.is_some()
        };
        if !text.is_empty() {
            Command::Do(Action::LabelTurn(turn, text.to_owned()))
        } else if self.tree.turns.iter().any(|shown| labelled(&shown)) {
            Command::Do(Action::ClearLabel(turn))
        } else {
            self.popup = None;
            Command::None
        }
    }

    pub fn name(&self) -> &'static str {
        "Turn tree"
    }

    pub fn footer(&self) -> Footer {
        let arrow = match self.rows.get(self.cursor).map(|row| row.fold) {
            Some(Fold::Closed) => "→ open, ",
            Some(Fold::Open) => "← close, ",
            _ => "",
        };
        let keys = if self.search.is_empty() {
            format!("enter: switch, {arrow}esc: close")
        } else {
            "enter: switch, esc: clear".to_owned()
        };
        let note = self.rows.get(self.cursor).map(|row| Line::raw(self.note(row.node)));
        Footer { note, keys: self.popup.as_ref().map_or(keys, |popup| popup.keys().to_owned()) }
    }

    fn note(&self, node: usize) -> String {
        let Some(turn) = node.checked_sub(1).map(|i| &self.tree.turns[i]) else {
            return format!("Chat created {}", format::time(self.tree.time_created));
        };
        let mut parts = vec![format!("Created {}", format::time(turn.time_created))];
        if let Some(edited) = turn.time_modified {
            parts.push(format!("edited {}", format::time(edited)));
        }
        if turn.message_count > 1 {
            parts.push(format!("swipe {}/{}", turn.active_message.map_or(0, |at| at + 1), turn.message_count));
        }
        if let (Some(provider), Some(model)) = (&turn.provider, &turn.model) {
            parts.push(format!("{provider} · {model}"));
        }
        parts.join(" · ")
    }

    fn row_line(&self, row: &TreeRow, columns: usize) -> Vec<Span<'static>> {
        #[cfg(test)]
        DRAWN_ROWS.with(|count| count.set(count.get() + 1));
        let color = match self.role(row.node) {
            Some(Role::User) if row.on_path => P.user,
            Some(Role::Assistant) if row.on_path => P.assistant,
            Some(Role::System) if row.on_path => P.system,
            _ => P.muted,
        };
        let name = match (row.node, self.role(row.node)) {
            (ROOT, _) => ROOT_LABEL,
            (_, Some(Role::User)) => "user",
            (_, Some(Role::Assistant)) => "assistant",
            (_, Some(Role::System)) => "system",
            (node, None) => node.checked_sub(1).map_or("", |i| self.tree.turns[i].id.as_str()),
        };
        let mut spans = vec![Span::styled(format!("{} ", row.fold.glyph()), fg(color))];
        spans.push(Span::styled(prefix(row), fg(P.muted)));
        let mut head = self.label_of(row.node).map(|label| format!("[{label}] ")).unwrap_or_default();
        head.push_str(name);
        let content = excerpt(self.content(row.node), columns);
        if content.is_empty() {
            spans.push(Span::styled(head, fg(color)));
            return spans;
        }
        head.push(':');
        let text = if row.on_path { Style::new() } else { fg(P.muted) };
        spans.extend([Span::styled(head, fg(color)), Span::styled(format!(" {content}"), text)]);
        spans
    }

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let (bar, window) = tabs::split(window);
        tabs::draw(buffer, bar, &TABS, index(self.view));
        let list = self.search.draw(buffer, window);
        let row = self.draw_rows(buffer, list);
        if let (Some(popup), Some(row)) = (&mut self.popup, row) {
            popup.draw(buffer, window, (list.x + MARKER_WIDTH, list.y + row as u16));
        }
    }

    fn draw_rows(&mut self, buffer: &mut Buffer, list: Rect) -> Option<usize> {
        if self.searching() {
            draw_empty(buffer, list, SEARCHING);
            return Some(0);
        }
        let visible = usize::from(list.height);
        let total = self.rows.len();
        let text = usize::from(box_columns(list, total).saturating_sub(MARKER_WIDTH));
        if total == 0 {
            draw_empty(buffer, list, &format!("(nothing here says \"{}\" — esc clears it)", self.search.text()));
            return Some(0);
        }
        self.cursor = self.cursor.min(total - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, total);
        let shape = (self.offset, visible, text);
        let lines = match self.drawn.take() {
            Some((at, lines)) if at == shape => lines,
            _ => {
                let shown = &self.rows[self.offset..(self.offset + visible).min(total)];
                shown.iter().map(|row| cut(self.row_line(row, text), text)).collect()
            }
        };
        let band = Style::new().bg(P.selected_bg);
        draw_window(buffer, list, (&lines, total), self.offset, Some(self.cursor), Some(band), true);
        self.drawn = Some((shape, lines));
        self.cursor.checked_sub(self.offset).filter(|&row| row < visible)
    }
}

fn key(spot: &Spot) -> String {
    match &spot.via {
        Some(via) => format!("{}@{via}", spot.turn),
        None => spot.turn.clone(),
    }
}

fn toggled(view: TreeViewKind) -> TreeViewKind {
    match view {
        TreeViewKind::All => TreeViewKind::ActiveBranch,
        TreeViewKind::ActiveBranch => TreeViewKind::All,
    }
}

fn index(view: TreeViewKind) -> usize {
    VIEWS.iter().position(|&(shown, _)| shown == view).unwrap_or(0)
}

fn lower(text: &str) -> String {
    let lowered = text.to_lowercase();
    let starts = |byte: u8| byte & 0xC0 != 0x80;
    let aligned =
        || lowered.len() == text.len() && text.bytes().zip(lowered.bytes()).all(|(a, b)| starts(a) == starts(b));
    if text.is_ascii() || aligned() {
        return lowered;
    }
    let same_length = |c: char| {
        let mut lowered = c.to_lowercase();
        match (lowered.next(), lowered.next()) {
            (Some(lowered), None) if lowered.len_utf8() == c.len_utf8() => lowered,
            _ => c,
        }
    };
    text.chars().map(same_length).collect()
}

fn prefix(row: &TreeRow) -> String {
    (row.rails.iter().enumerate())
        .map(|(at, &continues)| match (row.branch && at + 1 == row.rails.len(), continues) {
            (true, true) => "├─ ",
            (true, false) => "└─ ",
            (false, true) => "│  ",
            (false, false) => "   ",
        })
        .collect()
}

fn excerpt(content: &str, columns: usize) -> String {
    let mut bytes = (columns + 1) * 4;
    loop {
        let end = content.floor_char_boundary(bytes.min(content.len()));
        let said = collapse_extra_whitespace(&content[..end]);
        if end == content.len() || width(&said) > columns {
            return said;
        }
        bytes *= 2;
    }
}

fn cut(spans: Vec<Span<'static>>, columns: usize) -> Line<'static> {
    let total = spans_width(&spans);
    if total <= columns {
        return Line::from(spans);
    }
    let mut room = columns.saturating_sub(1);
    let mut out = Vec::new();
    for span in spans {
        let mut kept = String::new();
        for (cluster, cluster_width) in clusters(&span.content) {
            if cluster_width > room {
                room = 0;
                break;
            }
            room -= cluster_width;
            kept.push_str(&span.content[cluster]);
        }
        out.push(Span::styled(kept, span.style));
        if room == 0 {
            break;
        }
    }
    out.push(Span::raw("…"));
    Line::from(out)
}
