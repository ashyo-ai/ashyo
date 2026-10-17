use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ashyo::chat::{LABEL_LIMIT, Role, Spot, Text, TreeViewKind, collapse_extra_whitespace};
use ashyo::view::{TreeLink, TreeTurnView, TreeView};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use uuid::Uuid;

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

static NEVER: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    pub static LAID_TREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static DRAWN_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static LOWERED_TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static LINEAGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count(counter: &'static std::thread::LocalKey<std::cell::Cell<usize>>, by: usize) {
    counter.with(|count| count.set(count.get() + by));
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
    via: Option<usize>,
    branch: bool,
    rails: Vec<bool>,
    on_path: bool,
    fold: Fold,
}

type Mark = Option<Spot>;

#[derive(Debug, Clone, Copy)]
struct At {
    node: usize,
    via: Option<usize>,
    step: usize,
}

const TOP: At = At { node: ROOT, via: None, step: 0 };

impl At {
    fn is(self, other: At) -> bool {
        self.node == other.node && self.via == other.via
    }
}

struct Found {
    rows: Vec<TreeRow>,
    #[cfg(test)]
    spent: [usize; 3],
}

struct Lists {
    starts: Vec<usize>,
    items: Vec<usize>,
}

impl Lists {
    fn grouped(lists: usize, keys: &[Option<usize>]) -> Lists {
        let mut starts = vec![0; lists + 1];
        for &list in keys.iter().flatten() {
            starts[list + 1] += 1;
        }
        for list in 1..=lists {
            starts[list] += starts[list - 1];
        }
        let mut next = starts.clone();
        let mut items = vec![0; starts[lists]];
        for (item, list) in keys.iter().enumerate() {
            if let Some(list) = *list {
                items[next[list]] = item;
                next[list] += 1;
            }
        }
        Lists { starts, items }
    }

    fn get(&self, list: usize) -> &[usize] {
        &self.items[self.starts[list]..self.starts[list + 1]]
    }
}

struct Shared(Lists);

impl Shared {
    fn new(tree: &TreeView) -> Shared {
        let mut lists = Lists { starts: vec![0], items: Vec::new() };
        for (at, turn) in tree.turns.iter().enumerate() {
            if turn.shares.is_some() {
                lists.items.extend(tree.shared_turns(at));
            }
            lists.starts.push(lists.items.len());
        }
        Shared(lists)
    }

    fn get(&self, link: usize) -> &[usize] {
        self.0.get(link)
    }

    fn row(&self, tree: &TreeView, at: usize, last: bool) -> Option<At> {
        if tree.turns[at].shares.is_none() {
            return Some(At { node: at + 1, via: None, step: 0 });
        }
        let shared = self.get(at);
        let step = if last { shared.len().checked_sub(1)? } else { 0 };
        Some(At { node: *shared.get(step)? + 1, via: Some(at), step })
    }

    fn parent(&self, tree: &TreeView, at: usize) -> Option<usize> {
        tree.turns[at].parent.filter(|&parent| self.row(tree, parent, false).is_some())
    }
}

struct Lineage {
    children: Lists,
    shared: Shared,
}

impl Lineage {
    fn new(tree: &TreeView) -> Lineage {
        #[cfg(test)]
        count(&LINEAGES, 1);
        let shared = Shared::new(tree);
        let hangs = |at: usize| shared.parent(tree, at).map_or(ROOT, |parent| parent + 1);
        let keys: Vec<Option<usize>> =
            (0..tree.turns.len()).map(|at| shared.row(tree, at, false).map(|_| hangs(at))).collect();
        Lineage { children: Lists::grouped(tree.turns.len() + 1, &keys), shared }
    }

    fn leaf(&self, tree: &TreeView) -> At {
        tree.leaf.and_then(|leaf| self.shared.row(tree, leaf, true)).unwrap_or(TOP)
    }
}

