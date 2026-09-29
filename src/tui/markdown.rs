
use std::ops::Range;
use std::sync::LazyLock;

use ashyo::config::{ColorScheme, Ui};
use mdstream::adapters::pulldown::{PulldownAdapter, PulldownAdapterOptions};
use mdstream::{BlockId, FootnotesMode, MdStream, Options, ReferenceDefinitionsMode, Update};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options as PulldownOptions, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use super::format;
use super::theme::{self, P, fg};

pub const CODE_THEME: &str = "base16-ocean.dark";

/// The syntaxes `syntect` knows and the theme fences are highlighted in, loaded on the first
/// fence highlighted.
static CODE: LazyLock<(SyntaxSet, Theme)> = LazyLock::new(|| {
    let mut themes = ThemeSet::load_defaults();
    let theme = (themes.themes.remove(CODE_THEME)).expect("the theme is bundled");
    (SyntaxSet::load_defaults_newlines(), theme)
});

#[cfg(test)]
thread_local! {
    /// How many blocks this thread turned into lines, which the tests count re-parses by.
    pub static RENDERED_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The four appearance preferences a rendering follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    /// `render_markdown`.
    pub markdown: bool,
    /// `highlight_dialogue`.
    pub dialogue: bool,
    /// `highlight_code_syntax`.
    pub code: bool,
    /// The scheme the rendering's colors are drawn in: `color_scheme`, or the one previewed.
    pub scheme: ColorScheme,
}

impl Flags {
    pub fn new(ui: &Ui) -> Flags {
        Flags {
            markdown: ui.render_markdown,
            dialogue: ui.highlight_dialogue,
            code: ui.highlight_code_syntax,
            scheme: theme::shown(),
        }
    }
}

/// A rendered line, before wrapping: what it says and what is drawn around it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    /// Drawn before its first row, never copied: a list's marker, a quote's bar, a heading's
    /// marks, a fence's padding.
    pub lead: Vec<Span<'static>>,
    /// Drawn before each row it wraps onto, as wide as `lead`.
    pub hang: Vec<Span<'static>>,
    /// What it says, which a selection copies.
    pub spans: Vec<Span<'static>>,
    /// The background its rows are painted in to the width: a fence's.
    pub fill: Option<Color>,
    /// Whether it is a rule, drawn across the width.
    pub rule: bool,
    /// The bytes of the text it was rendered from, which a selection over it copies: the whole
    /// lines of the text it came from; none for a line with no text of its own (a blank, a rule,
    /// a table's border).
    pub source: Option<Range<usize>>,
    /// For each character it says, the byte of the text it was rendered from; none for one
    /// drawn but not said there (a link's address, a table's padding) or changed by parsing (an
    /// escape, an entity).
    pub map: Vec<At>,
}

/// Where a rendered character begins in the text it was rendered from, if it was said there.
pub type At = Option<usize>;

/// `count` characters said nowhere in the text.
fn nowhere(count: usize) -> Vec<At> {
    vec![None; count]
}

impl Line {
    /// What it says.
    pub fn text(&self) -> String {
        self.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The columns its lead takes.
    pub fn lead_width(&self) -> usize {
        self.lead
            .iter()
            .map(|span| format::width(&span.content))
            .sum()
    }
}

/// The blank line between two blocks.
static BLANK: Line = Line {
    lead: Vec::new(),
    hang: Vec::new(),
    spans: Vec::new(),
    fill: None,
    rule: false,
    source: None,
    map: Vec::new(),
};

/// A text's rendering, kept while the text only grows and the flags hold.
pub struct Rendering {
    flags: Flags,
    /// The style the text is drawn in before markdown styles it.
    base: Style,
    /// The text rendered so far.
    text: String,
    /// Whether the text was settled, so nothing more can be fed.
    finished: bool,
    body: Body,
}

enum Body {
    /// Markdown off: plain paragraphs, drawn afresh on every change.
    Plain(Vec<Line>),
    Markdown(Box<Markdown>),
}

/// The stream a markdown text is fed to, its adapter, the bytes of the text and the lines of
/// each of its committed blocks, its pending block's lines, and where the committed blocks end
/// in the text.
struct Markdown {
    stream: MdStream,
    adapter: PulldownAdapter,
    /// The text fed so far with its line endings as the stream normalizes them, which the
    /// blocks are found in; their ranges are its bytes, their lines' the text's own.
    normal: Normal,
    blocks: Vec<(BlockId, Range<usize>, Vec<Line>)>,
    pending: Vec<Line>,
    end: usize,
}

/// A text with `\r\n` and a lone `\r` turned into `\n`, as `mdstream` turns them, and the byte of
/// the text each of its bytes came from.
#[derive(Default)]
struct Normal {
    text: String,
    origin: Vec<usize>,
    /// The byte of a `\r` the text ended in, which the next text decides.
    cr: Option<usize>,
}

impl Normal {
    /// Add `rest`, the text's bytes `at` on.
    fn feed(&mut self, rest: &str, at: usize) {
        for (i, c) in rest.char_indices() {
            if let Some(cr) = self.cr.take() {
                self.push('\n', cr);
                if c == '\n' {
                    continue;
                }
            }
            if c == '\r' {
                self.cr = Some(at + i);
            } else {
                self.push(c, at + i);
            }
        }
    }

