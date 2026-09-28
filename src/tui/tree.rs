
use std::collections::{HashMap, HashSet};

use ashyo::chat::Role;
use ashyo::view::TreeView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::format::{char_width, fitting, width, wrap_words};
use super::scroll::{drag_row, follow_row, moved, scrollbar};
use super::theme::{P, bold, fg};

/// The chevron before the chosen row, and the columns it takes on every row.
const MARKER: &str = "❯ ";
const MARKER_WIDTH: u16 = 2;

/// The node the root row stands for: the chat itself, whose children are the turns hanging from
/// no turn. Turn `i` of the view is node `i + 1`.
const ROOT: usize = 0;

const ROOT_LABEL: &str = "chat";

/// The views the tree shows, in the order Tab cycles them; it opens on `All` every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    All,
    /// The assistant's rows and the user turns with text, which begin the turns.
    Assistant,
    /// The labeled rows and the rows above them.
    Labels,
}

impl View {
    fn next(self) -> View {
        match self {
            View::All => View::Assistant,
            View::Assistant => View::Labels,
            View::Labels => View::All,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            View::All => "all",
            View::Assistant => "assistant-only",
            View::Labels => "labels-only",
        }
    }
}

/// Whether a row begins a turn, and whether the turn is folded to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fold {
    None,
    Closed,
    Open,
}

impl Fold {
    fn glyph(self) -> &'static str {
        match self {
            Fold::None => "•",
            Fold::Closed => "▶",
            Fold::Open => "▼",
        }
    }
}

/// A row: its node, its column, whether it begins a branch, its fold, the node of the open turn
/// it is a row of, and the node Enter and Ctrl-F act at, a folded turn's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TreeRow {
    node: usize,
    depth: usize,
    branch: bool,
    fold: Fold,
    turn: Option<usize>,
    target: usize,
}

pub struct Tree {
    tree: TreeView,
    pub view: View,
    /// What was typed.
    pub search: String,
    /// The nodes whose branches are folded away, by [`Tree::key`].
    collapsed: HashSet<String>,
    /// The turns opened, by their first row's id.
    opened: HashSet<String>,
    pub cursor: usize,
    /// The first row in the window.
    pub offset: usize,
    /// The label being typed in the title row, while it asks.
    pub label: Option<String>,
}

impl Tree {
    /// The tree of `tree`, as it opens: every row, every turn folded, the highlight on the row
    /// holding the leaf, and the window starting there.
    pub fn new(tree: TreeView) -> Tree {
        let mut this = Tree {
            tree,
            view: View::All,
            search: String::new(),
            collapsed: HashSet::new(),
            opened: HashSet::new(),
            cursor: 0,
            offset: 0,
            label: None,
        };
        this.cursor = this.leaf_row(&this.rows()).unwrap_or(0);
        this.offset = this.cursor;
        this
    }

    /// Show `tree` in place of what was shown, the highlight kept on its node while that is
    /// still a row.
    pub fn refresh(&mut self, tree: TreeView) {
        self.narrow(|this| this.tree = tree);
    }

    /// The id of the turn `node` stands for; none for the root.
    fn id(&self, node: usize) -> Option<&str> {
        node.checked_sub(1).map(|i| self.tree.turns[i].id.as_str())
    }

    /// The key a fold of `node` is kept by: its id, the empty string for the root, which no turn
    /// has.
    fn key(&self, node: usize) -> String {
        self.id(node).unwrap_or_default().to_owned()
    }

    fn content(&self, node: usize) -> &str {
        node.checked_sub(1)
            .map_or("", |i| self.tree.turns[i].content.as_str())
    }

    fn label_of(&self, node: usize) -> Option<&str> {
        node.checked_sub(1)
            .and_then(|i| self.tree.turns[i].label.as_deref())
    }

    fn role(&self, node: usize) -> Option<Role> {
        node.checked_sub(1).and_then(|i| self.tree.turns[i].role)
    }