enum Kids<'a> {
    Next(At),
    Stored(&'a [usize]),
}

impl Kids<'_> {
    fn len(&self) -> usize {
        match self {
            Kids::Next(_) => 1,
            Kids::Stored(kids) => kids.len(),
        }
    }
}

struct Walk<'a> {
    tree: &'a TreeView,
    lineage: &'a Lineage,
    leaf: At,
    marked: Vec<bool>,
    root: bool,
}

impl<'a> Walk<'a> {
    fn new(tree: &'a TreeView, lineage: &'a Lineage) -> Walk<'a> {
        let leaf = lineage.leaf(tree);
        let mut marked = vec![false; tree.turns.len()];
        let mut step = leaf.via.or(leaf.node.checked_sub(1));
        let mut root = step.is_none();
        while let Some(at) = step.filter(|&at| !marked[at]) {
            marked[at] = true;
            step = lineage.shared.parent(tree, at);
            root = step.is_none();
        }
        Walk { tree, lineage, leaf, marked, root }
    }

    fn on(&self, at: At) -> bool {
        match (at.via, at.node.checked_sub(1)) {
            (Some(link), _) => self.marked[link],
            (None, Some(turn)) => self.marked[turn],
            (None, None) => self.root,
        }
    }

    fn kids(&self, at: At) -> Kids<'a> {
        let Some(link) = at.via else {
            return Kids::Stored(self.lineage.children.get(at.node));
        };
        match self.lineage.shared.get(link).get(at.step + 1) {
            Some(&next) => Kids::Next(At { node: next + 1, via: Some(link), step: at.step + 1 }),
            None => Kids::Stored(self.lineage.children.get(link + 1)),
        }
    }

    fn kid(&self, kids: &Kids, at: usize) -> At {
        match kids {
            Kids::Next(next) => *next,
            Kids::Stored(kids) => self.lineage.shared.row(self.tree, kids[at], false).expect("a child has a row"),
        }
    }

    fn path_kid(&self, kids: &Kids) -> Option<usize> {
        match kids {
            Kids::Next(next) => self.on(*next).then_some(0),
            Kids::Stored(kids) => kids.iter().position(|&kid| self.marked[kid]),
        }
    }

    fn row(&self, at: At, branch: bool, rails: Vec<bool>, fold: Fold) -> TreeRow {
        TreeRow { node: at.node, via: at.via, branch, rails, on_path: self.on(at), fold }
    }

    fn tree_rows(&self, open: impl Fn(At) -> bool) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        let mut work = vec![(TOP, false, Vec::new())];
        while let Some((at, branch, rails)) = work.pop() {
            let kids = self.kids(at);
            let leaf = at.is(self.leaf);
            let fold = match kids.len() > 1 || leaf && kids.len() > 0 {
                false => Fold::None,
                true if open(at) => Fold::Open,
                true => Fold::Closed,
            };
            let keeper = if leaf { None } else { self.path_kid(&kids).or(kids.len().checked_sub(1)) };
            if let Some(keeper) = keeper {
                work.push((self.kid(&kids, keeper), false, rails.clone()));
            }
            if fold == Fold::Open {
                let branches: Vec<usize> = (0..kids.len()).filter(|&kid| Some(kid) != keeper).collect();
                let last = branches.len() - 1;
                work.extend(branches.into_iter().enumerate().rev().map(|(at, kid)| {
                    let mut rails = rails.clone();
                    rails.push(keeper.is_some() || at < last);
                    (self.kid(&kids, kid), true, rails)
                }));
            }
            rows.push(self.row(at, branch, rails, fold));
        }
        rows
    }

    fn path_rows(&self, mut said: Option<&mut dyn FnMut(usize) -> bool>, stop: &AtomicBool) -> Option<Vec<TreeRow>> {
        let mut rows = Vec::new();
        let mut step = self.root.then_some(TOP);
        while let Some(at) = step {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let shown = match &mut said {
                Some(said) => at.node.checked_sub(1).is_some_and(said),
                None => true,
            };
            if shown {
                rows.push(self.row(at, false, Vec::new(), Fold::None));
            }
            let kids = self.kids(at);
            step = self.path_kid(&kids).filter(|_| !at.is(self.leaf)).map(|kid| self.kid(&kids, kid));
        }
        Some(rows)
    }

    fn found_rows(&self, said: &mut dyn FnMut(usize) -> bool, stop: &AtomicBool) -> Option<Vec<TreeRow>> {
        let mut rows = Vec::new();
        let mut work = vec![TOP];
        while let Some(at) = work.pop() {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if at.node.checked_sub(1).is_some_and(&mut *said) {
                rows.push(self.row(at, false, Vec::new(), Fold::None));
            }
            let kids = self.kids(at);
            let path = self.path_kid(&kids);
            work.extend(path.map(|kid| self.kid(&kids, kid)));
            work.extend((0..kids.len()).rev().filter(|&kid| Some(kid) != path).map(|kid| self.kid(&kids, kid)));
        }
        Some(rows)
    }
}