    /// End the text: a `\r` it ended in is a line ending.
    fn finish(&mut self) {
        if let Some(cr) = self.cr.take() {
            self.push('\n', cr);
        }
    }

    fn push(&mut self, c: char, at: usize) {
        self.text.push(c);
        self.origin.extend((0..c.len_utf8()).map(|i| at + i));
    }

    /// The byte of the text the byte `at` of this one came from; the text's end, `end`, past
    /// the last.
    fn place(&self, at: usize, end: usize) -> usize {
        self.origin.get(at).copied().unwrap_or(end)
    }

    /// `lines`, whose bytes are this text's, with the text's own.
    fn place_lines(&self, mut lines: Vec<Line>, end: usize) -> Vec<Line> {
        for line in &mut lines {
            if let Some(source) = &mut line.source {
                *source = self.place(source.start, end)..self.place(source.end, end);
            }
            for at in line.map.iter_mut().flatten() {
                *at = self.place(*at, end);
            }
        }
        lines
    }

    /// Where `raw`, a block's text, is in this one from `from`: the bytes after `from` it is
    /// found at, else as many bytes from `from` as there are, cut back to a character's end.
    fn find(&self, from: usize, raw: &str) -> Range<usize> {
        let text = &self.text;
        let start = from + text[from..].find(raw).unwrap_or(0);
        start..text.floor_char_boundary((start + raw.len()).min(text.len()))
    }
}

impl Markdown {
    fn new() -> Markdown {
        let options = Options {
            footnotes: FootnotesMode::Invalidate,
            reference_definitions: ReferenceDefinitionsMode::Invalidate,
            ..Options::default()
        };
        let pulldown = PulldownOptions::ENABLE_TABLES
            | PulldownOptions::ENABLE_STRIKETHROUGH
            | PulldownOptions::ENABLE_TASKLISTS;
        Markdown {
            stream: MdStream::new(options),
            adapter: PulldownAdapter::new(PulldownAdapterOptions {
                pulldown,
                prefer_display_for_pending: true,
            }),
            normal: Normal::default(),
            blocks: Vec::new(),
            pending: Vec::new(),
            end: 0,
        }
    }

    /// Take in what `update` brought: its committed blocks parsed once, the blocks a late
    /// reference definition changed parsed again, and the pending block drawn from its display
    /// unless the text is `settling`, when the finish commits it next; each block found in the
    /// normalized text after the blocks before it, its lines placed in the text fed so far, whose
    /// end is `end`.
    fn apply(&mut self, update: &Update, end: usize, settling: bool, look: (Flags, Style)) {
        if update.reset {
            self.blocks.clear();
            self.end = 0;
        }
        self.adapter.apply_update(update);
        let normal = &self.normal;
        let rendered = |events: &[Event<'static>], range: Range<usize>| {
            normal.place_lines(render(events, (&normal.text, range), look), end)
        };
        for block in &update.committed {
            let events = self.adapter.committed_events(block.id).unwrap_or(&[]);
            let range = normal.find(self.end, &block.raw);
            self.end = range.end;
            let lines = rendered(events, range.clone());
            self.blocks.push((block.id, range, lines));
        }
        for id in &update.invalidated {
            let events = self.adapter.committed_events(*id).unwrap_or(&[]);
            if let Some((_, range, lines)) = self.blocks.iter_mut().find(|(each, ..)| each == id) {
                *lines = rendered(events, range.clone());
            }
        }
        self.pending = match &update.pending {
            Some(_) if settling => Vec::new(),
            Some(pending) => {
                let events = self.adapter.parse_pending(pending);
                rendered(&events, normal.find(self.end, &pending.raw))
            }
            None => Vec::new(),
        };
    }
}

impl Rendering {
    /// Nothing rendered yet of a text drawn in `base`, under `flags`.
    pub fn new(flags: Flags, base: Style) -> Rendering {
        Rendering {
            flags,
            base,
            text: String::new(),
            finished: false,
            body: if flags.markdown {
                Body::Markdown(Box::new(Markdown::new()))
            } else {
                Body::Plain(Vec::new())
            },
        }
    }

    /// Bring the rendering to `text` drawn in `base` under `flags`: what `text` adds to the text
    /// rendered fed to the stream while it is `streaming`, and the stream finished once it is
    /// not; anything else, a text that is not the rendered one grown, another base, or other
    /// flags, rendered afresh.
    pub fn update(&mut self, text: &str, base: Style, flags: Flags, streaming: bool) {
        let grown = text.starts_with(self.text.as_str()) && !(self.finished && text != self.text);
        if flags != self.flags || base != self.base || !grown {
            *self = Rendering::new(flags, base);
        }
        let rest = &text[self.text.len()..];
        match &mut self.body {
            Body::Markdown(markdown) => {
                if !rest.is_empty() {
                    markdown.normal.feed(rest, self.text.len());
                    let update = markdown.stream.append(rest);
                    markdown.apply(&update, text.len(), !streaming, (self.flags, self.base));
                }
                if !streaming && !self.finished {
                    markdown.normal.finish();
                    let update = markdown.stream.finalize();
                    markdown.apply(&update, text.len(), false, (self.flags, self.base));
                    self.finished = true;
                }
            }
            Body::Plain(lines) => {
                if !rest.is_empty() {
                    *lines = plain(text, self.flags, self.base);
                }
            }
        }
        if !rest.is_empty() {
            self.text.push_str(rest);
        }
    }