    /// Whether `node` begins a turn: a user turn with text.
    fn prompt(&self, node: usize) -> bool {
        self.role(node) == Some(Role::User) && !self.content(node).trim().is_empty()
    }

    /// Whether the view shows `node` for itself.
    fn shows(&self, node: usize) -> bool {
        match self.view {
            View::All => true,
            View::Assistant => self.role(node) == Some(Role::Assistant) || self.prompt(node),
            View::Labels => self.label_of(node).is_some(),
        }
    }

    /// Whether `node` says the lowercased `needle`, in its content or its label.
    fn says(&self, node: usize, needle: &str) -> bool {
        self.content(node).to_lowercase().contains(needle)
            || (self.label_of(node)).is_some_and(|label| label.to_lowercase().contains(needle))
    }

    /// Each node's parent, none for the root; a turn naming no turn hangs from the root.
    fn parents(&self) -> Vec<Option<usize>> {
        let index: HashMap<&str, usize> = (self.tree.turns.iter().enumerate())
            .map(|(i, turn)| (turn.id.as_str(), i + 1))
            .collect();
        let turns = self.tree.turns.iter().map(|turn| {
            let parent = turn.parent.as_deref().and_then(|id| index.get(id).copied());
            Some(parent.unwrap_or(ROOT))
        });
        std::iter::once(None).chain(turns).collect()
    }

