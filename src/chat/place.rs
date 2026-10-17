use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::BuildHasher;
use std::mem;
use std::sync::{Arc, LazyLock};

use hashbrown::hash_table::Entry;
use hashbrown::{DefaultHashBuilder, HashTable};
use uuid::Uuid;

use super::Turn;
use super::walk::{Held, Join, Joined, Jump, Linked, Reached, Walker};

pub(super) const NONE: usize = usize::MAX;

static HASHER: LazyLock<DefaultHashBuilder> = LazyLock::new(DefaultHashBuilder::default);

pub(super) fn id_hash(id: Uuid) -> u64 {
    HASHER.hash_one(id)
}

fn held_id<T: Linked>(items: &[T], at: u32) -> Option<Uuid> {
    items.get(at as usize).map(Linked::id)
}

fn rehash<T: Linked>(items: &[T]) -> impl Fn(&u32) -> u64 {
    move |&at| held_id(items, at).map_or(0, id_hash)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Met {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) level: usize,
    pub(super) frame: usize,
    pub(super) top: usize,
}

const UNMET: Met = Met { start: NONE, end: NONE, level: NONE, frame: NONE, top: NONE };

impl Met {
    pub(super) fn met(&self) -> bool {
        self.level != NONE
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    At(usize),
    Id(Uuid),
}

impl Key {
    fn index(self) -> usize {
        match self {
            Key::At(index) => index,
            Key::Id(_) => NONE,
        }
    }
}

const UNKNOWN: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    parent: u32,
    first: u32,
    last: u32,
}

const UNLINKED: Node = Node { parent: UNKNOWN, first: UNKNOWN, last: UNKNOWN };