    /// Its lines in order, a blank line between two blocks.
    pub fn lines(&self) -> Vec<&Line> {
        let blocks: Vec<&[Line]> = match &self.body {
            Body::Plain(lines) => vec![lines],
            Body::Markdown(markdown) => (markdown.blocks.iter())
                .map(|(.., lines)| lines.as_slice())
                .chain([markdown.pending.as_slice()])
                .collect(),
        };
        let mut lines = Vec::new();
        for block in blocks.into_iter().filter(|block| !block.is_empty()) {
            if !lines.is_empty() {
                lines.push(&BLANK);
            }
            lines.extend(block);
        }
        lines
    }
}

/// How markdown's elements are drawn: patches over the style of the text they are in.
mod look {
    use super::*;

    pub fn emphasis() -> Style {
        Style::new().add_modifier(Modifier::ITALIC)
    }
    pub fn strong() -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }
    pub fn strikethrough() -> Style {
        Style::new().add_modifier(Modifier::CROSSED_OUT)
    }
    pub fn code() -> Style {
        fg(P.success)
    }
    pub fn link() -> Style {
        fg(P.user).add_modifier(Modifier::UNDERLINED)
    }
    pub fn heading() -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }
    pub fn quote() -> Style {
        fg(P.dim)
    }
    /// A table's header row.
    pub fn header() -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }
    pub fn dialogue() -> Style {
        fg(P.accent).remove_modifier(Modifier::DIM)
    }
    pub fn action() -> Style {
        Style::new().add_modifier(Modifier::ITALIC | Modifier::DIM)
    }
    /// Emphasis inside dialogue: italic in the dialogue's color.
    pub fn dialogue_emphasis() -> Style {
        dialogue().add_modifier(Modifier::ITALIC)
    }
    /// What is drawn around the text: markers, bars, a link's address.
    pub fn mark() -> Style {
        fg(P.muted)
    }
    /// A fence's background when it is not highlighted.
    pub fn fence() -> Color {
        P.selected_bg
    }
}

#[derive(Debug, Clone)]
enum Inline {
    /// Text, with where each of its characters was said.
    Text(String, Vec<At>),
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    /// Drawn in its style whatever dialogue does: inline code, a strikethrough, a link.
    Fixed(Style, Vec<Inline>),
    Break,
}

/// The text `inlines` say, breaks aside.
fn said(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(text, _) => out.push_str(text),
            Inline::Emphasis(children) | Inline::Strong(children) | Inline::Fixed(_, children) => {
                out.push_str(&said(children));
            }
            Inline::Break => {}
        }
    }
    out
}

/// Spans, and where each of their characters was said.
type Spans = (Vec<Span<'static>>, Vec<At>);

/// Spans broken into lines.
struct Lines(Vec<Spans>);

impl Lines {
    fn new() -> Lines {
        Lines(vec![(Vec::new(), Vec::new())])
    }

    fn push(&mut self, text: &str, style: Style, at: &[At]) {
        if !text.is_empty() {
            let (spans, map) = self.0.last_mut().expect("there is always a line");
            spans.push(Span::styled(text.to_owned(), style));
            map.extend_from_slice(at);
        }
    }

    fn line_break(&mut self) {
        self.0.push((Vec::new(), Vec::new()));
    }
}

/// `inlines` drawn as markdown styles them, in `style`.
fn flatten(inlines: &[Inline], style: Style, out: &mut Lines) {
    for inline in inlines {
        match inline {
            Inline::Text(text, at) => out.push(text, style, at),
            Inline::Emphasis(children) => flatten(children, style.patch(look::emphasis()), out),
            Inline::Strong(children) => flatten(children, style.patch(look::strong()), out),
            Inline::Fixed(patch, children) => flatten(children, style.patch(*patch), out),
            Inline::Break => out.line_break(),
        }
    }
}

/// What a literal `*` opened: an action outside dialogue, emphasis inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Italic {
    Action,
    Emphasis,
}

struct Walk {
    /// The container's text, which the closers are looked for in.
    source: Vec<char>,
    /// The character of `source` the walk is at.
    position: usize,
    dialogue: bool,
    italic: Option<Italic>,
    buffer: String,
    buffer_at: Vec<At>,
}

impl Walk {
    fn new(inlines: &[Inline]) -> Walk {
        Walk {
            source: said(inlines).chars().collect(),
            position: 0,
            dialogue: false,
            italic: None,
            buffer: String::new(),
            buffer_at: Vec::new(),
        }
    }

    /// Whether `c` follows the walk's position in the container's text.
    fn follows(&self, c: char) -> bool {
        (self.source.iter().skip(self.position + 1)).any(|&each| each == c)
    }

    /// The patch the text buffered is drawn in: its italics', else dialogue's.
    fn mode(&self) -> Style {
        match self.italic {
            Some(Italic::Action) => look::action(),
            Some(Italic::Emphasis) => look::dialogue_emphasis(),
            None if self.dialogue => look::dialogue(),
            None => Style::new(),
        }
    }

