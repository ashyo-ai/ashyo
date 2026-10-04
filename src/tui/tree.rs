use std::collections::{HashMap, HashSet};

use ashyo::chat::{LABEL_LIMIT, Role, TreeViewKind};
use ashyo::view::TreeView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::format::{clusters, spans_width};
use super::frame::Footer;
use super::popup::{Outcome, Popup};
use super::scroll::{
    MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_list, draw_search, follow_row, listed_rows, moved,
};
use super::tabs;
use super::theme::{P, fg};

const ROOT: usize = 0;

const ROOT_LABEL: &str = "chat";

const VIEWS: [(View, &str); 2] = [(View::All, "All"), (View::ActiveBranch, "Active branch")];

const TABS: [(&str, bool); 2] = [(VIEWS[0].1, true), (VIEWS[1].1, true)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    All,
    ActiveBranch,
}

impl From<TreeViewKind> for View {
    fn from(kind: TreeViewKind) -> View {
        match kind {
            TreeViewKind::All => View::All,
            TreeViewKind::ActiveBranch => View::ActiveBranch,
        }
    }
}

impl View {
    fn toggled(self) -> View {
        match self {
            View::All => View::ActiveBranch,
            View::ActiveBranch => View::All,
        }
    }

    fn index(self) -> usize {
        VIEWS.iter().position(|&(view, _)| view == self).unwrap_or(0)
    }

    fn kind(self) -> TreeViewKind {
        match self {
            View::All => TreeViewKind::All,
            View::ActiveBranch => TreeViewKind::ActiveBranch,
        }
    }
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

pub struct Tree {
    tree: TreeView,
    pub view: View,
    pub search: String,
    expanded: HashSet<String>,
    pub cursor: usize,
    pub offset: usize,
    popup: Option<Popup>,
}

impl Tree {
    pub fn new(tree: TreeView) -> Tree {
        let mut this = Tree {
            view: tree.kind.into(),
            tree,
            search: String::new(),
            expanded: HashSet::new(),
            cursor: 0,
            offset: 0,
            popup: None,
        };
        let leaf = this.leaf();
        this.cursor = this.rows().iter().position(|row| row.node == leaf).unwrap_or(0);
        this.offset = this.cursor;
        this
    }

    pub fn refresh(&mut self, tree: TreeView) {
        self.narrow(|this| this.tree = tree);
    }

    fn id(&self, node: usize) -> Option<&str> {
        node.checked_sub(1).map(|i| self.tree.turns[i].id.as_str())
    }