fn key(stored: u32, id: Uuid) -> Key {
    match stored {
        UNKNOWN => Key::Id(id),
        index => Key::At(index as usize),
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Links {
    at: HashTable<u32>,
    nodes: Vec<Node>,
    pending: Vec<usize>,
}

impl Links {
    pub(super) fn indexed<T: Linked>(items: &[T]) -> Links {
        let mut links = Links { nodes: vec![UNLINKED; items.len()], ..Links::default() };
        links.index_from(items, 0, false);
        links
    }

    pub(super) fn new<T: Linked>(turns: &[T]) -> Links {
        let mut links = Links::indexed(turns);
        for (index, turn) in turns.iter().enumerate() {
            links.link(turns, index, turn);
        }
        links
    }

    fn index<T: Linked>(&mut self, items: &[T], id: Uuid, index: usize, replace: bool) -> bool {
        let held = |&at: &u32| held_id(items, at) == Some(id);
        match self.at.entry(id_hash(id), held, rehash(items)) {
            Entry::Occupied(mut entry) if replace => *entry.get_mut() = index as u32,
            Entry::Occupied(_) => return false,
            Entry::Vacant(entry) => drop(entry.insert(index as u32)),
        }
        true
    }

    pub(super) fn index_from<T: Linked>(&mut self, items: &[T], from: usize, replace: bool) {
        self.at.reserve(items.len() - from, rehash(items));
        for (index, item) in items.iter().enumerate().skip(from) {
            self.index(items, item.id(), index, replace);
        }
    }

    pub(super) fn index_of<T: Linked>(&self, items: &[T], id: Uuid) -> Option<usize> {
        self.at.find(id_hash(id), |&at| held_id(items, at) == Some(id)).map(|&at| at as usize)
    }

    fn find<T: Linked>(&self, items: &[T], id: Uuid) -> u32 {
        self.index_of(items, id).map_or(UNKNOWN, |index| index as u32)
    }

    pub(super) fn link<T: Linked>(&mut self, items: &[T], index: usize, turn: &impl Linked) {
        let parent = turn.parent_id().map_or(UNKNOWN, |id| self.find(items, id));
        let stretch = turn.stretch().map(|(first, last)| (self.find(items, first), self.find(items, last)));
        let (first, last) = stretch.unwrap_or((UNKNOWN, UNKNOWN));
        self.nodes[index] = Node { parent, first, last };
        let parted = turn.parent_id().is_some() && parent == UNKNOWN;
        if parted || stretch.is_some_and(|(first, last)| first == UNKNOWN || last == UNKNOWN) {
            self.pending.push(index);
        }
    }

    pub(super) fn relink(&mut self, turns: &[Arc<Turn>], index: usize) {
        self.pending.retain(|&at| at != index);
        self.link(turns, index, &turns[index]);
    }

    fn add(&mut self, turns: &[Arc<Turn>], turn: &Turn) -> bool {
        let index = self.nodes.len();
        if !self.index(turns, turn.id, index, false) {
            return false;
        }
        self.nodes.push(UNLINKED);
        self.link(turns, index, turn);
        true
    }

    fn extend(&mut self, turns: &[Arc<Turn>], from: usize) {
        self.index_from(turns, from, true);
        self.nodes.resize(turns.len(), UNLINKED);
        let earlier = mem::take(&mut self.pending);
        for index in (from..turns.len()).chain(earlier) {
            self.link(turns, index, &turns[index]);
        }
    }

    pub(super) fn settle(&mut self, turns: &[Arc<Turn>]) {
        for index in mem::take(&mut self.pending) {
            self.link(turns, index, &turns[index]);
        }
    }

    pub(super) fn land(&self, map: impl Fn(usize) -> usize, total: usize, into: &mut Links) {
        into.nodes.resize(total, UNLINKED);
        let moved = |stored: u32| if stored == UNKNOWN { UNKNOWN } else { map(stored as usize) as u32 };
        for (index, node) in self.nodes.iter().enumerate() {
            into.nodes[map(index)] =
                Node { parent: moved(node.parent), first: moved(node.first), last: moved(node.last) };
        }
        into.pending.extend(self.pending.iter().map(|&index| map(index)));
    }

    pub(super) fn count(&self) -> usize {
        self.nodes.len()
    }

    pub(super) fn parent<T: Linked>(&self, turns: &[T], index: usize) -> Option<Key> {
        turns[index].parent_id().map(|id| key(self.nodes[index].parent, id))
    }

    pub(super) fn stretch<T: Linked>(&self, turns: &[T], index: usize) -> Option<(Key, Key)> {
        let node = self.nodes[index];
        turns[index].stretch().map(|(first, last)| (key(node.first, first), key(node.last, last)))
    }

    pub(super) fn key<T: Linked>(&self, turns: &[T], id: Uuid) -> Key {
        self.index_of(turns, id).map_or(Key::Id(id), Key::At)
    }
}

#[derive(Debug, Clone)]
struct Resume {
    walker: Walker<Uuid>,
    awaiting: Vec<usize>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Grown {
    Copy(usize),
    Share(usize, usize, usize),
}

#[derive(Debug, Clone)]
pub(super) struct Branch {
    pub(super) path: Vec<usize>,
    pub(super) above: usize,
    met: Vec<Met>,
    links: Vec<usize>,
    resume: Option<Resume>,
}

impl Branch {
    pub(super) fn walk<T: Linked>(turns: &[T], links: &Links, leaf: Option<Uuid>, above: usize) -> Branch {
        let mut branch =
            Branch { path: Vec::new(), above, met: vec![UNMET; turns.len()], links: Vec::new(), resume: None };
        let walker = Walker::chain(leaf);
        branch.go(turns, links, Resume { walker, awaiting: Vec::new() }, true);
        branch
    }

    fn go<T: Linked>(&mut self, turns: &[T], links: &Links, resume: Resume, fresh: bool) -> bool {
        let Resume { walker: kept, mut awaiting } = resume;
        let mut walker = kept.map(|&id| links.key(turns, id));
        let mut events: Vec<(usize, Met, Vec<Key>)> = Vec::new();
        while let Some(&Key::At(index)) = walker.next() {
            if events.len() > turns.len() || self.met[index].met() {
                walker = Walker::chain(None);
                break;
            }
            let visit = walker.visit(Key::At(index), links.parent(turns, index), links.stretch(turns, index));
            let (frame, top) = (visit.frame.map_or(NONE, Key::index), visit.top.map_or(index, Key::index));
            events.push((index, Met { level: visit.level, frame, top, ..UNMET }, visit.closed));
        }
        let count = events.iter().filter(|(index, ..)| turns[*index].stretch().is_none()).count();
        if !fresh && count > self.above {
            return false;
        }
        let mut next = if fresh { self.above + count } else { self.above };
        let mut found = Vec::with_capacity(count);
        for (index, met, closed) in events {
            if turns[index].stretch().is_some() {
                self.met[index] = met;
                self.links.push(index);
                awaiting.push(index);
                continue;
            }
            next -= 1;
            self.met[index] = Met { start: next, end: next, ..met };
            for link in awaiting.drain(..) {
                self.met[link].end = next;
            }
            for link in closed {
                self.met[link.index()].start = next;
            }
            found.push(index);
        }
        found.reverse();
        self.path.splice(0..0, found);
        self.above = next;
        let owned = |key: &Key| match *key {
            Key::At(index) => turns[index].id(),
            Key::Id(id) => id,
        };
        self.resume = walker.next().is_some().then(|| Resume { walker: walker.map(owned), awaiting });
        true
    }

    pub(super) fn resume(&mut self, turns: &[Arc<Turn>], links: &Links) -> bool {
        self.met.resize(turns.len(), UNMET);
        match self.resume.take() {
            Some(resume) => self.go(turns, links, resume, false),
            None => true,
        }
    }

    pub(super) fn extend(&mut self, index: usize, leads: bool) {
        if !leads {
            self.met.push(UNMET);
            return;
        }
        let at = self.above + self.path.len();
        self.met.push(Met { start: at, end: at, level: 0, frame: NONE, top: index });
        self.path.push(index);
    }

    pub(super) fn carries(&self, from: usize) -> bool {
        self.resume.is_none() && from >= self.above
    }

    pub(super) fn split(&mut self, position: usize, splits: &[(usize, usize)]) {
        let Some(&(top, raised)) = splits.last() else {
            return;
        };
        let upper = |frame: usize| splits.iter().find(|&&(lower, _)| lower == frame).map_or(frame, |&(_, upper)| upper);
        for &(lower, made) in splits {
            let was = self.met[lower];
            let frame = upper(was.frame);
            self.met[made] = Met { start: was.start, end: position, level: was.level, frame, top: raised };
            self.met[lower].start = position + 1;
        }
        let moved = |met: &mut Met| {
            met.top = raised;
            met.frame = upper(met.frame);
        };
        let start = self.met[raised].start;
        for &index in &self.path[start - self.above..=position - self.above] {
            moved(&mut self.met[index]);
        }
        for &link in &self.links {
            let met = &mut self.met[link];
            if met.top == top && met.end <= position {
                moved(met);
            }
        }
        self.links.extend(splits.iter().map(|&(_, made)| made));
    }

    pub(super) fn branched(&mut self, from: usize, grown: &[Grown]) {
        let tail = self.path.split_off(from - self.above);
        let was: Vec<Met> = tail.iter().map(|&index| self.met[index]).collect();
        let (gone, kept): (Vec<usize>, Vec<usize>) =
            self.links.iter().copied().partition(|&link| self.met[link].end >= from);
        let gone: Vec<(usize, Met)> = gone.into_iter().map(|link| (link, self.met[link])).collect();
        self.links = kept;
        for index in tail.iter().chain(gone.iter().map(|(link, _)| link)) {
            self.met[*index] = UNMET;
        }
        let mut at = from;
        for &grown in grown {
            match grown {
                Grown::Copy(index) => {
                    self.met[index] = Met { start: at, end: at, level: 0, frame: NONE, top: index };
                    self.path.push(index);
                    at += 1;
                }
                Grown::Share(link, first, last) => {
                    let shifted = move |position: usize| if position == NONE { NONE } else { position - first + at };
                    let under = move |met: Met| Met {
                        start: shifted(met.start.max(first)),
                        end: shifted(met.end),
                        level: met.level + 1,
                        frame: if met.frame == NONE { link } else { met.frame },
                        top: link,
                    };
                    self.met[link] = Met { start: at, end: shifted(last), level: 0, frame: NONE, top: link };
                    self.links.push(link);
                    for offset in first - from..=last - from {
                        self.met[tail[offset]] = under(was[offset]);
                    }
                    self.path.extend_from_slice(&tail[first - from..=last - from]);
                    for &(inner, met) in gone.iter().filter(|(_, met)| (first..=last).contains(&met.end)) {
                        self.met[inner] = under(met);
                        self.links.push(inner);
                    }
                    at = shifted(last) + 1;
                }
            }
        }
    }

    pub(super) fn met(&self, index: usize) -> Met {
        self.met.get(index).copied().unwrap_or(UNMET)
    }

    pub(super) fn turn_at(&self, position: usize) -> Option<usize> {
        position.checked_sub(self.above).and_then(|at| self.path.get(at)).copied()
    }

    pub(super) fn position<T: Linked>(&self, turns: &[T], index: usize) -> Option<usize> {
        let met = self.met(index);
        (met.met() && turns[index].stretch().is_none()).then_some(met.start)
    }

    pub(super) fn remap(&self, map: impl Fn(usize) -> usize, total: usize) -> Branch {
        let mut met = vec![UNMET; total];
        let moved = |index: usize| if index == NONE { NONE } else { map(index) };
        for (index, found) in self.met.iter().enumerate().filter(|(_, found)| found.met()) {
            met[map(index)] = Met { frame: moved(found.frame), top: moved(found.top), ..*found };
        }
        let (path, links) = (self.path.iter().map(|&index| map(index)), self.links.iter().map(|&link| map(link)));
        Branch { path: path.collect(), above: self.above, met, links: links.collect(), resume: None }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Placed {
    pub(super) links: Links,
    pub(super) leaf: Option<Uuid>,
    pub(super) branch: Option<Arc<Branch>>,
}

impl Placed {
    pub(super) fn new(turns: &[Arc<Turn>]) -> Placed {
        Placed { links: Links::new(turns), leaf: None, branch: None }
    }

    pub(super) fn landed(links: Links, leaf: Option<Uuid>, branch: Branch) -> Placed {
        Placed { links, leaf, branch: Some(Arc::new(branch)) }
    }

    pub(super) fn straight(turns: &[Arc<Turn>]) -> Placed {
        let mut links = Links::default();
        links.index_from(turns, 0, false);
        links.nodes.reserve_exact(turns.len());
        let mut met = Vec::with_capacity(turns.len());
        for index in 0..turns.len() {
            links.nodes.push(Node { parent: index.checked_sub(1).map_or(UNKNOWN, |above| above as u32), ..UNLINKED });
            met.push(Met { start: index, end: index, level: 0, frame: NONE, top: index });
        }
        let branch = Branch { path: (0..turns.len()).collect(), above: 0, met, links: Vec::new(), resume: None };
        Placed { links, leaf: turns.last().map(|turn| turn.id), branch: Some(Arc::new(branch)) }
    }

    pub(super) fn count(&self) -> usize {
        self.links.count()
    }

    pub(super) fn branch(&self) -> &Branch {
        self.branch.as_ref().expect("the branch was walked")
    }

    pub(super) fn walked(&mut self, turns: &[Arc<Turn>], leaf: Option<Uuid>, above: usize) {
        self.branch = Some(Arc::new(Branch::walk(turns, &self.links, leaf, above)));
        self.leaf = leaf;
    }

    pub(super) fn add(&mut self, turns: &[Arc<Turn>], turn: &Turn, leads: bool) -> bool {
        if !self.links.add(turns, turn) {
            return false;
        }
        let index = self.count() - 1;
        let Some(branch) = self.branch.as_mut().and_then(Arc::get_mut) else {
            self.branch = None;
            return true;
        };
        branch.extend(index, leads);
        if leads {
            self.leaf = Some(turn.id);
        }
        true
    }

    pub(super) fn merged(&mut self, turns: &[Arc<Turn>], from: usize, above: usize) {
        self.links.extend(turns, from);
        let links = &self.links;
        let resumed = (self.branch.as_mut().and_then(Arc::get_mut))
            .is_some_and(|branch| branch.resume(turns, links) && branch.above == above);
        if !resumed {
            self.branch = None;
        }
    }

    #[cfg(test)]
    pub(super) fn shape(&self, turns: &[Arc<Turn>]) -> impl PartialEq + std::fmt::Debug + use<> {
        let branch = self.branch();
        let mut links = branch.links.clone();
        links.sort_unstable();
        let mut pending = self.links.pending.clone();
        pending.sort_unstable();
        let at: BTreeMap<Option<Uuid>, u32> = self.links.at.iter().map(|&at| (held_id(turns, at), at)).collect();
        (branch.path.clone(), branch.above, branch.met.clone(), links, self.links.nodes.clone(), pending, at)
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static PLACEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Default)]
pub struct Placement(pub(super) RefCell<Option<Arc<Placed>>>);

impl Clone for Placement {
    fn clone(&self) -> Placement {
        Placement(RefCell::new(self.0.borrow().clone()))
    }
}

impl PartialEq for Placement {
    fn eq(&self, _: &Placement) -> bool {
        true
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Joins(pub(super) BTreeMap<Uuid, Join>);

pub(super) struct Remembered<'a, T> {
    turns: &'a [T],
    links: &'a Links,
    branch: &'a Branch,
    climbs: Vec<Option<(usize, usize)>>,
}

impl<'a, T: Linked> Remembered<'a, T> {
    pub(super) fn new(turns: &'a [T], links: &'a Links, branch: &'a Branch) -> Remembered<'a, T> {
        Remembered { turns, links, branch, climbs: Vec::new() }
    }

    pub(super) fn held(&self, node: Uuid) -> Option<Held> {
        self.held_at(self.links.index_of(self.turns, node)?)
    }

    fn held_at(&self, index: usize) -> Option<Held> {
        let met = self.branch.met(index);
        if !met.met() {
            return None;
        }
        let jump = (met.level > 0).then(|| self.jump(met.frame)).flatten();
        Some(Held { top: met.level == 0, end: met.end, jump })
    }

    pub(super) fn node(&self, id: Uuid) -> Option<(Option<Uuid>, Option<Uuid>)> {
        let turn = &self.turns[self.links.index_of(self.turns, id)?];
        Some((turn.parent_id(), turn.stretch().map(|(first, _)| first)))
    }

    fn below(&self, index: usize) -> Uuid {
        let turn = &self.turns[index];
        turn.stretch().map_or(turn.id(), |(first, _)| first)
    }

    fn jump(&self, frame: usize) -> Option<Jump> {
        let start = self.branch.met(frame).start;
        let mut node = self.branch.turn_at(start)?;
        for _ in 0..=self.turns.len() {
            let met = self.branch.met(node);
            if !met.met() || met.frame == NONE {
                return None;
            }
            if met.frame == frame {
                return Some(Jump { start, next: self.turns[node].parent_id(), below: self.below(node) });
            }
            node = met.frame;
        }
        None
    }
}

impl<T: Linked> Joined for Remembered<'_, T> {
    type Error = ();

    fn position(&self, turn: Uuid) -> Option<usize> {
        self.links.index_of(self.turns, turn).and_then(|index| self.branch.position(self.turns, index))
    }

    fn reach(&mut self, from: Uuid, limit: usize) -> Result<Reached, ()> {
        let mut node = self.links.index_of(self.turns, from).ok_or(())?;
        let mut climbed = Vec::new();
        let (reached, last) = loop {
            if self.branch.met(node).met() {
                break (node, climbed.last().copied());
            }
            if let Some((reached, last)) = self.climbs.get(node).copied().flatten() {
                break (reached, Some(last));
            }
            if climbed.len() > limit {
                return Err(());
            }
            climbed.push(node);
            match self.links.parent(self.turns, node) {
                Some(Key::At(parent)) => node = parent,
                Some(Key::Id(_)) => return Err(()),
                None => break (NONE, Some(node)),
            }
        };
        if let Some(last) = last.filter(|_| !climbed.is_empty()) {
            self.climbs.resize(self.turns.len(), None);
            for &each in &climbed {
                self.climbs[each] = Some((reached, last));
            }
        }
        let held = if reached == NONE { None } else { self.held_at(reached) };
        Ok(Reached { held, below: last.map(|last| self.below(last)), steps: climbed.len() })
    }

    fn endless(&self) -> Self::Error {}
}
