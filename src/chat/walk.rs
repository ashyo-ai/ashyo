use std::sync::Arc;

use uuid::Uuid;

#[derive(Debug, Clone)]
struct Frame<K> {
    link: K,
    first: K,
    parent: Option<K>,
}

#[derive(Debug, Clone)]
pub(super) struct Walker<K> {
    next: Option<K>,
    frames: Vec<Frame<K>>,
    bounded: bool,
}

pub(super) struct Visit<K> {
    pub(super) level: usize,
    pub(super) frame: Option<K>,
    pub(super) top: Option<K>,
    pub(super) closed: Vec<K>,
}

impl<K: Clone + PartialEq> Walker<K> {
    pub(super) fn chain(from: Option<K>) -> Walker<K> {
        Walker { next: from, frames: Vec::new(), bounded: false }
    }

    pub(super) fn stretch(link: K, first: K, last: K) -> Walker<K> {
        Walker { next: Some(last), frames: vec![Frame { link, first, parent: None }], bounded: true }
    }

    pub(super) fn map<J>(&self, map: impl Fn(&K) -> J) -> Walker<J> {
        let frames = (self.frames.iter())
            .map(|frame| Frame {
                link: map(&frame.link),
                first: map(&frame.first),
                parent: frame.parent.as_ref().map(&map),
            })
            .collect();
        Walker { next: self.next.as_ref().map(&map), frames, bounded: self.bounded }
    }

    pub(super) fn next(&self) -> Option<&K> {
        self.next.as_ref()
    }

    pub(super) fn holds(&self, link: &K) -> bool {
        self.frames.iter().any(|frame| frame.link == *link)
    }

    pub(super) fn broken(&self) -> bool {
        self.next.is_none() && !self.frames.is_empty()
    }

    pub(super) fn visit(&mut self, node: K, parent: Option<K>, stretch: Option<(K, K)>) -> Visit<K> {
        let level = self.frames.len();
        let frame = self.frames.last().map(|frame| frame.link.clone());
        let top = self.frames.first().map(|frame| frame.link.clone());
        if let Some((first, last)) = stretch {
            self.frames.push(Frame { link: node, first, parent });
            self.next = Some(last);
            return Visit { level, frame, top, closed: Vec::new() };
        }
        let closed = match self.frames.iter().position(|frame| frame.first == node) {
            Some(at) => {
                let outer = self.frames[at].parent.clone();
                let closed = self.frames.drain(at..).map(|frame| frame.link).collect();
                self.next = if self.bounded && self.frames.is_empty() { None } else { outer };
                closed
            }
            None => {
                self.next = parent;
                Vec::new()
            }
        };
        Visit { level, frame, top, closed }
    }
}

pub(super) fn walk<K: Clone + PartialEq>(
    mut walker: Walker<K>,
    count: usize,
    node: impl Fn(&K) -> Option<(usize, Option<K>, Option<(K, K)>)>,
) -> Vec<usize> {
    let mut found = Vec::new();
    for _ in 0..count {
        let Some((key, (index, parent, stretch))) = walker.next().and_then(|key| Some((key.clone(), node(key)?)))
        else {
            break;
        };
        if stretch.is_none() {
            found.push(index);
        }
        walker.visit(key, parent, stretch);
    }
    found.reverse();
    found
}

pub(crate) fn shared_positions(
    link: usize,
    (first, last): (usize, usize),
    count: usize,
    node: impl Fn(usize) -> Option<(Option<usize>, Option<(usize, usize)>)>,
) -> Vec<usize> {
    walk(Walker::stretch(link, first, last), count, |&at| node(at).map(|(parent, stretch)| (at, parent, stretch)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Join {
    pub(super) first: usize,
    pub(super) end: usize,
    pub(super) below: Option<Uuid>,
}

pub(super) struct Jump {
    pub(super) start: usize,
    pub(super) next: Option<Uuid>,
    pub(super) below: Uuid,
}

pub(super) struct Held {
    pub(super) top: bool,
    pub(super) end: usize,
    pub(super) jump: Option<Jump>,
}

pub(super) struct Reached {
    pub(super) held: Option<Held>,
    pub(super) below: Option<Uuid>,
    pub(super) steps: usize,
}

pub(super) trait Joined {
    type Error;

    fn position(&self, turn: Uuid) -> Option<usize>;

    fn reach(&mut self, from: Uuid, limit: usize) -> Result<Reached, Self::Error>;

    fn endless(&self) -> Self::Error;
}

pub(super) fn join<B: Joined>(first: Uuid, last: Uuid, branch: &mut B, limit: usize) -> Result<Option<Join>, B::Error> {
    let Some(from) = branch.position(first) else {
        return Ok(None);
    };
    let (mut step, mut below, mut steps) = (Some(last), None, 0);
    while let Some(id) = step {
        let reached = branch.reach(id, limit.saturating_sub(steps))?;
        steps += reached.steps + 1;
        if steps > limit + 1 {
            return Err(branch.endless());
        }
        below = reached.below.or(below);
        let Some(held) = reached.held else {
            return Ok(None);
        };
        if held.top {
            return Ok((from <= held.end).then_some(Join { first: from, end: held.end, below }));
        }
        let Some(jump) = held.jump else {
            return Err(branch.endless());
        };
        if (jump.start..=held.end).contains(&from) {
            return Ok(None);
        }
        (step, below) = (jump.next, Some(jump.below));
    }
    Ok(None)
}

pub(super) trait Linked {
    fn id(&self) -> Uuid;
    fn parent_id(&self) -> Option<Uuid>;
    fn stretch(&self) -> Option<(Uuid, Uuid)>;
}

impl Linked for super::Turn {
    fn id(&self) -> Uuid {
        self.id
    }

    fn parent_id(&self) -> Option<Uuid> {
        self.parent
    }

    fn stretch(&self) -> Option<(Uuid, Uuid)> {
        self.shares.map(|stretch| (stretch.first, stretch.last))
    }
}

impl<T: Linked> Linked for Arc<T> {
    fn id(&self) -> Uuid {
        (**self).id()
    }

    fn parent_id(&self) -> Option<Uuid> {
        (**self).parent_id()
    }

    fn stretch(&self) -> Option<(Uuid, Uuid)> {
        (**self).stretch()
    }
}

pub(super) type Shape = (Uuid, Option<Uuid>, Option<(Uuid, Uuid)>);

impl Linked for Shape {
    fn id(&self) -> Uuid {
        self.0
    }

    fn parent_id(&self) -> Option<Uuid> {
        self.1
    }

    fn stretch(&self) -> Option<(Uuid, Uuid)> {
        self.2
    }
}
