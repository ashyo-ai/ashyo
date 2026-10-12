use std::cell::Cell;
use std::ops::Deref;

use ashyo::config::ColorScheme;
use ratatui::style::{Color, Modifier, Style};

pub struct Palette {
    pub base: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub border: Color,
    pub border_accent: Color,
    pub success: Color,
    pub error: Color,
    pub selected_bg: Color,
    pub selection: Color,
    pub user: Color,
    pub assistant: Color,
    pub system: Color,
    pub warning: Color,
    pub code_fill: Color,
    pub search: Color,
    pub search_text: Color,
    pub action: Option<Color>,
    pub markdown: Markdown,
    pub syntax: Option<Syntax>,
}

pub struct Markdown {
    pub heading: Option<Color>,
    pub list: Option<Color>,
    pub link: Option<Color>,
    pub quote: Option<Color>,
    pub code: Option<Color>,
    pub markup: Option<Color>,
}

pub struct Syntax {
    pub keyword: Color,
    pub operator: Color,
    pub function: Color,
    pub method: Color,
    pub builtin: Color,
    pub kind: Color,
    pub string: Color,
    pub number: Color,
    pub constant: Color,
    pub variable: Color,
    pub comment: Color,
    pub doc: Color,
}

struct Source {
    base: u32,
    undertone: u32,
    highlight: u32,
    text: u32,
    error: u32,
    warning: u32,
    success: u32,
}

