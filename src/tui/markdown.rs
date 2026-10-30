use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;

use ashyo::config::{ColorScheme, Ui};
use mdstream::adapters::pulldown::{PulldownAdapter, PulldownAdapterOptions};
use mdstream::{BlockId, FootnotesMode, MdStream, Options, ReferenceDefinitionsMode, TerminatorOptions, Update};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options as PulldownOptions, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as Rgba, FontStyle, StyleModifier, Theme, ThemeItem, ThemeSet, ThemeSettings};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use super::format;
use super::theme::{self, P, Syntax, fg};

pub const CODE_THEME: &str = "base16-ocean.dark";

pub(super) const NESTING: usize = 32;

static CODE: LazyLock<(SyntaxSet, Theme)> = LazyLock::new(|| {
    let mut themes = ThemeSet::load_defaults();
    let theme = (themes.themes.remove(CODE_THEME)).expect("the theme is bundled");
    (SyntaxSet::load_defaults_newlines(), theme)
});

thread_local! {
    static THEMES: RefCell<HashMap<ColorScheme, Rc<Theme>>> = RefCell::default();
}

fn rgba(color: Color) -> Rgba {
    match color {
        Color::Rgb(r, g, b) => Rgba { r, g, b, a: 0xff },
        _ => unreachable!("a palette color is RGB"),
    }
}

fn syntax_theme(syntax: &Syntax, text: Color) -> Theme {
    let class = |scopes: &str, color: Color| ThemeItem {
        scope: scopes.parse().expect("the selectors are valid"),
        style: StyleModifier { foreground: Some(rgba(color)), ..StyleModifier::default() },
    };
    Theme {
        settings: ThemeSettings { foreground: Some(rgba(text)), ..ThemeSettings::default() },
        scopes: vec![
            class("keyword, storage, keyword.control", syntax.keyword),
            class("keyword.operator", syntax.operator),
            class("entity.name.function, support.function", syntax.function),
            class("meta.method-call, entity.name.function.method", syntax.method),
            class("support, variable.language", syntax.builtin),
            class("entity.name.type, support.type, support.class, entity.name.class", syntax.kind),
            class("string", syntax.string),
            class("constant.numeric", syntax.number),
            class("constant, constant.language", syntax.constant),
            class("variable", syntax.variable),
            class("comment", syntax.comment),
            class("comment.block.documentation, comment.line.documentation", syntax.doc),
        ],
        ..Theme::default()
    }
}

fn code_theme(scheme: ColorScheme) -> Option<Rc<Theme>> {
    let palette = theme::palette(scheme);
    let syntax = palette.syntax.as_ref()?;
    let built = || Rc::new(syntax_theme(syntax, palette.text));
    Some(THEMES.with(|themes| Rc::clone(themes.borrow_mut().entry(scheme).or_insert_with(built))))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    pub markdown: bool,
    pub dialogue: bool,
    pub code: bool,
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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    pub lead: Vec<Span<'static>>,
    pub hang: Vec<Span<'static>>,
    pub spans: Vec<Span<'static>>,
    pub fill: Option<Color>,
    pub rule: bool,
    pub cut: bool,
    pub source: Option<Range<usize>>,
    pub map: Vec<At>,
}

pub type At = Option<usize>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fenced {
    pub open: Range<usize>,
    pub code: Range<usize>,
    pub close: Range<usize>,
}

fn nowhere(count: usize) -> Vec<At> {
    vec![None; count]
}

impl Line {
    pub fn text(&self) -> String {
        format::spans_text(&self.spans)
    }

    pub fn lead_width(&self) -> usize {
        format::spans_width(&self.lead)
    }
}