    fn flush(&mut self, style: Style, out: &mut Lines) {
        let text = std::mem::take(&mut self.buffer);
        let at = std::mem::take(&mut self.buffer_at);
        out.push(&text, style.patch(self.mode()), &at);
    }

    fn children(&mut self, inlines: &[Inline], style: Style, out: &mut Lines) {
        for inline in inlines {
            match inline {
                Inline::Text(text, at) => self.text(text, at, style, out),
                Inline::Emphasis(children) => {
                    self.flush(style, out);
                    let text = said(children);
                    let trimmed = text.trim();
                    let quoted = (trimmed.starts_with('"') && trimmed.ends_with('"'))
                        || (trimmed.starts_with('“') && trimmed.ends_with('”'));
                    let patch = if !self.dialogue && !quoted {
                        look::action()
                    } else {
                        look::emphasis()
                    };
                    let style = style.patch(patch);
                    self.children(children, style, out);
                    self.flush(style, out);
                }
                Inline::Strong(children) => {
                    self.flush(style, out);
                    let style = style.patch(look::strong());
                    self.children(children, style, out);
                    self.flush(style, out);
                }
                Inline::Fixed(patch, children) => {
                    self.flush(style, out);
                    flatten(children, style.patch(*patch), out);
                    self.position += said(children).chars().count();
                }
                Inline::Break => {
                    self.flush(style, out);
                    out.line_break();
                }
            }
        }
    }

    fn text(&mut self, text: &str, at: &[At], style: Style, out: &mut Lines) {
        for (c, &at) in text.chars().zip(at) {
            match c {
                '"' | '“' | '”' => {
                    let closer = if c == '“' { '”' } else { c };
                    if !self.dialogue && !self.follows(closer) {
                        self.buffer.push(c);
                        self.buffer_at.push(at);
                    } else {
                        self.flush(style, out);
                        let mut quote = [0; 4];
                        let quote = c.encode_utf8(&mut quote);
                        out.push(quote, style.patch(look::dialogue()), &[at]);
                        self.dialogue = !self.dialogue;
                    }
                }
                '*' => {
                    if self.italic.is_none() && !self.follows('*') {
                        self.buffer.push(c);
                        self.buffer_at.push(at);
                    } else {
                        self.flush(style, out);
                        self.italic = match self.italic {
                            Some(_) => None,
                            None if self.dialogue => Some(Italic::Emphasis),
                            None => Some(Italic::Action),
                        };
                    }
                }
                _ => {
                    self.buffer.push(c);
                    self.buffer_at.push(at);
                }
            }
            self.position += 1;
        }
    }
}

fn inline_lines(inlines: &[Inline], style: Style, dialogue: bool) -> Vec<Spans> {
    let mut out = Lines::new();
    if dialogue {
        let mut walk = Walk::new(inlines);
        walk.children(inlines, style, &mut out);
        walk.flush(style, &mut out);
    } else {
        flatten(inlines, style, &mut out);
    }
    out.0
}

fn plain(text: &str, flags: Flags, base: Style) -> Vec<Line> {
    let mut lines = Vec::new();
    for paragraph in paragraphs(text) {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let mut inlines = Vec::new();
        let mut sources = Vec::new();
        let mut at = paragraph.as_ptr() as usize - text.as_ptr() as usize;
        for (n, line) in paragraph.split('\n').enumerate() {
            if n > 0 {
                inlines.push(Inline::Break);
            }
            let said = line.strip_suffix('\r').unwrap_or(line);
            let map = said.char_indices().map(|(i, _)| Some(at + i)).collect();
            inlines.push(Inline::Text(said.to_owned(), map));
            sources.push(at..at + said.len());
            at += line.len() + 1;
        }
        let rendered = inline_lines(&inlines, base, flags.dialogue);
        for ((spans, map), source) in rendered.into_iter().zip(sources) {
            lines.push(Line {
                spans,
                source: Some(source),
                map,
                ..Line::default()
            });
        }
    }
    lines
}

fn paragraphs(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let newline = |at: usize| -> Option<usize> {
        let at = if bytes.get(at) == Some(&b'\r') {
            at + 1
        } else {
            at
        };
        (bytes.get(at) == Some(&b'\n')).then_some(at + 1)
    };
    let mut pieces = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < bytes.len() {
        if let Some(second) = newline(at).and_then(newline) {
            let mut end = second;
            while bytes.get(end) == Some(&b'\n') {
                end += 1;
            }
            pieces.push(&text[start..at]);
            start = end;
            at = end;
        } else {
            at += 1;
        }
    }
    pieces.push(&text[start..]);
    pieces.retain(|piece| !piece.is_empty());
    pieces
}

/// A container a block sits in.
enum Container {
    Quote,
    Item {
        marker: Vec<Span<'static>>,
        width: usize,
        /// Whether its first line, which its marker is drawn before, was drawn.
        started: bool,
    },
}

/// A list being drawn: its next item's number, none for bullets.
struct List {
    next: Option<u64>,
}

/// An inline element being gathered.
enum Frame {
    Emphasis,
    Strong,
    Strikethrough,
    Link(String),
    Image(String),
}