const fn rgb(color: u32) -> Color {
    Color::Rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

const fn mix(color: u32, percent: u32, base: u32) -> Color {
    const fn channel(color: u32, percent: u32, base: u32, shift: u32) -> u8 {
        let (a, b) = ((color >> shift) & 0xff, (base >> shift) & 0xff);
        ((a * percent + b * (100 - percent) + 50) / 100) as u8
    }
    Color::Rgb(channel(color, percent, base, 16), channel(color, percent, base, 8), channel(color, percent, base, 0))
}

const fn linear(channel: u32) -> f64 {
    let c = (channel & 0xff) as f64 / 255.0;
    if c <= 0.04045 {
        return c / 12.92;
    }
    let x = (c + 0.055) / 1.055;
    let squared = x * x;
    let twelfth = squared * squared * squared * squared * squared * squared;
    let mut root = x;
    let mut step = 0;
    while step < 64 {
        root = (4.0 * root + twelfth / (root * root * root * root)) / 5.0;
        step += 1;
    }
    root
}

const fn on(accent: u32) -> Color {
    let luminance = 0.2126 * linear(accent >> 16) + 0.7152 * linear(accent >> 8) + 0.0722 * linear(accent);
    let lit = luminance + 0.05;
    if lit / 0.05 >= 1.05 / lit { rgb(0x000000) } else { rgb(0xffffff) }
}

const PLAIN: Markdown = Markdown { heading: None, list: None, link: None, quote: None, code: None, markup: None };

impl Source {
    const fn palette(&self, search: Color, syntax: Option<Syntax>) -> Palette {
        Palette {
            base: rgb(self.base),
            text: rgb(self.text),
            muted: mix(self.text, 45, self.base),
            dim: mix(self.text, 68, self.base),
            accent: rgb(self.highlight),
            on_accent: on(self.highlight),
            border: rgb(self.undertone),
            border_accent: mix(self.highlight, 62, self.base),
            success: rgb(self.success),
            error: rgb(self.error),
            selected_bg: mix(self.undertone, 45, self.base),
            selection: mix(self.highlight, 35, self.base),
            user: rgb(self.highlight),
            assistant: rgb(self.success),
            system: rgb(self.text),
            warning: rgb(self.warning),
            code_fill: mix(self.undertone, 43, self.base),
            search,
            search_text: rgb(self.text),
            action: None,
            markdown: PLAIN,
            syntax,
        }
    }
}

struct Doom {
    base: u32,
    text: u32,
    muted: u32,
    blue: u32,
    green: u32,
    red: u32,
    yellow: u32,
    border: u32,
    fill: u32,
    selection: u32,
    search: u32,
    search_text: u32,
    syntax: Syntax,
}

impl Doom {
    const fn palette(self) -> Palette {
        let dim = mix(self.text, 68, self.base);
        Palette {
            base: rgb(self.base),
            text: rgb(self.text),
            muted: rgb(self.muted),
            dim,
            accent: rgb(self.blue),
            on_accent: on(self.blue),
            border: rgb(self.border),
            border_accent: mix(self.blue, 62, self.base),
            success: rgb(self.green),
            error: rgb(self.red),
            selected_bg: rgb(self.fill),
            selection: rgb(self.selection),
            user: rgb(self.blue),
            assistant: rgb(self.green),
            system: rgb(self.text),
            warning: rgb(self.yellow),
            code_fill: rgb(self.fill),
            search: rgb(self.search),
            search_text: rgb(self.search_text),
            action: Some(dim),
            markdown: Markdown {
                heading: Some(rgb(self.red)),
                list: Some(rgb(self.red)),
                link: Some(rgb(self.blue)),
                quote: Some(self.syntax.doc),
                code: Some(rgb(self.green)),
                markup: Some(rgb(self.muted)),
            },
            syntax: Some(self.syntax),
        }
    }
}

const ASHYO_DARK_SYNTAX: Syntax = Syntax {
    keyword: rgb(0x51afef),
    operator: rgb(0x51afef),
    function: rgb(0xc678dd),
    method: rgb(0x46d9ff),
    builtin: rgb(0xc678dd),
    kind: rgb(0xecbe7b),
    string: rgb(0x98be65),
    number: rgb(0xda8548),
    constant: rgb(0xa9a1e1),
    variable: rgb(0xddaeeb),
    comment: rgb(0x5b6268),
    doc: rgb(0x84898e),
};

const ASHYO_LIGHT_SYNTAX: Syntax = Syntax {
    keyword: rgb(0xe45649),
    operator: rgb(0x4078f2),
    function: rgb(0xa626a4),
    method: rgb(0x0184bc),
    builtin: rgb(0xa626a4),
    kind: rgb(0x986801),
    string: rgb(0x50a14f),
    number: rgb(0xda8548),
    constant: rgb(0xb751b6),
    variable: rgb(0x6a1869),
    comment: rgb(0x9ca0a4),
    doc: rgb(0x85888b),
};

const fn graphite(highlight: u32) -> Palette {
    Source {
        base: 0x0c0e12,
        undertone: 0x3e4349,
        highlight,
        text: 0xd6dbe3,
        error: 0xe06c75,
        warning: 0xe5c07b,
        success: 0x98c379,
    }
    .palette(mix(highlight, 70, 0x000000), None)
}

const fn mist(highlight: u32) -> Palette {
    let source = Source {
        base: 0xd6dbe3,
        undertone: 0xabb2bf,
        highlight,
        text: 0x0c0e12,
        error: 0xbe5046,
        warning: 0x8a5f1f,
        success: 0x4f6f3a,
    };
    source.palette(mix(highlight, 30, source.base), Some(ASHYO_LIGHT_SYNTAX))
}

const BLUE: u32 = 0x61afef;
const ROSE: u32 = 0xda6ba6;
const VIOLET: u32 = 0x866bda;
const NEUTRAL: u32 = 0x616366;

static BLUE_GRAPHITE: Palette = graphite(BLUE);
static BLUE_MIST: Palette = mist(BLUE);
static ROSE_GRAPHITE: Palette = graphite(ROSE);
static ROSE_MIST: Palette = mist(ROSE);
static VIOLET_GRAPHITE: Palette = graphite(VIOLET);
static VIOLET_MIST: Palette = mist(VIOLET);
static GRAPHITE: Palette = graphite(NEUTRAL);
static MIST: Palette = mist(NEUTRAL);
static ASHYO_DARK: Palette = Doom {
    base: 0x0b0e12,
    text: 0xbbc2cf,
    muted: 0x5b6268,
    blue: 0x51afef,
    green: 0x98be65,
    red: 0xff6c6b,
    yellow: 0xecbe7b,
    border: 0x3f444a,
    fill: 0x21242b,
    selection: 0x2257a0,
    search: 0x397aa7,
    search_text: 0xdfdfdf,
    syntax: ASHYO_DARK_SYNTAX,
}
.palette();
static ASHYO_LIGHT: Palette = Doom {
    base: 0xfafafa,
    text: 0x383a42,
    muted: 0x9ca0a4,
    blue: 0x4078f2,
    green: 0x50a14f,
    red: 0xe45649,
    yellow: 0x986801,
    border: 0xc6c7c7,
    fill: 0xf0f0f0,
    selection: 0xa0bcf8,
    search: 0xc2d3f8,
    search_text: 0x383a42,
    syntax: ASHYO_LIGHT_SYNTAX,
}
.palette();

pub const fn palette(scheme: ColorScheme) -> &'static Palette {
    match scheme {
        ColorScheme::BlueGraphite => &BLUE_GRAPHITE,
        ColorScheme::BlueMist => &BLUE_MIST,
        ColorScheme::RoseGraphite => &ROSE_GRAPHITE,
        ColorScheme::RoseMist => &ROSE_MIST,
        ColorScheme::VioletGraphite => &VIOLET_GRAPHITE,
        ColorScheme::VioletMist => &VIOLET_MIST,
        ColorScheme::Graphite => &GRAPHITE,
        ColorScheme::Mist => &MIST,
        ColorScheme::AshyoDark => &ASHYO_DARK,
        ColorScheme::AshyoLight => &ASHYO_LIGHT,
    }
}

thread_local! {
    static SHOWN: Cell<ColorScheme> = const { Cell::new(ColorScheme::AshyoDark) };
}

pub struct Shown;

impl Deref for Shown {
    type Target = Palette;

    fn deref(&self) -> &Palette {
        palette(shown())
    }
}

pub static P: Shown = Shown;

pub fn show(scheme: ColorScheme) {
    SHOWN.with(|shown| shown.set(scheme));
}

pub fn shown() -> ColorScheme {
    SHOWN.with(Cell::get)
}

pub fn screen() -> Style {
    Style::new().bg(P.base).fg(P.text)
}

pub fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

pub fn band() -> Style {
    Style::new().bg(P.selected_bg).fg(P.accent)
}
