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

    pub(super) fn next(&self) -> Option<&K> {
        self.next.as_ref()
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

pub(super) trait Linked {
    fn id(&self) -> &str;
    fn parent_id(&self) -> Option<&str>;
    fn stretch(&self) -> Option<(&str, &str)>;
}

impl Linked for super::Turn {
    fn id(&self) -> &str {
        &self.id
    }

    fn parent_id(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    fn stretch(&self) -> Option<(&str, &str)> {
        self.shares.as_ref().map(|stretch| (stretch.first.as_str(), stretch.last.as_str()))
    }
}

pub(super) type Shape<'a> = (&'a str, Option<&'a str>, Option<(&'a str, &'a str)>);

impl Linked for Shape<'_> {
    fn id(&self) -> &str {
        self.0
    }

    fn parent_id(&self) -> Option<&str> {
        self.1
    }

    fn stretch(&self) -> Option<(&str, &str)> {
        self.2
    }
}
