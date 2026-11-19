use std::cell::Cell;
use std::ops::Deref;

use ashyo::config::ColorScheme;
use ratatui::style::{Color, Modifier, Style};

pub struct Palette {
    pub base: Color,
    pub shadow: Color,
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
    shadow: u32,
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
    if lit / 0.05 >= 1.05 / lit { rgb(0x00_00_00) } else { rgb(0xff_ff_ff) }
}

const PLAIN: Markdown = Markdown { heading: None, list: None, link: None, quote: None, code: None, markup: None };

impl Source {
    const fn palette(&self, search: Color, syntax: Option<Syntax>) -> Palette {
        Palette {
            base: rgb(self.base),
            shadow: rgb(self.shadow),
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
    source: Source,
    muted: u32,
    fill: u32,
    selection: u32,
    search: u32,
    search_text: u32,
    syntax: Syntax,
}

impl Doom {
    const fn palette(self) -> Palette {
        let Source { highlight, error, success, .. } = self.source;
        let quote = Some(self.syntax.doc);
        let source = self.source.palette(rgb(self.search), Some(self.syntax));
        Palette {
            muted: rgb(self.muted),
            selected_bg: rgb(self.fill),
            selection: rgb(self.selection),
            code_fill: rgb(self.fill),
            search_text: rgb(self.search_text),
            action: Some(source.dim),
            markdown: Markdown {
                heading: Some(rgb(error)),
                list: Some(rgb(error)),
                link: Some(rgb(highlight)),
                quote,
                code: Some(rgb(success)),
                markup: Some(rgb(self.muted)),
            },
            ..source
        }
    }
}

const ASHYO_DARK_SYNTAX: Syntax = Syntax {
    keyword: rgb(0x51_af_ef),
    operator: rgb(0x51_af_ef),
    function: rgb(0xc6_78_dd),
    method: rgb(0x46_d9_ff),
    builtin: rgb(0xc6_78_dd),
    kind: rgb(0xec_be_7b),
    string: rgb(0x98_be_65),
    number: rgb(0xda_85_48),
    constant: rgb(0xa9_a1_e1),
    variable: rgb(0xdd_ae_eb),
    comment: rgb(0x5b_62_68),
    doc: rgb(0x84_89_8e),
};

const ASHYO_LIGHT_SYNTAX: Syntax = Syntax {
    keyword: rgb(0xe4_56_49),
    operator: rgb(0x40_78_f2),
    function: rgb(0xa6_26_a4),
    method: rgb(0x01_84_bc),
    builtin: rgb(0xa6_26_a4),
    kind: rgb(0x98_68_01),
    string: rgb(0x50_a1_4f),
    number: rgb(0xda_85_48),
    constant: rgb(0xb7_51_b6),
    variable: rgb(0x6a_18_69),
    comment: rgb(0x9c_a0_a4),
    doc: rgb(0x85_88_8b),
};

const fn graphite(highlight: u32) -> Palette {
    Source {
        base: 0x0c_0e_12,
        shadow: 0x1a_1a_1a,
        undertone: 0x3e_43_49,
        highlight,
        text: 0xd6_db_e3,
        error: 0xe0_6c_75,
        warning: 0xe5_c0_7b,
        success: 0x98_c3_79,
    }
    .palette(mix(highlight, 70, 0x00_00_00), None)
}

const fn mist(highlight: u32) -> Palette {
    let source = Source {
        base: 0xd6_db_e3,
        shadow: 0xcb_d0_d8,
        undertone: 0xab_b2_bf,
        highlight,
        text: 0x0c_0e_12,
        error: 0xbe_50_46,
        warning: 0x8a_5f_1f,
        success: 0x4f_6f_3a,
    };
    source.palette(mix(highlight, 30, source.base), Some(ASHYO_LIGHT_SYNTAX))
}

const BLUE: u32 = 0x61_af_ef;
const ROSE: u32 = 0xda_6b_a6;
const VIOLET: u32 = 0x86_6b_da;
const NEUTRAL: u32 = 0x61_63_66;

static BLUE_GRAPHITE: Palette = graphite(BLUE);
static BLUE_MIST: Palette = mist(BLUE);
static ROSE_GRAPHITE: Palette = graphite(ROSE);
static ROSE_MIST: Palette = mist(ROSE);
static VIOLET_GRAPHITE: Palette = graphite(VIOLET);
static VIOLET_MIST: Palette = mist(VIOLET);
static GRAPHITE: Palette = graphite(NEUTRAL);
static MIST: Palette = mist(NEUTRAL);
static ASHYO_DARK: Palette = Doom {
    source: Source {
        base: 0x0b_0e_12,
        shadow: 0x1a_1a_1a,
        undertone: 0x3f_44_4a,
        highlight: 0x51_af_ef,
        text: 0xbb_c2_cf,
        error: 0xff_6c_6b,
        warning: 0xec_be_7b,
        success: 0x98_be_65,
    },
    muted: 0x5b_62_68,
    fill: 0x21_24_2b,
    selection: 0x22_57_a0,
    search: 0x39_7a_a7,
    search_text: 0xdf_df_df,
    syntax: ASHYO_DARK_SYNTAX,
}
.palette();
static ASHYO_LIGHT: Palette = Doom {
    source: Source {
        base: 0xfa_fa_fa,
        shadow: 0xee_ee_ee,
        undertone: 0xc6_c7_c7,
        highlight: 0x40_78_f2,
        text: 0x38_3a_42,
        error: 0xe4_56_49,
        warning: 0x98_68_01,
        success: 0x50_a1_4f,
    },
    muted: 0x9c_a0_a4,
    fill: 0xf0_f0_f0,
    selection: 0xa0_bc_f8,
    search: 0xc2_d3_f8,
    search_text: 0x38_3a_42,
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