/// A table being gathered: its columns' alignments, its header's cells, and its rows', each
/// row's with the line of the text it came from.
struct Table {
    alignments: Vec<Alignment>,
    head: Vec<Spans>,
    head_source: Option<Range<usize>>,
    rows: Vec<Vec<Spans>>,
    sources: Vec<Option<Range<usize>>>,
    row: Vec<Spans>,
}

/// A fence being gathered: its language and its text.
struct Fence {
    language: String,
    text: String,
    at: Vec<At>,
}

/// What renders a block's events into lines.
struct Renderer<'a> {
    /// The block's text, the whole text's bytes `offset` on.
    raw: &'a str,
    offset: usize,
    /// Where in `raw` the next text looked for is looked for from, and the bytes of `raw` the
    /// texts found since the last line was drawn span.
    cursor: usize,
    span: Option<Range<usize>>,
    flags: Flags,
    base: Style,
    lines: Vec<Line>,
    containers: Vec<Container>,
    lists: Vec<List>,
    frames: Vec<(Frame, Vec<Inline>)>,
    inlines: Vec<Inline>,
    /// A heading's level while one is gathered.
    heading: Option<usize>,
    table: Option<Table>,
    fence: Option<Fence>,
    html: bool,
    /// Whether a block ended, so the next one begins after a blank line.
    gap: bool,
}

