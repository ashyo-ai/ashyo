use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::Turn;
use super::walk::{Held, Join, Joined, Jump, Visit, Walker};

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

#[derive(Debug, Clone)]
struct Resume {
    walker: Walker<String>,
    awaiting: Vec<usize>,
}

#[derive(Debug, Clone)]
pub(super) struct Branch {
    pub(super) path: Vec<usize>,
    pub(super) above: usize,
    met: Vec<Met>,
    resume: Option<Resume>,
}

impl Branch {
    pub(super) fn walk(turns: &[Turn], at: &HashMap<String, usize>, leaf: Option<&str>, above: usize) -> Branch {
        let mut branch = Branch { path: Vec::new(), above, met: vec![UNMET; turns.len()], resume: None };
        let walker = Walker::chain(leaf.map(str::to_owned));
        branch.go(turns, at, Resume { walker, awaiting: Vec::new() }, true);
        branch
    }

    fn go(&mut self, turns: &[Turn], at: &HashMap<String, usize>, resume: Resume, fresh: bool) -> bool {
        let Resume { mut walker, mut awaiting } = resume;
        let mut events: Vec<(usize, Visit<String>)> = Vec::new();
        while let Some(index) = walker.next().and_then(|id| at.get(id)).copied() {
            if events.len() > turns.len() || self.met[index].met() {
                walker = Walker::chain(None);
                break;
            }
            let turn = &turns[index];
            let stretch = turn.shares.as_ref().map(|stretch| (stretch.first.clone(), stretch.last.clone()));
            events.push((index, walker.visit(turn.id.clone(), turn.parent.clone(), stretch)));
        }
        let count = events.iter().filter(|(index, _)| turns[*index].shares.is_none()).count();
        if !fresh && count > self.above {
            return false;
        }
        let mut next = if fresh { self.above + count } else { self.above };
        let resolve = |id: Option<String>, own: usize| id.and_then(|id| at.get(&id).copied()).unwrap_or(own);
        let mut found = Vec::with_capacity(count);
        for (index, visit) in events {
            let (frame, top) = (resolve(visit.frame, NONE), resolve(visit.top, index));
            if turns[index].shares.is_some() {
                self.met[index] = Met { start: NONE, end: NONE, level: visit.level, frame, top };
                awaiting.push(index);
                continue;
            }
            next -= 1;
            self.met[index] = Met { start: next, end: next, level: visit.level, frame, top };
            for link in awaiting.drain(..) {
                self.met[link].end = next;
            }
            for link in visit.closed.iter().filter_map(|id| at.get(id)) {
                self.met[*link].start = next;
            }
            found.push(index);
        }
        found.reverse();
        self.path.splice(0..0, found);
        self.above = next;
        self.resume = walker.next().is_some().then_some(Resume { walker, awaiting });
        true
    }

    pub(super) fn resume(&mut self, turns: &[Turn], at: &HashMap<String, usize>) -> bool {
        self.met.resize(turns.len(), UNMET);
        match self.resume.take() {
            Some(resume) => self.go(turns, at, resume, false),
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
        Branch { path: self.path.iter().map(|&index| map(index)).collect(), above: self.above, met, resume: None }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Placed {
    pub(super) count: usize,
    pub(super) at: HashMap<String, usize>,
    pub(super) leaf: Option<String>,
    pub(super) branch: Option<Arc<Branch>>,
}

impl Placed {
    pub(super) fn new<'a>(ids: impl IntoIterator<Item = &'a str>) -> Placed {
        let mut at = HashMap::new();
        let mut count = 0;
        for id in ids {
            at.entry(id.to_owned()).or_insert(count);
            count += 1;
        }
        Placed { count, at, leaf: None, branch: None }
    }

    pub(super) fn branch(&self) -> &Branch {
        self.branch.as_ref().expect("the branch was walked")
    }

    pub(super) fn walked(&mut self, turns: &[Turn], leaf: Option<&str>, above: usize) {
        self.branch = Some(Arc::new(Branch::walk(turns, &self.at, leaf, above)));
        self.leaf = leaf.map(str::to_owned);
    }

    pub(super) fn add(&mut self, id: &str, leads: bool) -> bool {
        if self.at.contains_key(id) {
            return false;
        }
        self.at.insert(id.to_owned(), self.count);
        let index = self.count;
        self.count += 1;
        let Some(branch) = self.branch.as_mut().and_then(Arc::get_mut) else {
            self.branch = None;
            return true;
        };
        branch.extend(index, leads);
        if leads {
            self.leaf = Some(id.to_owned());
        }
        true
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
    pub(super) turns: &'a [Turn],
    pub(super) at: &'a HashMap<String, usize>,
    pub(super) branch: &'a Branch,
}

impl Remembered<'_> {
    fn jump(&self, frame: usize) -> Option<Jump> {
        let start = self.branch.met(frame).start;
        let mut node = self.branch.turn_at(start)?;
        for _ in 0..=self.turns.len() {
            let met = self.branch.met(node);
            if !met.met() || met.frame == NONE {
                return None;
            }
            if met.frame == frame {
                let turn = &self.turns[node];
                let below = turn.shares.as_ref().map_or_else(|| turn.id.clone(), |stretch| stretch.first.clone());
                return Some(Jump { start, next: turn.parent.clone(), below });
            }
            node = met.frame;
        }
        None
    }
}

impl Joined for Remembered<'_> {
    type Error = ();

    fn position(&self, turn: &str) -> Option<usize> {
        self.at.get(turn).and_then(|&index| self.branch.position(self.turns, index))
    }

    fn held(&self, node: &str) -> Option<Held> {
        let met = self.branch.met(*self.at.get(node)?);
        if !met.met() {
            return None;
        }
        let jump = (met.level > 0).then(|| self.jump(met.frame)).flatten();
        Some(Held { top: met.level == 0, end: met.end, jump })
    }

    fn node(&mut self, id: &str) -> Result<(Option<String>, Option<String>), ()> {
        let turn = &self.turns[*self.at.get(id).ok_or(())?];
        Ok((turn.parent.clone(), turn.shares.as_ref().map(|stretch| stretch.first.clone())))
    }

    fn endless(&self) -> Self::Error {}
}

pub(super) fn walk_turns(turns: &[Turn], at: &HashMap<String, usize>, mut walker: Walker<String>) -> Vec<usize> {
    let mut found = Vec::new();
    let mut steps = 0;
    while let Some(index) = walker.next().and_then(|id| at.get(id)).copied() {
        steps += 1;
        if steps > turns.len() {
            break;
        }
        let turn = &turns[index];
        let stretch = turn.shares.as_ref().map(|stretch| (stretch.first.clone(), stretch.last.clone()));
        walker.visit(turn.id.clone(), turn.parent.clone(), stretch);
        if turn.shares.is_none() {
            found.push(index);
        }
    }
    found.reverse();
    found
}

impl Placement {
    pub(super) fn indexed<'a>(ids: impl IntoIterator<Item = &'a str>) -> Placement {
        Placement(RefCell::new(Some(Arc::new(Placed::new(ids)))))
    }
}
