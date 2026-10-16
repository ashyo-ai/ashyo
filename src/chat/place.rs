use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::sync::Arc;

use super::Turn;
use super::walk::{Held, Join, Joined, Jump, Linked, Reached, Walker};

pub(super) const NONE: usize = usize::MAX;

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
pub(super) enum Key<'a> {
    At(usize),
    Id(&'a str),
}

impl Key<'_> {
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

fn key(stored: u32, id: &str) -> Key<'_> {
    match stored {
        UNKNOWN => Key::Id(id),
        index => Key::At(index as usize),
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Links {
    pub(super) at: HashMap<String, usize>,
    nodes: Vec<Node>,
    pending: Vec<usize>,
}

impl Links {
    pub(super) fn indexed<'a>(ids: impl IntoIterator<Item = &'a str>) -> Links {
        let mut links = Links::default();
        for id in ids {
            links.at.entry(id.to_owned()).or_insert(links.nodes.len());
            links.nodes.push(UNLINKED);
        }
        links
    }

    pub(super) fn new<T: Linked>(turns: &[T]) -> Links {
        let mut links = Links::indexed(turns.iter().map(Linked::id));
        for (index, turn) in turns.iter().enumerate() {
            links.link(index, turn);
        }
        links
    }

    fn find(&self, id: &str) -> u32 {
        self.at.get(id).map_or(UNKNOWN, |&index| index as u32)
    }

    pub(super) fn link(&mut self, index: usize, turn: &impl Linked) {
        let parent = turn.parent_id().map_or(UNKNOWN, |id| self.find(id));
        let stretch = turn.stretch().map(|(first, last)| (self.find(first), self.find(last)));
        let (first, last) = stretch.unwrap_or((UNKNOWN, UNKNOWN));
        self.nodes[index] = Node { parent, first, last };
        let parted = turn.parent_id().is_some() && parent == UNKNOWN;
        if parted || stretch.is_some_and(|(first, last)| first == UNKNOWN || last == UNKNOWN) {
            self.pending.push(index);
        }
    }

    pub(super) fn relink(&mut self, index: usize, turn: &Turn) {
        self.pending.retain(|&at| at != index);
        self.link(index, turn);
    }

    fn add(&mut self, turn: &Turn) -> bool {
        if self.at.contains_key(&turn.id) {
            return false;
        }
        self.at.insert(turn.id.clone(), self.nodes.len());
        self.nodes.push(UNLINKED);
        self.link(self.nodes.len() - 1, turn);
        true
    }

    fn extend(&mut self, turns: &[Turn], from: usize) {
        for (offset, turn) in turns[from..].iter().enumerate() {
            self.at.insert(turn.id.clone(), from + offset);
            self.nodes.push(UNLINKED);
        }
        let earlier = mem::take(&mut self.pending);
        for index in (from..turns.len()).chain(earlier) {
            self.link(index, &turns[index]);
        }
    }

    pub(super) fn settle(&mut self, turns: &[Turn]) {
        for index in mem::take(&mut self.pending) {
            self.link(index, &turns[index]);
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

    pub(super) fn parent<'a>(&self, turns: &'a [Turn], index: usize) -> Option<Key<'a>> {
        turns[index].parent.as_deref().map(|id| key(self.nodes[index].parent, id))
    }

    pub(super) fn stretch<'a>(&self, turns: &'a [Turn], index: usize) -> Option<(Key<'a>, Key<'a>)> {
        let node = self.nodes[index];
        turns[index].shares.as_ref().map(|stretch| (key(node.first, &stretch.first), key(node.last, &stretch.last)))
    }

    pub(super) fn key<'a>(&self, id: &'a str) -> Key<'a> {
        self.at.get(id).map_or(Key::Id(id), |&index| Key::At(index))
    }
}

#[derive(Debug, Clone)]
struct Resume {
    walker: Walker<String>,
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
    pub(super) fn walk(turns: &[Turn], links: &Links, leaf: Option<&str>, above: usize) -> Branch {
        let mut branch =
            Branch { path: Vec::new(), above, met: vec![UNMET; turns.len()], links: Vec::new(), resume: None };
        let walker = Walker::chain(leaf.map(str::to_owned));
        branch.go(turns, links, Resume { walker, awaiting: Vec::new() }, true);
        branch
    }