/// `events`, a block's, as lines drawn in `base` under `flags`, each mapped back to the lines of
/// `text` it came from, the block being its bytes `range`.
fn render(
    events: &[Event<'static>],
    (text, range): (&str, Range<usize>),
    (flags, base): (Flags, Style),
) -> Vec<Line> {
    #[cfg(test)]
    RENDERED_BLOCKS.with(|count| count.set(count.get() + 1));
    let mut renderer = Renderer {
        raw: &text[range.clone()],
        offset: range.start,
        cursor: 0,
        span: None,
        flags,
        base,
        lines: Vec::new(),
        containers: Vec::new(),
        lists: Vec::new(),
        frames: Vec::new(),
        inlines: Vec::new(),
        heading: None,
        table: None,
        fence: None,
        html: false,
        gap: false,
    };
    for event in events {
        renderer.event(event);
    }
    renderer.flush_inline();
    renderer.lines
}

impl Renderer<'_> {
    /// Find `said`, an event's text, in the block's text after the texts found before it, and
    /// add where it is to the span of the line being gathered; a text changed by parsing, an
    /// escape or an entity, is not found and adds nothing. Returns where each of its characters
    /// was said.
    fn locate(&mut self, said: &str) -> Vec<At> {
        let Some(at) = self.raw[self.cursor..]
            .find(said)
            .filter(|_| !said.is_empty())
        else {
            return nowhere(said.chars().count());
        };
        let found = self.cursor + at..self.cursor + at + said.len();
        self.cursor = found.end;
        self.span = Some(match self.span.take() {
            Some(span) => span.start.min(found.start)..span.end.max(found.end),
            None => found.clone(),
        });
        let start = self.offset + found.start;
        said.char_indices().map(|(i, _)| Some(start + i)).collect()
    }

    /// The bytes of the whole text each of `count` lines came from, given the `span` of the
    /// block's text its texts were found in: the lines of the text the span touches, one each
    /// when there are as many as the lines, else all of them for each; none without a span.
    fn source_lines(&self, span: Option<Range<usize>>, count: usize) -> Vec<Option<Range<usize>>> {
        let Some(span) = span else {
            return vec![None; count];
        };
        let raw = self.raw;
        let start = raw[..span.start].rfind('\n').map_or(0, |at| at + 1);
        let end = raw[span.end..]
            .find('\n')
            .map_or(raw.len(), |at| span.end + at);
        let mut lines = Vec::new();
        let mut at = start;
        for line in raw[start..end].split('\n') {
            let said = line.strip_suffix('\r').unwrap_or(line);
            lines.push(Some(self.offset + at..self.offset + at + said.len()));
            at += line.len() + 1;
        }
        if lines.len() == count {
            lines
        } else {
            vec![Some(self.offset + start..self.offset + end); count]
        }
    }

    /// The style the text of the innermost container is drawn in.
    fn style(&self) -> Style {
        let quoted =
            (self.containers.iter()).any(|container| matches!(container, Container::Quote));
        if quoted {
            self.base.patch(look::quote())
        } else {
            self.base
        }
    }

    /// What the containers draw before a line: the first line of an item its marker, else its
    /// indent; and before the rows it wraps onto.
    fn leads(&mut self, first: bool) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut lead = Vec::new();
        let mut hang = Vec::new();
        for container in &mut self.containers {
            match container {
                Container::Quote => {
                    lead.push(Span::styled("│ ", look::mark()));
                    hang.push(Span::styled("│ ", look::mark()));
                }
                Container::Item {
                    marker,
                    width,
                    started,
                } => {
                    if first && !*started {
                        lead.extend(marker.iter().cloned());
                        *started = true;
                    } else {
                        lead.push(Span::raw(" ".repeat(*width)));
                    }
                    hang.push(Span::raw(" ".repeat(*width)));
                }
            }
        }
        (lead, hang)
    }

    /// Add a line saying `spans`, rendered from the bytes `source` of the text, with `before`
    /// after the containers' lead and hang.
    fn line(
        &mut self,
        (spans, map): Spans,
        before: Vec<Span<'static>>,
        fill: Option<Color>,
        source: Option<Range<usize>>,
    ) {
        let (mut lead, mut hang) = self.leads(true);
        let width: usize = before.iter().map(|span| format::width(&span.content)).sum();
        lead.extend(before.iter().cloned());
        hang.push(Span::styled(
            " ".repeat(width),
            before.last().map_or(Style::new(), |span| span.style),
        ));
        self.lines.push(Line {
            lead,
            hang,
            spans,
            fill,
            rule: false,
            source,
            map,
        });
    }

    /// Begin a block: after a blank line if one ended before it.
    fn begin_block(&mut self) {
        self.flush_inline();
        if std::mem::take(&mut self.gap) {
            let (_, hang) = self.leads(false);
            self.lines.push(Line {
                lead: hang.clone(),
                hang,
                ..Line::default()
            });
        }
    }

    fn end_block(&mut self) {
        self.flush_inline();
        self.gap = true;
    }

    /// Put an inline in the innermost element being gathered.
    fn push(&mut self, inline: Inline) {
        if matches!(&inline, Inline::Text(text, _) if text.is_empty()) {
            return;
        }
        let target = match self.frames.last_mut() {
            Some((_, children)) => children,
            None => &mut self.inlines,
        };
        match (target.last_mut(), inline) {
            (Some(Inline::Text(text, at)), Inline::Text(more, more_at)) => {
                text.push_str(&more);
                at.extend(more_at);
            }
            (_, inline) => target.push(inline),
        }
    }

    /// Draw the inline content gathered: a heading's, else a paragraph's, a list item's, or an
    /// HTML block's, which dialogue is highlighted over.
    fn flush_inline(&mut self) {
        let mut inlines = std::mem::take(&mut self.inlines);
        let span = self.span.take();
        while matches!(inlines.last(), Some(Inline::Break)) {
            inlines.pop();
        }
        if inlines.is_empty() {
            return;
        }
        let (rendered, before) = match self.heading {
            Some(level) => {
                let style = self.style().patch(look::heading());
                let marks = Span::styled(format!("{} ", "#".repeat(level)), look::mark());
                (inline_lines(&inlines, style, false), vec![marks])
            }
            None => {
                let style = self.style();
                (
                    inline_lines(&inlines, style, self.flags.dialogue),
                    Vec::new(),
                )
            }
        };
        let sources = self.source_lines(span, rendered.len());
        for (spans, source) in rendered.into_iter().zip(sources) {
            self.line(spans, before.clone(), None, source);
        }
    }

    fn event(&mut self, event: &Event<'static>) {
        if self.fence.is_some() {
            match event {
                Event::Text(text) => {
                    let at = self.locate(text);
                    let fence = self.fence.as_mut().expect("a fence is gathered");
                    fence.text.push_str(text);
                    fence.at.extend(at);
                }
                Event::End(TagEnd::CodeBlock) => {
                    let fence = self.fence.take().expect("a fence is gathered");
                    self.fence_lines(&fence);
                    self.end_block();
                }
                _ => {}
            }
            return;
        }
        if let Some(table) = &mut self.table
            && !matches!(event, Event::End(TagEnd::Table))
        {
            match event {
                Event::End(TagEnd::TableHead) => {
                    table.head = std::mem::take(&mut table.row);
                    let span = self.span.take();
                    let source = self.source_lines(span, 1).pop().flatten();
                    let table = self.table.as_mut().expect("a table is gathered");
                    table.head_source = source;
                }
                Event::End(TagEnd::TableRow) => {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                    let span = self.span.take();
                    let source = self.source_lines(span, 1).pop().flatten();
                    let table = self.table.as_mut().expect("a table is gathered");
                    table.sources.push(source);
                }
                Event::End(TagEnd::TableCell) => {
                    let inlines = std::mem::take(&mut self.inlines);
                    let mut out = Lines::new();
                    flatten(&inlines, Style::new(), &mut out);
                    let cell =
                        (out.0.into_iter()).fold((Vec::new(), Vec::new()), |mut cell, line| {
                            cell.0.extend(line.0);
                            cell.1.extend(line.1);
                            cell
                        });
                    let table = self.table.as_mut().expect("a table is gathered");
                    table.row.push(cell);
                }
                Event::Start(Tag::TableHead | Tag::TableRow | Tag::TableCell) => {}
                _ => self.inline_event(event),
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(*end),
            Event::Rule => {
                self.begin_block();
                let (lead, hang) = self.leads(true);
                self.lines.push(Line {
                    lead,
                    hang,
                    rule: true,
                    ..Line::default()
                });
                self.end_block();
            }
            Event::TaskListMarker(checked) => {
                if let Some(Container::Item { marker, width, .. }) = self.containers.last_mut() {
                    *marker = if *checked {
                        vec![
                            Span::styled("[", look::mark()),
                            Span::styled("✓", fg(P.accent)),
                            Span::styled("] ", look::mark()),
                        ]
                    } else {
                        vec![Span::styled("[ ] ", look::mark())]
                    };
                    *width = 4;
                }
            }
            Event::Html(text) if self.html => {
                let mut at = self.locate(text).into_iter();
                for (n, line) in text.split('\n').enumerate() {
                    if n > 0 {
                        at.next();
                        self.push(Inline::Break);
                    }
                    let map = at.by_ref().take(line.chars().count()).collect();
                    self.push(Inline::Text(line.to_owned(), map));
                }
            }
            _ => self.inline_event(event),
        }
    }

    /// An inline event: text, code, HTML as its text, a break.
    fn inline_event(&mut self, event: &Event<'static>) {
        match event {
            Event::Text(text)
            | Event::Html(text)
            | Event::InlineHtml(text)
            | Event::InlineMath(text)
            | Event::DisplayMath(text)
            | Event::FootnoteReference(text) => {
                let at = self.locate(text);
                self.push(Inline::Text(text.to_string(), at));
            }
            Event::Code(code) => {
                let at = self.locate(code);
                self.push(Inline::Fixed(
                    look::code(),
                    vec![Inline::Text(code.to_string(), at)],
                ));
            }
            Event::SoftBreak | Event::HardBreak => self.push(Inline::Break),
            Event::Start(Tag::Emphasis) => self.frames.push((Frame::Emphasis, Vec::new())),
            Event::Start(Tag::Strong) => self.frames.push((Frame::Strong, Vec::new())),
            Event::Start(Tag::Strikethrough) => {
                self.frames.push((Frame::Strikethrough, Vec::new()));
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                self.frames
                    .push((Frame::Link(dest_url.to_string()), Vec::new()));
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                self.frames
                    .push((Frame::Image(dest_url.to_string()), Vec::new()));
            }
            Event::End(
                TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image,
            ) => self.end_frame(),
            _ => {}
        }
    }

    /// Close the innermost inline element gathered: a link, or an image as its link, drawn with
    /// its address after it when that is not what it says.
    fn end_frame(&mut self) {
        let Some((frame, children)) = self.frames.pop() else {
            return;
        };
        let (url, children) = match frame {
            Frame::Emphasis => return self.push(Inline::Emphasis(children)),
            Frame::Strong => return self.push(Inline::Strong(children)),
            Frame::Strikethrough => {
                return self.push(Inline::Fixed(look::strikethrough(), children));
            }
            Frame::Link(url) => (url, children),
            Frame::Image(url) => {
                let alt = said(&children);
                let label = if alt.trim().is_empty() {
                    let count = url.chars().count();
                    vec![Inline::Text(url.clone(), nowhere(count))]
                } else {
                    children
                };
                (url, label)
            }
        };
        let label = said(&children);
        self.push(Inline::Fixed(look::link(), children));
        if !url.is_empty() && label != url {
            let address = format!(" ({url})");
            let count = address.chars().count();
            let address = vec![Inline::Text(address, nowhere(count))];
            self.push(Inline::Fixed(look::mark(), address));
        }
    }

    fn start(&mut self, tag: &Tag<'static>) {
        match tag {
            Tag::Paragraph => self.begin_block(),
            Tag::Heading { level, .. } => {
                self.begin_block();
                self.heading = Some(*level as usize);
            }
            Tag::BlockQuote(_) => {
                self.begin_block();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.begin_block();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.fence = Some(Fence {
                    language,
                    text: String::new(),
                    at: Vec::new(),
                });
            }
            Tag::HtmlBlock => {
                self.begin_block();
                self.html = true;
            }
            Tag::List(start) => {
                if self.in_item() {
                    self.flush_inline();
                } else {
                    self.begin_block();
                }
                self.lists.push(List { next: *start });
            }
            Tag::Item => {
                self.flush_inline();
                let depth = self.lists.len().saturating_sub(1);
                let list = self.lists.last_mut();
                let text = match list.and_then(|list| list.next.as_mut()) {
                    Some(next) => {
                        let text = format!("{next}. ");
                        *next += 1;
                        text
                    }
                    None => format!("{} ", ["•", "◦", "▪"][depth % 3]),
                };
                self.containers.push(Container::Item {
                    width: format::width(&text),
                    marker: vec![Span::styled(text, look::mark())],
                    started: false,
                });
            }
            Tag::Table(alignments) => {
                self.begin_block();
                self.table = Some(Table {
                    alignments: alignments.clone(),
                    head: Vec::new(),
                    head_source: None,
                    rows: Vec::new(),
                    sources: Vec::new(),
                    row: Vec::new(),
                });
            }
            _ => self.inline_event(&Event::Start(tag.clone())),
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Paragraph => self.end_block(),
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.heading = None;
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.containers.pop();
                self.gap = true;
            }
            TagEnd::HtmlBlock => {
                self.end_block();
                self.html = false;
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.lists.pop();
                self.gap = !self.in_item();
            }
            TagEnd::Item => {
                self.flush_inline();
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table_lines(table);
                }
                self.gap = true;
            }
            _ => self.inline_event(&Event::End(end)),
        }
    }

    fn in_item(&self) -> bool {
        (self.containers.iter()).any(|container| matches!(container, Container::Item { .. }))
    }

    /// A fence's lines: highlighted on its theme's background when the flags highlight code and
    /// `syntect` knows its language, else plain on the fence's own.
    fn fence_lines(&mut self, fence: &Fence) {
        let text = fence.text.strip_suffix('\n').unwrap_or(&fence.text);
        let highlighted = (self.flags.code && !fence.language.is_empty())
            .then(|| highlight(text, &fence.language))
            .flatten();
        let (lines, background) = match highlighted {
            Some(highlighted) => highlighted,
            None => {
                let style = self.base.bg(look::fence());
                let lines = (text.split('\n'))
                    .map(|line| vec![Span::styled(line.to_owned(), style)])
                    .collect();
                (lines, look::fence())
            }
        };
        let pad = Span::styled(" ", Style::new().bg(background));
        let span = self.span.take();
        let sources = self.source_lines(span, lines.len());
        let mut at = fence.at.iter().copied();
        for (n, (spans, source)) in lines.into_iter().zip(sources).enumerate() {
            if n > 0 {
                at.next();
            }
            let count = spans.iter().map(|span| span.content.chars().count()).sum();
            let map = at.by_ref().take(count).collect();
            self.line((spans, map), vec![pad.clone()], Some(background), source);
        }
    }

    /// A table's lines: its cells padded to their columns' widths as the columns align them,
    /// `│` between them, the header bold over a rule.
    fn table_lines(&mut self, table: Table) {
        let width = |cell: &Spans| -> usize {
            (cell.0.iter())
                .map(|span| format::width(&span.content))
                .sum()
        };
        let columns = (table.rows.iter())
            .chain([&table.head])
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        let widths: Vec<usize> = (0..columns)
            .map(|column| {
                (table.rows.iter().chain([&table.head]))
                    .filter_map(|row| row.get(column))
                    .map(width)
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let style = self.style();
        let border = fg(P.border);
        let empty = (Vec::new(), Vec::new());
        let row_line = |row: &[Spans], patch: Style| -> Spans {
            let mut spans = Vec::new();
            let mut map = Vec::new();
            let mut drawn = |span: Span<'static>, at: Option<&[At]>| {
                match at {
                    Some(at) => map.extend_from_slice(at),
                    None => map.extend(nowhere(span.content.chars().count())),
                }
                spans.push(span);
            };
            for (column, &column_width) in widths.iter().enumerate() {
                if column > 0 {
                    drawn(Span::styled(" │ ", border), None);
                }
                let cell = row.get(column).unwrap_or(&empty);
                let room = column_width - width(cell);
                let before = match table.alignments.get(column) {
                    Some(Alignment::Right) => room,
                    Some(Alignment::Center) => room / 2,
                    _ => 0,
                };
                drawn(Span::raw(" ".repeat(before)), None);
                let mut at = cell.1.iter().copied();
                for span in &cell.0 {
                    let style = style.patch(patch).patch(span.style);
                    let said: Vec<At> = at.by_ref().take(span.content.chars().count()).collect();
                    drawn(Span::styled(span.content.clone(), style), Some(&said));
                }
                drawn(Span::raw(" ".repeat(room - before)), None);
            }
            (spans, map)
        };
        let head = row_line(&table.head, look::header());
        self.line(head, Vec::new(), None, table.head_source.clone());
        let rule = (widths.iter())
            .map(|&width| "─".repeat(width))
            .collect::<Vec<_>>()
            .join("─┼─");
        let count = rule.chars().count();
        let rule = (vec![Span::styled(rule, border)], nowhere(count));
        self.line(rule, Vec::new(), None, None);
        for (row, source) in table.rows.iter().zip(&table.sources) {
            let spans = row_line(row, Style::new());
            self.line(spans, Vec::new(), None, source.clone());
        }
    }
}