    fn key(&self, node: usize) -> String {
        self.id(node).unwrap_or_default().to_owned()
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

    fn says(&self, node: usize, needle: &str) -> bool {
        self.content(node).to_lowercase().contains(needle)
            || (self.label_of(node)).is_some_and(|label| label.to_lowercase().contains(needle))
    }

    fn parents(&self) -> Vec<Option<usize>> {
        let index: HashMap<&str, usize> =
            (self.tree.turns.iter().enumerate()).map(|(i, turn)| (turn.id.as_str(), i + 1)).collect();
        let turns = self.tree.turns.iter().map(|turn| {
            let parent = turn.parent.as_deref().and_then(|id| index.get(id).copied());
            Some(parent.unwrap_or(ROOT))
        });
        std::iter::once(None).chain(turns).collect()
    }

    fn leaf(&self) -> usize {
        (self.tree.leaf.as_deref())
            .and_then(|leaf| self.tree.turns.iter().position(|turn| turn.id == leaf))
            .map_or(ROOT, |i| i + 1)
    }

    fn rows(&self) -> Vec<TreeRow> {
        let count = self.tree.turns.len() + 1;
        let parents = self.parents();
        let mut children = vec![Vec::new(); count];
        for (node, parent) in parents.iter().enumerate() {
            if let Some(parent) = parent {
                children[*parent].push(node);
            }
        }
        let mut order = Vec::with_capacity(count);
        let mut stack = vec![ROOT];
        while let Some(node) = stack.pop() {
            order.push(node);
            stack.extend(children[node].iter().rev());
        }
        let leaf = self.leaf();
        let mut on_path = vec![false; count];
        let mut step = Some(leaf);
        while let Some(node) = step.filter(|&node| !on_path[node]) {
            on_path[node] = true;
            step = parents[node];
        }
        let shows = |node: usize| self.view == View::All || on_path[node];
        let needle = self.search.to_lowercase();
        let searching = !needle.is_empty();
        let says: Vec<bool> = (0..count).map(|node| self.says(node, &needle)).collect();
        let mut hit = vec![false; count];
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &node in order.iter().rev() {
            kids[node] = (children[node].iter()).copied().filter(|&child| hit[child]).collect();
            hit[node] = (shows(node) && (!searching || says[node])) || !kids[node].is_empty();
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
            rows.push(TreeRow { node, branch, rails, on_path: on_path[node], fold });
        }
        rows
    }

    fn narrow(&mut self, change: impl FnOnce(&mut Tree)) {
        let was = self.rows().get(self.cursor).map(|row| self.key(row.node));
        change(self);
        let rows = self.rows();
        let key = |row: &TreeRow| Some(self.key(row.node));
        self.cursor = rows.iter().position(|row| key(row) == was).unwrap_or(0);
    }

    fn step(&mut self, rows: &[TreeRow], delta: isize) {
        self.cursor = self.cursor.saturating_add_signed(delta).min(rows.len().saturating_sub(1));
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

    pub fn labelled(&mut self) {
        self.popup = None;
    }

    pub fn takes_text(&self) -> bool {
        self.popup.as_ref().is_some_and(Popup::takes_text)
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(popup) = &mut self.popup {
            popup.paste(text);
        }
    }

    fn listed(&self, visible: usize) -> usize {
        listed_rows(visible.saturating_sub(1), &self.search)
    }

    fn show(&mut self, view: View) -> Command {
        self.narrow(|this| this.view = view);
        Command::Do(Action::SetTreeView(view.kind()))
    }

    pub fn click_tab(&mut self, x: u16, window: Rect) -> Command {
        match tabs::hit(tabs::split(window).0, &TABS, self.view.index(), x) {
            Some(at) if self.popup.is_none() => self.show(VIEWS[at].0),
            _ => Command::None,
        }
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.popup().is_some() {
            return;
        }
        let visible = self.listed(visible);
        let total = self.rows().len();
        self.offset = moved(self.offset, rows, visible, total);
        self.cursor = drag_row(self.cursor, self.offset, visible, total);
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let typed = match key.code {
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => Some(c),
            _ => None,
        };
        let control = |c: char| key.code == KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;
        let rows = self.rows();
        let chosen = rows.get(self.cursor).cloned();
        let listed = self.listed(visible);
        if self.popup.is_some() {
            return self.label_key(key, chosen);
        }
        match key.code {
            KeyCode::Esc if self.search.is_empty() => return Command::Back,
            KeyCode::Esc => self.narrow(|this| this.search.clear()),
            KeyCode::Tab | KeyCode::BackTab
                if key.modifiers.is_empty() || key.code == KeyCode::BackTab && key.modifiers == KeyModifiers::SHIFT =>
            {
                return self.show(self.view.toggled());
            }
            _ if control('l') => {
                if let Some(node) = chosen.map(|row| row.node).filter(|&node| node != ROOT) {
                    let label = self.label_of(node).unwrap_or_default().to_owned();
                    self.popup = Some(Popup { columns: Some(LABEL_LIMIT), ..Popup::field("Label", None, label) });
                }
            }
            _ if control('f') => {
                if let Some(turn) = chosen.and_then(|row| self.id(row.node)) {
                    return Command::Do(Action::ForkChat(turn.to_owned()));
                }
            }
            KeyCode::Backspace => self.narrow(|this| {
                this.search.pop();
            }),
            KeyCode::Up => self.step(&rows, -1),
            KeyCode::Down => self.step(&rows, 1),
            KeyCode::Left | KeyCode::Right => {
                let shows = key.code == KeyCode::Right;
                let Some(row) = chosen.filter(|row| row.fold == if shows { Fold::Closed } else { Fold::Open }) else {
                    return Command::None;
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
                self.cursor = rows.len().saturating_sub(1);
                self.offset = rows.len().saturating_sub(listed);
            }
            KeyCode::PageUp => self.scroll(-(listed.max(1) as isize), visible),
            KeyCode::PageDown => self.scroll(listed.max(1) as isize, visible),
            KeyCode::Enter => match chosen {
                Some(row) if row.node == ROOT => return Command::Do(Action::RestartChat),
                Some(row) => return Command::Do(Action::SwitchLeaf(self.id(row.node).map(str::to_owned))),
                None => {}
            },
            _ => {
                if let Some(c) = typed {
                    self.narrow(|this| this.search.push(c));
                }
            }
        }
        Command::None
    }

    fn label_key(&mut self, key: KeyEvent, chosen: Option<TreeRow>) -> Command {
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
        let node = chosen.map(|row| row.node);
        let turn = node.and_then(|node| self.id(node)).map(str::to_owned);
        let (Some(node), Some(turn)) = (node, turn) else {
            self.popup = None;
            return Command::None;
        };
        let text = text.trim();
        if !text.is_empty() {
            Command::Do(Action::LabelTurn(turn, text.to_owned()))
        } else if self.label_of(node).is_some() {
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
        let arrow = match self.rows().get(self.cursor).map(|row| row.fold) {
            Some(Fold::Closed) => "→ open, ",
            Some(Fold::Open) => "← close, ",
            _ => "",
        };
        let keys = if self.search.is_empty() {
            format!("enter: switch, {arrow}esc: close")
        } else {
            "enter: switch, esc: clear".to_owned()
        };
        Footer::keys(self.popup.as_ref().map_or(keys, |popup| popup.keys().to_owned()))
    }

    fn row_line(&self, row: &TreeRow) -> Vec<Span<'static>> {
        let color = match self.role(row.node) {
            Some(Role::User) if row.on_path => P.user,
            Some(Role::Assistant) if row.on_path => P.assistant,
            _ => P.muted,
        };
        let name = match (row.node, self.role(row.node)) {
            (ROOT, _) => ROOT_LABEL,
            (_, Some(Role::User)) => "user",
            (_, Some(Role::Assistant)) => "assistant",
            (node, None) => self.id(node).unwrap_or_default(),
        };
        let mut spans = vec![Span::styled(format!("{} ", row.fold.glyph()), fg(color))];
        spans.push(Span::styled(prefix(row), fg(P.muted)));
        let mut head = self.label_of(row.node).map(|label| format!("[{label}] ")).unwrap_or_default();
        head.push_str(name);
        let content = self.content(row.node);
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
        tabs::draw(buffer, bar, &TABS, self.view.index());
        let list = draw_search(buffer, window, &self.search);
        let visible = usize::from(list.height);
        let rows = self.rows();
        let text = usize::from(box_columns(list, rows.len()).saturating_sub(MARKER_WIDTH));
        if rows.is_empty() {
            draw_empty(buffer, list, &format!("(nothing here says \"{}\" — esc clears it)", self.search));
            return;
        }
        self.cursor = self.cursor.min(rows.len() - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, rows.len());
        let lines: Vec<Line> = (rows.iter()).map(|row| cut(self.row_line(row), text)).collect();
        let band = Style::new().bg(P.selected_bg);
        draw_list(buffer, list, &lines, self.offset, Some(self.cursor), Some(band), true);
        let row = self.cursor.checked_sub(self.offset).filter(|&row| row < visible);
        if let (Some(popup), Some(row)) = (&mut self.popup, row) {
            popup.draw(buffer, window, (list.x + MARKER_WIDTH, list.y + row as u16));
        }
    }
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