struct Lowered {
    text: Vec<usize>,
    texts: Vec<String>,
}

#[derive(Default)]
struct Slot {
    lowered: OnceLock<Option<Lowered>>,
    dropped: AtomicBool,
}

impl Slot {
    fn lowered(&self, tree: &TreeView) -> Option<&Lowered> {
        let lowered = || {
            let mut seen: HashMap<*const Text, usize> = HashMap::new();
            let mut texts = Vec::new();
            let mut text = Vec::with_capacity(tree.turns.len());
            for turn in &tree.turns {
                if self.dropped.load(Ordering::Relaxed) {
                    return None;
                }
                let lowered = seen.entry(Arc::as_ptr(&turn.content)).or_insert_with(|| {
                    texts.push(lower(&turn.content));
                    texts.len() - 1
                });
                text.push(*lowered);
            }
            #[cfg(test)]
            count(&LOWERED_TEXTS, texts.len());
            Some(Lowered { text, texts })
        };
        self.lowered.get_or_init(lowered).as_ref()
    }
}

#[derive(Default)]
struct Lowercase(Arc<Slot>);

impl Drop for Lowercase {
    fn drop(&mut self) {
        self.0.dropped.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Pending {
    request: Option<u64>,
    was: Option<Mark>,
    stop: Stop,
}

struct Searching {
    tree: Arc<TreeView>,
    lineage: Arc<OnceLock<Lineage>>,
    slot: Arc<Slot>,
    view: TreeViewKind,
    words: Vec<(String, bool)>,
    stop: Arc<AtomicBool>,
}

impl Searching {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn run(&self) -> Option<Vec<TreeRow>> {
        if self.stopped() {
            return None;
        }
        let lowered = self.slot.lowered(&self.tree)?;
        if self.stopped() {
            return None;
        }
        let lineage = self.lineage.get_or_init(|| Lineage::new(&self.tree));
        #[cfg(test)]
        count(&LAID_TREES, 1);
        let walk = Walk::new(&self.tree, lineage);
        let mut texts: Vec<Option<bool>> = vec![None; lowered.texts.len()];
        let mut turns: Vec<Option<bool>> = vec![None; self.tree.turns.len()];
        let mut said = |at: usize| {
            if let Some(said) = turns[at] {
                return said;
            }
            let text = lowered.text[at];
            let turn = &self.tree.turns[at];
            let in_text = *texts[text].get_or_insert_with(|| says(&turn.content, &lowered.texts[text], &self.words));
            let said = in_text || turn.label.as_deref().is_some_and(|label| says(label, &lower(label), &self.words));
            turns[at] = Some(said);
            said
        };
        match self.view {
            TreeViewKind::All => walk.found_rows(&mut said, &self.stop),
            TreeViewKind::ActiveBranch => walk.path_rows(Some(&mut said), &self.stop),
        }
    }
}

fn shape(turn: &TreeTurnView) -> (Uuid, Option<usize>, Option<TreeLink>) {
    (turn.id, turn.parent, turn.shares)
}

fn says(text: &str, lowered: &str, words: &[(String, bool)]) -> bool {
    let after = |at: usize, (word, exact): &(String, bool)| {
        (if *exact { text } else { lowered })[at..].find(word.as_str()).map(|found| at + found + word.len())
    };
    words.iter().try_fold(0, after).is_some()
}

fn words(search: &str) -> Vec<(String, bool)> {
    let typed = |word: &str| match word.chars().any(char::is_uppercase) {
        true => (word.to_owned(), true),
        false => (lower(word), false),
    };
    search.split_whitespace().map(typed).collect()
}

pub struct Kept {
    pub built: (u64, Option<Uuid>),
    tree: Arc<TreeView>,
    lineage: Arc<OnceLock<Lineage>>,
    view: TreeViewKind,
}

pub struct Tree {
    tree: Arc<TreeView>,
    pub built: (u64, Option<Uuid>),
    pub view: TreeViewKind,
    pub search: Search,
    expanded: HashSet<Mark>,
    rows: Vec<TreeRow>,
    lowered: Lowercase,
    lineage: Arc<OnceLock<Lineage>>,
    pub cursor: usize,
    pub offset: usize,
    popup: Option<Popup>,
    labeling: Option<(Spot, usize)>,
    moved: Option<(Spot, Spot)>,
    drawn: Option<(Shape, Vec<Line<'static>>)>,
    searching: Option<Pending>,
    #[cfg(test)]
    pub hold: Arc<std::sync::Mutex<()>>,
    #[cfg(test)]
    pub stopped: Arc<std::sync::atomic::AtomicUsize>,
}

type Shape = (usize, usize, usize);

impl Tree {
    pub fn new(tree: TreeView, built: (u64, Option<Uuid>)) -> Tree {
        let view = tree.kind;
        Tree::opened(Kept { built, tree: Arc::new(tree), lineage: Arc::default(), view })
    }

    pub fn opened(kept: Kept) -> Tree {
        let mut this = Tree {
            view: kept.view,
            tree: kept.tree,
            built: kept.built,
            search: Search::default(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            lowered: Lowercase::default(),
            lineage: kept.lineage,
            cursor: 0,
            offset: 0,
            popup: None,
            labeling: None,
            moved: None,
            drawn: None,
            searching: None,
            #[cfg(test)]
            hold: Arc::default(),
            #[cfg(test)]
            stopped: Arc::default(),
        };
        this.rows = this.laid();
        let leaf = this.lineage().leaf(&this.tree);
        this.cursor = this.rows.iter().position(|row| row.node == leaf.node && row.via == leaf.via).unwrap_or(0);
        this.offset = this.cursor;
        this
    }

    pub fn kept(self) -> Kept {
        Kept { built: self.built, tree: self.tree, lineage: self.lineage, view: self.view }
    }

    pub fn refresh(&mut self, tree: TreeView) {
        if self.tree.turns == tree.turns && self.tree.leaf == tree.leaf && self.tree.names == tree.names {
            return;
        }
        self.narrow(|this| {
            if !this.tree.turns.iter().map(|turn| &turn.content).eq(tree.turns.iter().map(|turn| &turn.content)) {
                this.lowered = Lowercase::default();
            }
            if !this.tree.turns.iter().map(shape).eq(tree.turns.iter().map(shape)) {
                this.lineage = Arc::default();
            }
            this.tree = Arc::new(tree);
        });
    }

    fn turn(&self, node: usize) -> Option<&TreeTurnView> {
        node.checked_sub(1).map(|at| &self.tree.turns[at])
    }

    fn mark(&self, node: usize, via: Option<usize>) -> Mark {
        let turn = self.turn(node)?;
        Some(Spot { turn: turn.id, via: via.map(|link| self.tree.turns[link].id) })
    }

    fn spot(&self, row: &TreeRow) -> Option<Spot> {
        self.mark(row.node, row.via)
    }

    fn is(&self, row: &TreeRow, mark: &Mark) -> bool {
        match (self.turn(row.node), mark) {
            (None, None) => true,
            (Some(turn), Some(spot)) => {
                turn.id == spot.turn && row.via.map(|link| self.tree.turns[link].id) == spot.via
            }
            _ => false,
        }
    }

    fn content(&self, node: usize) -> &str {
        self.turn(node).map_or("", |turn| turn.content.as_str())
    }

    fn label_of(&self, node: usize) -> Option<&str> {
        self.turn(node).and_then(|turn| turn.label.as_deref())
    }

    fn role(&self, node: usize) -> Option<Role> {
        self.turn(node).and_then(|turn| turn.role)
    }

    fn lineage(&self) -> &Lineage {
        self.lineage.get_or_init(|| Lineage::new(&self.tree))
    }

    fn laid(&self) -> Vec<TreeRow> {
        #[cfg(test)]
        count(&LAID_TREES, 1);
        let walk = Walk::new(&self.tree, self.lineage());
        match self.view {
            TreeViewKind::All => walk.tree_rows(|at| self.expanded.contains(&self.mark(at.node, at.via))),
            TreeViewKind::ActiveBranch => walk.path_rows(None, &NEVER).unwrap_or_default(),
        }
    }

    fn narrow(&mut self, change: impl FnOnce(&mut Tree)) {
        let was = match self.searching.take() {
            Some(search) => search.was,
            None => self.rows.get(self.cursor).map(|row| self.spot(row)),
        };
        let was = match (was, self.moved.take()) {
            (Some(Some(was)), Some((old, new))) if was == old => Some(Some(new)),
            (was, _) => was,
        };
        change(self);
        if self.search.text().trim().is_empty() {
            self.rows = self.laid();
            return self.place(was);
        }
        self.rows = Vec::new();
        self.searching = Some(Pending { request: None, was, stop: Stop::default() });
    }

    pub fn job(&self) -> Option<impl FnOnce() -> Box<dyn Any + Send> + Send + 'static> {
        let pending = self.searching.as_ref().filter(|search| search.request.is_none())?;
        let search = Searching {
            tree: Arc::clone(&self.tree),
            lineage: Arc::clone(&self.lineage),
            slot: Arc::clone(&self.lowered.0),
            view: self.view,
            words: words(self.search.text()),
            stop: Arc::clone(&pending.stop.0),
        };
        #[cfg(test)]
        let (hold, stopped) = (Arc::clone(&self.hold), Arc::clone(&self.stopped));
        Some(move || -> Box<dyn Any + Send> {
            #[cfg(test)]
            drop(hold.lock());
            let Some(rows) = search.run() else {
                #[cfg(test)]
                stopped.fetch_add(1, Ordering::SeqCst);
                return Box::new(());
            };
            Box::new(Found {
                rows,
                #[cfg(test)]
                spent: [&LAID_TREES, &LOWERED_TEXTS, &LINEAGES].map(|counter| counter.with(std::cell::Cell::get)),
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

    pub fn answered(&mut self, found: Option<Box<dyn Any + Send>>) {
        let was = self.searching.take().and_then(|search| search.was);
        let Some(found) = found.and_then(|found| found.downcast::<Found>().ok()) else {
            return;
        };
        #[cfg(test)]
        for (counter, spent) in [&LAID_TREES, &LOWERED_TEXTS, &LINEAGES].into_iter().zip(found.spent) {
            count(counter, spent);
        }
        self.rows = found.rows;
        self.place(was);
    }

    fn place(&mut self, was: Option<Mark>) {
        self.drawn = None;
        let at = was.and_then(|was| self.rows.iter().position(|row| self.is(row, &was)));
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
        if let Some((old, _)) = self.labeling.take() {
            self.moved = Some((old, *now));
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
                if let Some(row) = chosen.filter(|row| row.node != ROOT) {
                    let label = self.label_of(row.node).unwrap_or_default().to_owned();
                    self.labeling = self.spot(&row).map(|spot| (spot, row.node - 1));
                    self.popup = Some(Popup { columns: Some(LABEL_LIMIT), ..Popup::field("Label", label) });
                }
            }
            _ if control('f') => {
                if let Some(spot) = chosen.and_then(|row| self.spot(&row)) {
                    return Command::Do(Action::ForkChat(spot));
                }
            }
            KeyCode::Enter => match chosen {
                Some(row) if row.node == ROOT => return Command::Do(Action::RestartChat),
                Some(row) if self.lineage().leaf(&self.tree).is(At { node: row.node, via: row.via, step: 0 }) => {
                    return Command::Back;
                }
                Some(row) => return Command::Do(Action::SwitchLeaf(self.spot(&row))),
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
                let key = self.spot(&row);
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
        let Some((turn, at)) = self.labeling else {
            self.popup = None;
            return Command::None;
        };
        let text = text.trim();
        let named = |shown: &&TreeTurnView| shown.id == turn.turn;
        let shown = self.tree.turns.get(at).filter(named).or_else(|| self.tree.turns.iter().find(named));
        if !text.is_empty() {
            Command::Do(Action::LabelTurn(turn, text.to_owned()))
        } else if shown.is_some_and(|shown| shown.label.is_some()) {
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
        let Some(turn) = self.turn(node) else {
            return format!("Chat created {}", format::time(self.tree.time_created));
        };
        let mut parts = vec![format!("Created {}", format::time(turn.time_created))];
        if let Some(edited) = turn.time_modified {
            parts.push(format!("edited {}", format::time(edited)));
        }
        if turn.message_count > 1 {
            parts.push(format!("swipe {}/{}", turn.active_message.map_or(0, |at| at + 1), turn.message_count));
        }
        if let (Some(provider), Some(model)) = (turn.provider, turn.model) {
            parts.push(format!("{} · {}", self.tree.names[provider], self.tree.names[model]));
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
        let mut buffer = Uuid::encode_buffer();
        let name = match (row.node, self.role(row.node)) {
            (ROOT, _) => ROOT_LABEL,
            (_, Some(Role::User)) => "user",
            (_, Some(Role::Assistant)) => "assistant",
            (_, Some(Role::System)) => "system",
            (node, None) => self.turn(node).map_or("", |turn| turn.id.hyphenated().encode_lower(&mut buffer)),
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

#[cfg(test)]
mod tests {
    use ashyo::chat::Timestamp;

    use super::*;

    #[test]
    fn a_lowercasing_fills_a_kept_slot_whole_and_leaves_a_thrown_away_one_empty() {
        let turn = |text: &str| TreeTurnView {
            id: Uuid::new_v4(),
            parent: None,
            shares: None,
            role: None,
            content: Arc::new(text.into()),
            label: None,
            time_created: Timestamp::now(),
            time_modified: None,
            active_message: None,
            message_count: 0,
            provider: None,
            model: None,
        };
        let turns = vec![turn("Ab"), turn("CD")];
        let tree =
            TreeView { turns, names: Vec::new(), leaf: None, kind: TreeViewKind::All, time_created: Timestamp::now() };
        let kept = Lowercase::default();
        let texts = kept.0.lowered(&tree).map(|lowered| lowered.texts.iter().map(String::as_str).collect());
        assert_eq!(texts, Some(vec!["ab", "cd"]), "a kept slot holds every text");
        let thrown = Arc::clone(&Lowercase::default().0);
        assert!(thrown.lowered(&tree).is_none(), "a thrown-away slot holds no copy");
    }
}