static BLANK: Line = Line {
    lead: Vec::new(),
    hang: Vec::new(),
    spans: Vec::new(),
    fill: None,
    rule: false,
    cut: false,
    source: None,
    map: Vec::new(),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Changed {
    pub line: usize,
    pub kept: usize,
}

fn joined<'a>(blocks: impl Iterator<Item = &'a [Line]>, mut shown: bool) -> Vec<&'a Line> {
    let mut lines = Vec::new();
    for block in blocks.filter(|block| !block.is_empty()) {
        if shown {
            lines.push(&BLANK);
        }
        lines.extend(block);
        shown = true;
    }
    lines
}

fn changed(old: &[&Line], new: &[&Line]) -> Changed {
    let line = old.iter().zip(new).take_while(|(old, new)| old == new).count();
    let kept = match (old.get(line), new.get(line)) {
        (Some(old), Some(new)) => kept(old, new),
        _ => 0,
    };
    Changed { line, kept }
}

fn kept(old: &Line, new: &Line) -> usize {
    let start = |line: &Line| line.source.as_ref().map(|source| source.start);
    let (frame, other) = ((old.fill, old.rule, old.cut, start(old)), (new.fill, new.rule, new.cut, start(new)));
    if frame != other || old.lead != new.lead || old.hang != new.hang {
        return 0;
    }
    let (mut bytes, mut chars) = (0, 0);
    for (old, new) in old.spans.iter().zip(&new.spans) {
        let (said, saying) = (old.content.as_ref(), new.content.as_ref());
        if old.style != new.style {
            break;
        }
        let length = if saying.starts_with(said) {
            said.len()
        } else if said.starts_with(saying) {
            saying.len()
        } else {
            let found = said.char_indices().zip(saying.chars()).find(|((_, old), new)| old != new);
            found.map_or(0, |((at, _), _)| at)
        };
        (bytes, chars) = (bytes + length, chars + said[..length].chars().count());
        if length < said.len() || length < saying.len() {
            break;
        }
    }
    if old.map.get(..chars).is_some_and(|map| Some(map) == new.map.get(..chars)) {
        return bytes;
    }
    let mapped = old.map.iter().zip(&new.map).take(chars).take_while(|(old, new)| old == new).count();
    let text = format::spans_text(&new.spans);
    text.char_indices().nth(mapped).map_or(text.len(), |(at, _)| at)
}

pub struct Rendering {
    flags: Flags,
    base: Style,
    text: String,
    finished: bool,
    body: Body,
}

enum Body {
    Plain(Vec<Line>),
    Markdown(Box<Markdown>),
}

type Drawn = (Vec<Line>, Vec<Fenced>);

struct Markdown {
    stream: MdStream,
    adapter: PulldownAdapter,
    normal: Normal,
    blocks: Vec<(BlockId, Range<usize>, Drawn)>,
    pending: Drawn,
    end: usize,
}

#[derive(Default)]
struct Normal {
    text: String,
    origin: Vec<usize>,
    cr: Option<usize>,
}

impl Normal {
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

    fn finish(&mut self) {
        if let Some(cr) = self.cr.take() {
            self.push('\n', cr);
        }
    }

    fn push(&mut self, c: char, at: usize) {
        self.text.push(c);
        self.origin.extend((0..c.len_utf8()).map(|i| at + i));
    }

    fn place(&self, at: usize, end: usize) -> usize {
        self.origin.get(at).copied().unwrap_or(end)
    }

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