    /// The leaf's node, the root with none.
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
        // Parents before children.
        let mut order = Vec::with_capacity(count);
        let mut stack = vec![ROOT];
        while let Some(node) = stack.pop() {
            order.push(node);
            stack.extend(children[node].iter().rev());
        }
        let needle = self.search.to_lowercase();
        let searching = !needle.is_empty();
        let says: Vec<bool> = (0..count).map(|node| self.says(node, &needle)).collect();
        // Bottom up: a node is shown when it or a node below it matches and the view shows it,
        // or labels-only keeps it above a match; its shown children are its own where it kept
        // them and, through one it hid, the nearest shown below.
        let mut hit = vec![false; count];
        let mut shown = vec![false; count];
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &node in order.iter().rev() {
            let mine = &children[node];
            let below = mine.iter().any(|&child| hit[child]);
            hit[node] = (self.shows(node) && (!searching || says[node])) || below;
            shown[node] = hit[node] && (self.shows(node) || (below && self.view == View::Labels));
            kids[node] = (mine.iter())
                .flat_map(|&child| {
                    if shown[child] {
                        vec![child]
                    } else {
                        kids[child].clone()
                    }
                })
                .collect();
        }
        // The path the conversation is on, the root always on it.
        let mut on_path = vec![false; count];
        let mut step = Some(self.leaf());
        while let Some(node) = step.filter(|&node| !on_path[node]) {
            on_path[node] = true;
            step = parents[node];
        }
        // Each shown prompt's turn: down the single-child chain of the shown tree until the
        // next prompt, a fork, or the end.
        let mut bodies: Vec<Vec<usize>> = vec![Vec::new(); count];
        for node in (0..count).filter(|&node| shown[node] && self.prompt(node)) {
            let mut at = node;
            while let [next] = kids[at][..]
                && !self.prompt(next)
            {
                bodies[node].push(next);
                at = next;
            }
        }
        // A turn opens when it was opened, or while searching or on labels-only when it holds a
        // match or a label.
        let open = |node: usize| {
            self.opened.contains(&self.key(node))
                || (bodies[node].iter()).any(|&member| {
                    (searching && says[member])
                        || (self.view == View::Labels && self.label_of(member).is_some())
                })
        };
        let mut rows = Vec::new();
        let mut work: Vec<(usize, usize, bool)> = if shown[ROOT] {
            vec![(ROOT, 0, true)]
        } else {
            kids[ROOT]
                .iter()
                .rev()
                .map(|&node| (node, 0, true))
                .collect()
        };
        while let Some((node, depth, branch)) = work.pop() {
            let mut row = TreeRow {
                node,
                depth,
                branch,
                fold: Fold::None,
                turn: None,
                target: node,
            };
            let collapsed = self.collapsed.contains(&self.key(node));
            let body = &bodies[node];
            let last = body.last().copied().unwrap_or(node);
            if !body.is_empty() {
                if open(node) && !collapsed {
                    row.fold = Fold::Open;
                    row.turn = Some(node);
                } else {
                    row.fold = Fold::Closed;
                    row.target = last;
                }
            }
            rows.push(row);
            if collapsed {
                continue;
            }
            if row.fold == Fold::Open {
                rows.extend(body.iter().map(|&member| TreeRow {
                    node: member,
                    depth,
                    branch: false,
                    fold: Fold::None,
                    turn: Some(node),
                    target: member,
                }));
            }
            // The keeper: the child on the leaf's path, else the newest; the others step in a
            // column and come off the stack first, in the order they were made.
            let below = &kids[last];
            let Some(newest) = below.len().checked_sub(1) else {
                continue;
            };
            let keeper = below.iter().position(|&child| on_path[child]);
            let keeper = keeper.unwrap_or(newest);
            work.push((below[keeper], depth, false));
            for (i, &child) in below.iter().enumerate().rev() {
                if i != keeper {
                    work.push((child, depth + 1, true));
                }
            }
        }
        rows
    }

    /// The row of the leaf, or of the nearest node above it with a row: the first row of the
    /// folded turn holding it, the root with no leaf.
    fn leaf_row(&self, rows: &[TreeRow]) -> Option<usize> {
        let parents = self.parents();
        let mut step = Some(self.leaf());
        while let Some(node) = step {
            if let Some(at) = rows.iter().position(|row| row.node == node) {
                return Some(at);
            }
            step = parents[node];
        }
        None
    }

    /// Change what is shown by `change`, keeping the highlight on the node it was on while that
    /// is still a row, else on the first row below the root, else on the root.
    fn narrow(&mut self, change: impl FnOnce(&mut Tree)) {
        let was = self.rows().get(self.cursor).map(|row| self.key(row.node));
        change(self);
        let rows = self.rows();
        let key = |row: &TreeRow| Some(self.key(row.node));
        self.cursor = (rows.iter().position(|row| key(row) == was))
            .or_else(|| rows.iter().position(|row| row.node != ROOT))
            .unwrap_or(0);
    }

    /// Scroll the window of `visible` rows by `rows`, the highlight brought along.
    pub fn scroll(&mut self, rows: isize, visible: usize) {
        let total = self.rows().len();
        self.offset = moved(self.offset, rows, visible, total);
        self.cursor = drag_row(self.cursor, self.offset, visible, total);
    }

    /// A key, with a window of `visible` rows. The box owns every key, the label prompt every key
    /// while it asks.
    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let typed = match key.code {
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => Some(c),
            _ => None,
        };
        let control =
            |c: char| key.code == KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;
        let rows = self.rows();
        let chosen = rows.get(self.cursor).copied();
        if self.label.is_some() {
            return self.label_key(key, chosen, typed);
        }
        match key.code {
            KeyCode::Esc if self.search.is_empty() => return Command::Back,
            KeyCode::Esc => self.narrow(|this| this.search.clear()),
            KeyCode::Tab if key.modifiers.is_empty() => {
                self.narrow(|this| this.view = this.view.next());
            }
            _ if control('l') => {
                if chosen.is_some_and(|row| row.node != ROOT) {
                    self.label = Some(String::new());
                }
            }
            _ if control('f') => {
                if let Some(turn) = chosen.and_then(|row| self.id(row.target)) {
                    return Command::Do(Action::ForkChat(turn.to_owned()));
                }
            }
            KeyCode::Backspace => self.narrow(|this| {
                this.search.pop();
            }),
            KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down => self.cursor = (self.cursor + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Left => {
                let Some(row) = chosen else {
                    return Command::None;
                };
                if let Some(turn) = row.turn {
                    self.opened.remove(&self.key(turn));
                    let rows = self.rows();
                    if let Some(at) = rows.iter().position(|row| row.node == turn) {
                        self.cursor = at;
                    }
                } else if has_children(&rows, self.cursor) {
                    self.collapsed.insert(self.key(row.node));
                }
            }
            KeyCode::Right => {
                let Some(row) = chosen else {
                    return Command::None;
                };
                if !self.collapsed.remove(&self.key(row.node)) && row.fold == Fold::Closed {
                    self.opened.insert(self.key(row.node));
                }
            }
            KeyCode::Home => {
                self.cursor = 0;
                self.offset = 0;
            }
            KeyCode::End => {
                self.cursor = rows.len().saturating_sub(1);
                self.offset = rows.len().saturating_sub(visible);
            }
            KeyCode::PageUp => self.scroll(-(visible.max(1) as isize), visible),
            KeyCode::PageDown => self.scroll(visible.max(1) as isize, visible),
            KeyCode::Enter => {
                if let Some(row) = chosen {
                    let turn = self.id(row.target).map(str::to_owned);
                    return Command::Do(Action::SwitchLeaf(turn));
                }
            }
            _ => {
                if let Some(c) = typed {
                    self.narrow(|this| this.search.push(c));
                }
            }
        }
        Command::None
    }

    /// A key while the title row asks for a label: Enter labels the chosen row's turn with the
    /// text trimmed, nothing when that is empty, Esc cancels, Backspace takes a character back,
    /// and every printable key adds one.
    fn label_key(
        &mut self,
        key: KeyEvent,
        chosen: Option<TreeRow>,
        typed: Option<char>,
    ) -> Command {
        match key.code {
            KeyCode::Esc => self.label = None,
            KeyCode::Enter => {
                let text = self.label.take().unwrap_or_default().trim().to_owned();
                let turn = chosen.and_then(|row| self.id(row.node));
                if let Some(turn) = turn.filter(|_| !text.is_empty()) {
                    return Command::Do(Action::LabelTurn(turn.to_owned(), text));
                }
            }
            KeyCode::Backspace => {
                if let Some(label) = &mut self.label {
                    label.pop();
                }
            }
            _ => self.label.iter_mut().for_each(|label| label.extend(typed)),
        }
        Command::None
    }

    /// The title row at `columns` wide: the label prompt, the search, or the view and the keys,
    /// the noun dropped first.
    pub fn title(&self, columns: usize) -> String {
        let view = self.view.name();
        let candidates = match &self.label {
            Some(label) => vec![
                format!("turn tree — label: {label} — enter: save, esc: cancel"),
                format!("label: {label} — enter: save, esc: cancel"),
            ],
            None if !self.search.is_empty() => {
                let search = &self.search;
                vec![
                    format!("turn tree — {view} — search: {search} — enter: switch, esc: clear"),
                    format!("{view} — search: {search} — enter: switch, esc: clear"),
                ]
            }
            None => vec![
                format!("turn tree — {view} — enter: switch, → open, esc: close"),
                format!("{view} — enter: switch, → open, esc: close"),
                format!("{view} — enter: switch, esc: close"),
            ],
        };
        fitting(columns, &candidates)
    }

    /// A row's text: its glyph, its label in brackets, and who speaks, in the speaker's color,
    /// then a colon and what it says, uncolored; the root reads `chat`, a turn without a message
    /// its id.
    fn row_line(&self, row: &TreeRow) -> Vec<Span<'static>> {
        let color = match self.role(row.node) {
            Some(Role::User) => P.user,
            Some(Role::Assistant) => P.assistant,
            None => P.muted,
        };
        let name = match (row.node, self.role(row.node)) {
            (ROOT, _) => ROOT_LABEL,
            (_, Some(Role::User)) => "user",
            (_, Some(Role::Assistant)) => "assistant",
            (node, None) => self.id(node).unwrap_or_default(),
        };
        let mut head = format!("{} ", row.fold.glyph());
        if let Some(label) = self.label_of(row.node) {
            head.push_str(&format!("[{label}] "));
        }
        head.push_str(name);
        let content = self.content(row.node);
        if content.is_empty() {
            return vec![Span::styled(head, fg(color))];
        }
        head.push(':');
        vec![
            Span::styled(head, fg(color)),
            Span::raw(format!(" {content}")),
        ]
    }

    /// Draw the box's window, `window`, its last column the bar's: each row its prefix in the
    /// muted role and its text, cut with `…`, the chosen one behind the chevron on the band in
    /// its own colors; or with no row, why not.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let visible = usize::from(window.height);
        let columns = usize::from(window.width.saturating_sub(2));
        let text = columns.saturating_sub(usize::from(MARKER_WIDTH));
        let x = window.x + MARKER_WIDTH;
        let rows = self.rows();
        if rows.is_empty() {
            let why = if self.search.is_empty() {
                "(no rows in this view — tab shows the next one)".to_owned()
            } else {
                format!("(nothing here says \"{}\" — esc clears it)", self.search)
            };
            for (i, line) in wrap_words(&why, text).iter().take(visible).enumerate() {
                let line = Line::styled(line.clone(), fg(P.muted));
                buffer.set_line(x, window.y + i as u16, &line, text as u16);
            }
            return;
        }
        self.cursor = self.cursor.min(rows.len() - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, rows.len());
        for (i, row) in rows.iter().enumerate().skip(self.offset).take(visible) {
            let y = window.y + (i - self.offset) as u16;
            if i == self.cursor {
                let band = Rect::new(window.x, y, window.width - 1, 1);
                buffer.set_style(band, Style::new().bg(P.selected_bg));
                let marker = Line::styled(MARKER, bold(P.accent));
                buffer.set_line(window.x, y, &marker, MARKER_WIDTH);
            }
            let mut spans = vec![Span::styled(prefix(row), fg(P.muted))];
            spans.extend(self.row_line(row));
            buffer.set_line(x, y, &cut(spans, text), text as u16);
        }
        scrollbar(buffer, window, self.offset, rows.len());
    }
}