/// `text` highlighted as `language` in the bundled theme, a line of spans a line, and the
/// theme's background; none when `syntect` does not know the language or fails on it.
fn highlight(text: &str, language: &str) -> Option<(Vec<Vec<Span<'static>>>, Color)> {
    let (syntaxes, theme) = &*CODE;
    let syntax = syntaxes.find_syntax_by_token(language)?;
    let background = theme
        .settings
        .background
        .map_or(look::fence(), |c| Color::Rgb(c.r, c.g, c.b));
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(text) {
        let regions = highlighter.highlight_line(line, syntaxes).ok()?;
        let spans = (regions.into_iter())
            .filter_map(|(style, piece)| {
                let piece = piece.trim_end_matches('\n');
                let mut look = Style::new()
                    .fg(Color::Rgb(
                        style.foreground.r,
                        style.foreground.g,
                        style.foreground.b,
                    ))
                    .bg(background);
                if style.font_style.contains(FontStyle::BOLD) {
                    look = look.add_modifier(Modifier::BOLD);
                }
                if style.font_style.contains(FontStyle::ITALIC) {
                    look = look.add_modifier(Modifier::ITALIC);
                }
                if style.font_style.contains(FontStyle::UNDERLINE) {
                    look = look.add_modifier(Modifier::UNDERLINED);
                }
                (!piece.is_empty()).then(|| Span::styled(piece.to_owned(), look))
            })
            .collect();
        lines.push(spans);
    }
    if text.is_empty() || text.ends_with('\n') {
        lines.push(Vec::new());
    }
    Some((lines, background))
}