    fn place_fences(&self, mut fences: Vec<Fenced>, end: usize) -> Vec<Fenced> {
        for fence in &mut fences {
            for range in [&mut fence.open, &mut fence.code, &mut fence.close] {
                *range = self.place(range.start, end)..self.place(range.end, end);
            }
        }
        fences
    }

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
            terminator: TerminatorOptions { incomplete_link_url: String::new(), ..TerminatorOptions::default() },
            ..Options::default()
        };
        Markdown {
            stream: MdStream::new(options),
            adapter: PulldownAdapter::new(PulldownAdapterOptions {
                pulldown: pulldown(),
                prefer_display_for_pending: true,
            }),
            normal: Normal::default(),
            blocks: Vec::new(),
            pending: Default::default(),
            end: 0,
        }
    }

    fn apply(&mut self, update: &Update, end: usize, settling: bool, look: (Flags, Style)) -> usize {
        self.adapter.apply_update(update);
        let mut first = self.blocks.len();
        let normal = &self.normal;
        let rendered = |events: &[Event<'static>], range: Range<usize>| {
            let fences = normal.place_fences(fenced(events, (&normal.text, range.clone())), end);
            (normal.place_lines(render(events, (&normal.text, range), look), end), fences)
        };
        for block in &update.committed {
            let events = self.adapter.committed_events(block.id).unwrap_or(&[]);
            let range = normal.find(self.end, &block.raw);
            self.end = range.end;
            let drawn = rendered(events, range.clone());
            self.blocks.push((block.id, range, drawn));
        }
        for id in &update.invalidated {
            let events = self.adapter.committed_events(*id).unwrap_or(&[]);
            if let Some(at) = self.blocks.iter().position(|(each, ..)| each == id) {
                let (_, range, drawn) = &mut self.blocks[at];
                *drawn = rendered(events, range.clone());
                first = first.min(at);
            }
        }
        self.pending = match &update.pending {
            Some(_) if settling => Default::default(),
            Some(pending) => {
                let events = self.adapter.parse_pending(pending);
                rendered(&events, normal.find(self.end, &pending.raw))
            }
            None => Default::default(),
        };
        first
    }

    fn change(&self, first: usize, count: usize, pending: &Drawn) -> Changed {
        let before = self.blocks[..first].iter().map(|(.., (lines, _))| lines.as_slice());
        let (mut start, mut shown) = (0, false);
        for block in before.filter(|block| !block.is_empty()) {
            start += block.len() + usize::from(shown);
            shown = true;
        }
        if first < count {
            return Changed { line: start, kept: 0 };
        }
        let after = self.blocks[count..].iter().map(|(.., (lines, _))| lines.as_slice());
        let new = joined(after.chain([self.pending.0.as_slice()]), shown);
        let change = changed(&joined([pending.0.as_slice()].into_iter(), shown), &new);
        Changed { line: start + change.line, ..change }
    }
}

impl Rendering {
    pub fn new(flags: Flags, base: Style) -> Rendering {
        Rendering {
            flags,
            base,
            text: String::new(),
            finished: false,
            body: if flags.markdown { Body::Markdown(Box::new(Markdown::new())) } else { Body::Plain(Vec::new()) },
        }
    }

    pub fn update(&mut self, text: &str, base: Style, flags: Flags, streaming: bool) -> Option<Changed> {
        let grown = text.starts_with(self.text.as_str()) && !(self.finished && text != self.text);
        let fresh = flags != self.flags || base != self.base || !grown;
        if fresh {
            *self = Rendering::new(flags, base);
        }
        let rest = &text[self.text.len()..];
        let finishing = !streaming && !self.finished && matches!(self.body, Body::Markdown(_));
        if !(fresh || !rest.is_empty() || finishing) {
            return None;
        }
        let change = match &mut self.body {
            Body::Markdown(markdown) => {
                let (count, pending) = (markdown.blocks.len(), std::mem::take(&mut markdown.pending));
                let mut first = count;
                if !rest.is_empty() {
                    markdown.normal.feed(rest, self.text.len());
                    let update = markdown.stream.append(rest);
                    first = first.min(markdown.apply(&update, text.len(), !streaming, (self.flags, self.base)));
                }
                if !streaming && !self.finished {
                    markdown.normal.finish();
                    let update = markdown.stream.finalize();
                    first = first.min(markdown.apply(&update, text.len(), false, (self.flags, self.base)));
                    self.finished = true;
                }
                markdown.change(first, count, &pending)
            }
            Body::Plain(lines) => {
                let old = std::mem::replace(lines, plain(text, self.flags, self.base));
                changed(&old.iter().collect::<Vec<_>>(), &lines.iter().collect::<Vec<_>>())
            }
        };
        self.text.push_str(rest);
        Some(change)
    }