/// The lines left of a row: `│  ` for each column above its own, then `├─ ` where a branch
/// begins and `│  ` after; nothing in the first column.
fn prefix(row: &TreeRow) -> String {
    if row.depth == 0 {
        return String::new();
    }
    let mut prefix = "│  ".repeat(row.depth - 1);
    prefix.push_str(if row.branch { "├─ " } else { "│  " });
    prefix
}

/// Whether the row at `at` has rows below it on screen: a deeper row next, or the next row of
/// its own branch.
fn has_children(rows: &[TreeRow], at: usize) -> bool {
    let (Some(row), Some(below)) = (rows.get(at), rows.get(at + 1)) else {
        return false;
    };
    below.depth > row.depth || (below.depth == row.depth && !below.branch)
}

/// `spans` cut to `columns`, ending in `…` when they were cut.
fn cut(spans: Vec<Span<'static>>, columns: usize) -> Line<'static> {
    let total: usize = spans.iter().map(|span| width(&span.content)).sum();
    if total <= columns {
        return Line::from(spans);
    }
    let mut room = columns.saturating_sub(1);
    let mut out = Vec::new();
    for span in spans {
        let mut kept = String::new();
        for c in span.content.chars() {
            if char_width(c) > room {
                room = 0;
                break;
            }
            room -= char_width(c);
            kept.push(c);
        }
        out.push(Span::styled(kept, span.style));
        if room == 0 {
            break;
        }
    }
    out.push(Span::raw("…"));
    Line::from(out)
}