    fn go(&mut self, turns: &[Turn], links: &Links, resume: Resume, fresh: bool) -> bool {
        let Resume { walker: kept, mut awaiting } = resume;
        let mut walker = kept.map(|id| links.key(id));
        let mut events: Vec<(usize, Met, Vec<Key<'_>>)> = Vec::new();
        while let Some(&Key::At(index)) = walker.next() {
            if events.len() > turns.len() || self.met[index].met() {
                walker = Walker::chain(None);
                break;
            }
            let visit = walker.visit(Key::At(index), links.parent(turns, index), links.stretch(turns, index));
            let (frame, top) = (visit.frame.map_or(NONE, Key::index), visit.top.map_or(index, Key::index));
            events.push((index, Met { level: visit.level, frame, top, ..UNMET }, visit.closed));
        }
        let count = events.iter().filter(|(index, ..)| turns[*index].shares.is_none()).count();
        if !fresh && count > self.above {
            return false;
        }
        let mut next = if fresh { self.above + count } else { self.above };
        let mut found = Vec::with_capacity(count);
        for (index, met, closed) in events {
            if turns[index].shares.is_some() {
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
        let owned = |key: &Key<'_>| match *key {
            Key::At(index) => turns[index].id.clone(),
            Key::Id(id) => id.to_owned(),
        };
        self.resume = walker.next().is_some().then(|| Resume { walker: walker.map(owned), awaiting });
        true
    }

    pub(super) fn resume(&mut self, turns: &[Turn], links: &Links) -> bool {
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

    pub(super) fn position(&self, turns: &[Turn], index: usize) -> Option<usize> {
        let met = self.met(index);
        (met.met() && turns[index].shares.is_none()).then_some(met.start)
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
    pub(super) leaf: Option<String>,
    pub(super) branch: Option<Arc<Branch>>,
}

impl Placed {
    pub(super) fn new(turns: &[Turn]) -> Placed {
        Placed { links: Links::new(turns), leaf: None, branch: None }
    }

    pub(super) fn landed(links: Links, leaf: Option<String>, branch: Branch) -> Placed {
        Placed { links, leaf, branch: Some(Arc::new(branch)) }
    }

    pub(super) fn straight(turns: &[Turn]) -> Placed {
        let mut links = Links { at: HashMap::with_capacity(turns.len()), ..Links::default() };
        links.nodes.reserve_exact(turns.len());
        let mut met = Vec::with_capacity(turns.len());
        for (index, turn) in turns.iter().enumerate() {
            links.at.entry(turn.id.clone()).or_insert(index);
            links.nodes.push(Node { parent: index.checked_sub(1).map_or(UNKNOWN, |above| above as u32), ..UNLINKED });
            met.push(Met { start: index, end: index, level: 0, frame: NONE, top: index });
        }
        let branch = Branch { path: (0..turns.len()).collect(), above: 0, met, links: Vec::new(), resume: None };
        Placed { links, leaf: turns.last().map(|turn| turn.id.clone()), branch: Some(Arc::new(branch)) }
    }

    pub(super) fn count(&self) -> usize {
        self.links.count()
    }

    pub(super) fn branch(&self) -> &Branch {
        self.branch.as_ref().expect("the branch was walked")
    }

    pub(super) fn walked(&mut self, turns: &[Turn], leaf: Option<&str>, above: usize) {
        self.branch = Some(Arc::new(Branch::walk(turns, &self.links, leaf, above)));
        self.leaf = leaf.map(str::to_owned);
    }

    pub(super) fn add(&mut self, turn: &Turn, leads: bool) -> bool {
        if !self.links.add(turn) {
            return false;
        }
        let index = self.count() - 1;
        let Some(branch) = self.branch.as_mut().and_then(Arc::get_mut) else {
            self.branch = None;
            return true;
        };
        branch.extend(index, leads);
        if leads {
            self.leaf = Some(turn.id.clone());
        }
        true
    }

    pub(super) fn merged(&mut self, turns: &[Turn], from: usize, above: usize) {
        self.links.extend(turns, from);
        let links = &self.links;
        let resumed = (self.branch.as_mut().and_then(Arc::get_mut))
            .is_some_and(|branch| branch.resume(turns, links) && branch.above == above);
        if !resumed {
            self.branch = None;
        }
    }

    #[cfg(test)]
    pub(super) fn shape(&self) -> impl PartialEq + std::fmt::Debug + use<> {
        let branch = self.branch();
        let mut links = branch.links.clone();
        links.sort_unstable();
        let mut pending = self.links.pending.clone();
        pending.sort_unstable();
        let at: BTreeMap<String, usize> = self.links.at.clone().into_iter().collect();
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
pub struct Joins(pub(super) BTreeMap<String, Join>);

pub(super) struct Remembered<'a> {
    turns: &'a [Turn],
    links: &'a Links,
    branch: &'a Branch,
    climbs: Vec<Option<(usize, usize)>>,
}

impl<'a> Remembered<'a> {
    pub(super) fn new(turns: &'a [Turn], links: &'a Links, branch: &'a Branch) -> Remembered<'a> {
        Remembered { turns, links, branch, climbs: Vec::new() }
    }

    pub(super) fn held(&self, node: &str) -> Option<Held> {
        self.held_at(*self.links.at.get(node)?)
    }

    fn held_at(&self, index: usize) -> Option<Held> {
        let met = self.branch.met(index);
        if !met.met() {
            return None;
        }
        let jump = (met.level > 0).then(|| self.jump(met.frame)).flatten();
        Some(Held { top: met.level == 0, end: met.end, jump })
    }

    pub(super) fn node(&self, id: &str) -> Option<(Option<String>, Option<String>)> {
        let turn = &self.turns[*self.links.at.get(id)?];
        Some((turn.parent.clone(), turn.shares.as_ref().map(|stretch| stretch.first.clone())))
    }

    fn below(&self, index: usize) -> String {
        let turn = &self.turns[index];
        turn.shares.as_ref().map_or_else(|| turn.id.clone(), |stretch| stretch.first.clone())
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
                return Some(Jump { start, next: self.turns[node].parent.clone(), below: self.below(node) });
            }
            node = met.frame;
        }
        None
    }
}

impl Joined for Remembered<'_> {
    type Error = ();

    fn position(&self, turn: &str) -> Option<usize> {
        self.links.at.get(turn).and_then(|&index| self.branch.position(self.turns, index))
    }

    fn reach(&mut self, from: &str, limit: usize) -> Result<Reached, ()> {
        let mut node = *self.links.at.get(from).ok_or(())?;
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