    pub fn lines(&self) -> Vec<&Line> {
        match &self.body {
            Body::Plain(lines) => lines.iter().collect(),
            Body::Markdown(markdown) => {
                let blocks = markdown.blocks.iter().map(|(.., (lines, _))| lines.as_slice());
                joined(blocks.chain([markdown.pending.0.as_slice()]), false)
            }
        }
    }

    pub fn line(&self, mut n: usize) -> Option<&Line> {
        let markdown = match &self.body {
            Body::Plain(lines) => return lines.get(n),
            Body::Markdown(markdown) => markdown,
        };
        let blocks = (markdown.blocks.iter()).map(|(.., (lines, _))| lines).chain([&markdown.pending.0]);
        for (i, block) in blocks.filter(|block| !block.is_empty()).enumerate() {
            if i > 0 {
                let Some(rest) = n.checked_sub(1) else {
                    return Some(&BLANK);
                };
                n = rest;
            }
            if let Some(line) = block.get(n) {
                return Some(line);
            }
            n -= block.len();
        }
        None
    }

    pub fn fences(&self) -> Vec<Fenced> {
        match &self.body {
            Body::Plain(_) => Vec::new(),
            Body::Markdown(markdown) => (markdown.blocks.iter())
                .flat_map(|(.., (_, fences))| fences)
                .chain(&markdown.pending.1)
                .cloned()
                .collect(),
        }
    }
}

fn pulldown() -> PulldownOptions {
    PulldownOptions::ENABLE_TABLES | PulldownOptions::ENABLE_STRIKETHROUGH | PulldownOptions::ENABLE_TASKLISTS
}

fn fenced(events: &[Event<'static>], (text, range): (&str, Range<usize>)) -> Vec<Fenced> {
    if !events.iter().any(|event| matches!(event, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))))) {
        return Vec::new();
    }
    let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = |at: usize| text[at..].find('\n').map_or(text.len(), |i| at + i);
    let trimmed = |range: Range<usize>| range.start..range.end - usize::from(text[range].ends_with('\n'));
    let mut fences = Vec::new();
    let mut block: Option<(usize, Option<Range<usize>>)> = None;
    for (event, at) in Parser::new_ext(&text[range.clone()], pulldown()).into_offset_iter() {
        let at = range.start + at.start..range.start + at.end;
        match (event, &mut block) {
            (Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))), _) => block = Some((at.start, None)),
            (Event::Text(_), Some((_, code))) => {
                *code = Some(code.take().map_or(at.clone(), |code| code.start..at.end));
            }
            (Event::End(TagEnd::CodeBlock), _) => {
                let Some((start, Some(code))) = block.take() else {
                    continue;
                };
                let code = trimmed(code);
                let open = line_start(start)..line_end(start);
                let closing = line_start(trimmed(at).end);
                let close = if closing > code.end {
                    closing..line_end(closing)
                } else {
                    let fence = text[start..open.end].trim_start_matches(' ');
                    let mark = fence.chars().next().unwrap_or('`');
                    let run = fence.len() - fence.trim_start_matches(mark).len();
                    open.start..open.end - fence.len() + run
                };
                fences.push(Fenced { open, code, close });
            }
            _ => {}
        }
    }
    fences
}

mod look {
    use super::{Color, Modifier, P, Style, fg};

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
        fg(P.markdown.code.unwrap_or(P.success))
    }
    pub fn link() -> Style {
        fg(P.markdown.link.unwrap_or(P.accent)).add_modifier(Modifier::UNDERLINED)
    }
    pub fn heading() -> Style {
        let heading = Style::new().add_modifier(Modifier::BOLD);
        P.markdown.heading.map_or(heading, |color| heading.fg(color))
    }
    pub fn quote() -> Style {
        P.markdown.quote.map_or(fg(P.dim), |color| fg(color).add_modifier(Modifier::ITALIC))
    }
    pub fn header() -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }
    pub fn dialogue() -> Style {
        fg(P.accent).remove_modifier(Modifier::DIM)
    }
    pub fn action() -> Style {
        match P.action {
            Some(color) => fg(color).add_modifier(Modifier::ITALIC),
            None => Style::new().add_modifier(Modifier::ITALIC | Modifier::DIM),
        }
    }
    pub fn dialogue_emphasis() -> Style {
        dialogue().add_modifier(Modifier::ITALIC)
    }
    pub fn mark() -> Style {
        fg(P.markdown.markup.unwrap_or(P.muted))
    }
    pub fn list() -> Style {
        P.markdown.list.map_or(mark(), fg)
    }
    pub fn fence() -> Color {
        P.code_fill
    }
}

#[derive(Debug, Clone)]
enum Inline {
    Text(String, Vec<At>),
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    Fixed(Style, Vec<Inline>),
    Break,
}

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

type Spans = (Vec<Span<'static>>, Vec<At>);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Italic {
    Action,
    Emphasis,
}

struct Walk {
    source: Vec<char>,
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

    fn follows(&self, c: char) -> bool {
        (self.source.iter().skip(self.position + 1)).any(|&each| each == c)
    }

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
                    let patch = if !self.dialogue && !quoted { look::action() } else { look::emphasis() };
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
            lines.push(Line { spans, source: Some(source), map, ..Line::default() });
        }
    }
    lines
}

fn paragraphs(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let newline = |at: usize| -> Option<usize> {
        let at = if bytes.get(at) == Some(&b'\r') { at + 1 } else { at };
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

enum Container {
    Quote,
    Item { marker: Vec<Span<'static>>, width: usize, started: bool },
}

struct List {
    next: Option<u64>,
}

enum Frame {
    Emphasis,
    Strong,
    Strikethrough,
    Link(String),
    Image(String),
}

struct Table {
    alignments: Vec<Alignment>,
    head: Vec<Spans>,
    head_source: Option<Range<usize>>,
    rows: Vec<Vec<Spans>>,
    sources: Vec<Option<Range<usize>>>,
    row: Vec<Spans>,
}

struct Fence {
    language: String,
    text: String,
    at: Vec<At>,
}

struct Unopened {
    frame: Frame,
    start: usize,
    kept: usize,
    fixes: bool,
}

struct Renderer<'a> {
    raw: &'a str,
    offset: usize,
    cursor: usize,
    span: Option<Range<usize>>,
    flags: Flags,
    base: Style,
    lines: Vec<Line>,
    containers: Vec<Container>,
    lists: Vec<List>,
    frames: Vec<(Frame, Vec<Inline>)>,
    unopened: Vec<Unopened>,
    deep: String,
    fixed: Option<Style>,
    inlines: Vec<Inline>,
    heading: Option<usize>,
    table: Option<Table>,
    fence: Option<Fence>,
    gap: bool,
}

fn render(events: &[Event<'static>], (text, range): (&str, Range<usize>), (flags, base): (Flags, Style)) -> Vec<Line> {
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
        unopened: Vec::new(),
        deep: String::new(),
        fixed: None,
        inlines: Vec::new(),
        heading: None,
        table: None,
        fence: None,
        gap: false,
    };
    for event in events {
        renderer.event(event);
    }
    renderer.flush_inline();
    renderer.lines
}

impl Renderer<'_> {
    fn locate(&mut self, said: &str) -> Vec<At> {
        let Some(at) = self.raw[self.cursor..].find(said).filter(|_| !said.is_empty()) else {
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

    fn source_lines(&self, span: Option<Range<usize>>, count: usize) -> Vec<Option<Range<usize>>> {
        let Some(span) = span else {
            return vec![None; count];
        };
        let raw = self.raw;
        let start = raw[..span.start].rfind('\n').map_or(0, |at| at + 1);
        let end = raw[span.end..].find('\n').map_or(raw.len(), |at| span.end + at);
        let mut lines = Vec::new();
        let mut at = start;
        for line in raw[start..end].split('\n') {
            let said = line.strip_suffix('\r').unwrap_or(line);
            lines.push(Some(self.offset + at..self.offset + at + said.len()));
            at += line.len() + 1;
        }
        if lines.len() == count { lines } else { vec![Some(self.offset + start..self.offset + end); count] }
    }

    fn style(&self) -> Style {
        let quoted = (self.containers.iter()).any(|container| matches!(container, Container::Quote));
        if quoted { self.base.patch(look::quote()) } else { self.base }
    }

    fn leads(&mut self, first: bool) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut lead = Vec::new();
        let mut hang = Vec::new();
        for container in &mut self.containers {
            match container {
                Container::Quote => {
                    lead.push(Span::styled("┃ ", look::mark()));
                    hang.push(Span::styled("┃ ", look::mark()));
                }
                Container::Item { marker, width, started } => {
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

    fn line(
        &mut self,
        (spans, map): Spans,
        before: Vec<Span<'static>>,
        (fill, cut): (Option<Color>, bool),
        source: Option<Range<usize>>,
    ) {
        let (mut lead, mut hang) = self.leads(true);
        let width = format::spans_width(&before);
        hang.push(Span::styled(" ".repeat(width), before.last().map_or(Style::new(), |span| span.style)));
        lead.extend(before);
        self.lines.push(Line { lead, hang, spans, fill, rule: false, cut, source, map });
    }

    fn begin_block(&mut self) {
        self.flush_inline();
        if std::mem::take(&mut self.gap) {
            let (_, hang) = self.leads(false);
            self.lines.push(Line { lead: hang.clone(), hang, ..Line::default() });
        }
    }

    fn end_block(&mut self) {
        self.flush_inline();
        self.gap = true;
    }

    fn push(&mut self, inline: Inline) {
        if matches!(&inline, Inline::Text(text, _) if text.is_empty()) {
            return;
        }
        let inline = match (self.fixed, inline) {
            (Some(patch), inline @ Inline::Text(..)) => Inline::Fixed(patch, vec![inline]),
            (_, inline) => inline,
        };
        if !self.unopened.is_empty() {
            self.deep.push_str(&said(std::slice::from_ref(&inline)));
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

    fn flush_inline(&mut self) {
        let mut inlines = std::mem::take(&mut self.inlines);
        let span = self.span.take();
        while matches!(inlines.last(), Some(Inline::Break)) {
            inlines.pop();
        }
        if inlines.is_empty() {
            return;
        }
        let (rendered, before) = if let Some(level) = self.heading {
            let style = self.style().patch(look::heading());
            let marks = Span::styled(format!("{} ", "#".repeat(level)), look::mark());
            (inline_lines(&inlines, style, false), vec![marks])
        } else {
            let style = self.style();
            (inline_lines(&inlines, style, self.flags.dialogue), Vec::new())
        };
        let sources = self.source_lines(span, rendered.len());
        for (spans, source) in rendered.into_iter().zip(sources) {
            self.line(spans, before.clone(), (None, false), source);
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
                    let cell = (out.0.into_iter()).fold((Vec::new(), Vec::new()), |mut cell, line| {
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
                self.lines.push(Line { lead, hang, rule: true, ..Line::default() });
                self.end_block();
            }
            Event::TaskListMarker(checked) => {
                if let Some(Container::Item { marker, width, .. }) = self.containers.last_mut() {
                    *marker = if *checked {
                        vec![
                            Span::styled("[", look::list()),
                            Span::styled("✓", fg(P.accent)),
                            Span::styled("] ", look::list()),
                        ]
                    } else {
                        vec![Span::styled("[ ] ", look::list())]
                    };
                    *width = 4;
                }
            }
            Event::Html(text) => {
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

    fn inline_event(&mut self, event: &Event<'static>) {
        match event {
            Event::Text(text) | Event::InlineHtml(text) | Event::FootnoteReference(text) => {
                let at = self.locate(text);
                self.push(Inline::Text(text.to_string(), at));
            }
            Event::Code(code) => {
                let at = self.locate(code);
                self.push(Inline::Fixed(look::code(), vec![Inline::Text(code.to_string(), at)]));
            }
            Event::SoftBreak | Event::HardBreak => self.push(Inline::Break),
            Event::Start(Tag::Emphasis) => self.open(Frame::Emphasis),
            Event::Start(Tag::Strong) => self.open(Frame::Strong),
            Event::Start(Tag::Strikethrough) => self.open(Frame::Strikethrough),
            Event::Start(Tag::Link { dest_url, .. }) => self.open(Frame::Link(dest_url.to_string())),
            Event::Start(Tag::Image { dest_url, .. }) => self.open(Frame::Image(dest_url.to_string())),
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image) => {
                self.end_frame();
            }
            _ => {}
        }
    }

    fn open(&mut self, frame: Frame) {
        if self.frames.len() < NESTING {
            return self.frames.push((frame, Vec::new()));
        }
        let patch = match frame {
            Frame::Emphasis | Frame::Strong => None,
            Frame::Strikethrough => Some(look::strikethrough()),
            Frame::Link(_) | Frame::Image(_) => Some(look::link()),
        };
        let fixes = self.fixed.is_none() && patch.is_some();
        if fixes {
            self.fixed = patch;
        }
        let kept = self.frames.last().map_or(0, |(_, children)| children.len());
        self.unopened.push(Unopened { frame, start: self.deep.len(), kept, fixes });
    }

    fn end_unopened(&mut self, Unopened { frame, start, kept, fixes }: Unopened) {
        if fixes {
            self.fixed = None;
        }
        let image = matches!(frame, Frame::Image(_));
        if let Frame::Link(url) | Frame::Image(url) = frame {
            let blank = image && self.deep[start..].trim().is_empty();
            let differs = !blank && self.deep[start..] != url;
            if blank {
                if let Some((_, children)) = self.frames.last_mut() {
                    children.truncate(kept);
                }
                self.deep.truncate(start);
                let count = url.chars().count();
                self.push(Inline::Fixed(look::link(), vec![Inline::Text(url.clone(), nowhere(count))]));
            }
            if !url.is_empty() && differs {
                self.address(&url);
            }
        }
        if self.unopened.is_empty() {
            self.deep.clear();
        }
    }

    fn address(&mut self, url: &str) {
        let address = format!(" ({url})");
        let count = address.chars().count();
        self.push(Inline::Fixed(look::mark(), vec![Inline::Text(address, nowhere(count))]));
    }

    fn end_frame(&mut self) {
        if let Some(unopened) = self.unopened.pop() {
            return self.end_unopened(unopened);
        }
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
            self.address(&url);
        }
    }

    fn start(&mut self, tag: &Tag<'static>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.begin_block(),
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
                    CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_owned(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.fence = Some(Fence { language, text: String::new(), at: Vec::new() });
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
                    marker: vec![Span::styled(text, look::list())],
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
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.end_block(),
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
                    self.table_lines(&table);
                }
                self.gap = true;
            }
            _ => self.inline_event(&Event::End(end)),
        }
    }

    fn in_item(&self) -> bool {
        (self.containers.iter()).any(|container| matches!(container, Container::Item { .. }))
    }

    fn fence_lines(&mut self, fence: &Fence) {
        let text = fence.text.strip_suffix('\n').unwrap_or(&fence.text);
        let background = look::fence();
        let highlighted = (self.flags.code && !fence.language.is_empty())
            .then(|| highlight(text, &fence.language, self.flags.scheme))
            .flatten();
        let lines = highlighted.unwrap_or_else(|| {
            let style = self.base.bg(background);
            (text.split('\n')).map(|line| vec![Span::styled(line.to_owned(), style)]).collect()
        });
        let pad = Span::styled(" ", Style::new().bg(background));
        let span = (self.span.take())
            .map(|span| if self.raw[span.clone()].ends_with('\n') { span.start..span.end - 1 } else { span });
        let sources = self.source_lines(span, lines.len());
        let mut at = fence.at.iter().copied();
        for (n, (spans, source)) in lines.into_iter().zip(sources).enumerate() {
            if n > 0 {
                at.next();
            }
            let count = spans.iter().map(|span| span.content.chars().count()).sum();
            let map = at.by_ref().take(count).collect();
            self.line((spans, map), vec![pad.clone()], (Some(background), true), source);
        }
    }

    fn table_lines(&mut self, table: &Table) {
        let width = |cell: &Spans| format::spans_width(&cell.0);
        let columns = (table.rows.iter()).chain([&table.head]).map(Vec::len).max().unwrap_or(0);
        let widths: Vec<usize> = (0..columns)
            .map(|column| {
                (table.rows.iter().chain([&table.head])).filter_map(|row| row.get(column)).map(width).max().unwrap_or(0)
            })
            .collect();
        let style = self.style();
        let border = fg(P.muted);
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
                drawn(Span::styled(if column > 0 { " │ " } else { "│ " }, border), None);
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
            drawn(Span::styled(" │", border), None);
            (spans, map)
        };
        let rule = |[left, middle, right]: [&str; 3]| -> Spans {
            let runs = (widths.iter()).map(|&width| "─".repeat(width + 2)).collect::<Vec<_>>().join(middle);
            let rule = format!("{left}{runs}{right}");
            let count = rule.chars().count();
            (vec![Span::styled(rule, border)], nowhere(count))
        };
        self.line(rule(["┌", "┬", "┐"]), Vec::new(), (None, true), None);
        let head = row_line(&table.head, look::header());
        self.line(head, Vec::new(), (None, true), table.head_source.clone());
        self.line(rule(["├", "┼", "┤"]), Vec::new(), (None, true), None);
        for (row, source) in table.rows.iter().zip(&table.sources) {
            let spans = row_line(row, Style::new());
            self.line(spans, Vec::new(), (None, true), source.clone());
        }
        self.line(rule(["└", "┴", "┘"]), Vec::new(), (None, true), None);
    }
}

fn highlight(text: &str, language: &str, scheme: ColorScheme) -> Option<Vec<Vec<Span<'static>>>> {
    let (syntaxes, ocean) = &*CODE;
    let syntax = syntaxes.find_syntax_by_token(language)?;
    let background = look::fence();
    let built = code_theme(scheme);
    let theme = built.as_deref().unwrap_or(ocean);
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(text) {
        let regions = highlighter.highlight_line(line, syntaxes).ok()?;
        let spans = (regions.into_iter())
            .filter_map(|(style, piece)| {
                let piece = piece.trim_end_matches('\n');
                let mut look = Style::new()
                    .fg(Color::Rgb(style.foreground.r, style.foreground.g, style.foreground.b))
                    .bg(background);
                if style.font_style.contains(FontStyle::BOLD) {
                    look = look.add_modifier(Modifier::BOLD);
                }
                if style.font_style.contains(FontStyle::ITALIC) {
                    look = look.add_modifier(Modifier::ITALIC);
                }
                (!piece.is_empty()).then(|| Span::styled(piece.to_owned(), look))
            })
            .collect();
        lines.push(spans);
    }
    if text.is_empty() || text.ends_with('\n') {
        lines.push(Vec::new());
    }
    Some(lines)
}
