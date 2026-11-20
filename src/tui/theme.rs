use std::cell::Cell;
use std::ops::Deref;

use ashyo::config::ColorScheme;
use ratatui::style::{Color, Modifier, Style};

pub struct Palette {
    pub base: Color,
    pub shadow: Color,
    pub raised: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub border: Color,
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
    raised: u32,
    undertone: u32,
    highlight: u32,
    text: u32,
    error: u32,
    warning: u32,
    success: u32,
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
    if lit / 0.05 >= 1.05 / lit { Color::from_u32(0x00_00_00) } else { Color::from_u32(0xff_ff_ff) }
}

const PLAIN: Markdown = Markdown { heading: None, list: None, link: None, quote: None, code: None, markup: None };

impl Source {
    const fn palette(&self, search: Color, syntax: Option<Syntax>) -> Palette {
        Palette {
            base: Color::from_u32(self.base),
            shadow: Color::from_u32(self.shadow),
            raised: Color::from_u32(self.raised),
            text: Color::from_u32(self.text),
            muted: mix(self.text, 45, self.base),
            dim: mix(self.text, 68, self.base),
            accent: Color::from_u32(self.highlight),
            on_accent: on(self.highlight),
            border: Color::from_u32(self.undertone),
            success: Color::from_u32(self.success),
            error: Color::from_u32(self.error),
            selected_bg: mix(self.undertone, 45, self.base),
            selection: mix(self.highlight, 35, self.base),
            user: Color::from_u32(self.highlight),
            assistant: Color::from_u32(self.success),
            system: Color::from_u32(self.text),
            warning: Color::from_u32(self.warning),
            code_fill: mix(self.undertone, 43, self.base),
            search,
            search_text: Color::from_u32(self.text),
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
        let source = self.source.palette(Color::from_u32(self.search), Some(self.syntax));
        Palette {
            muted: Color::from_u32(self.muted),
            selected_bg: Color::from_u32(self.fill),
            selection: Color::from_u32(self.selection),
            code_fill: Color::from_u32(self.fill),
            search_text: Color::from_u32(self.search_text),
            action: Some(source.dim),
            markdown: Markdown {
                heading: Some(Color::from_u32(error)),
                list: Some(Color::from_u32(error)),
                link: Some(Color::from_u32(highlight)),
                quote,
                code: Some(Color::from_u32(success)),
                markup: Some(Color::from_u32(self.muted)),
            },
            ..source
        }
    }
}

const ASHYO_DARK_SYNTAX: Syntax = Syntax {
    keyword: Color::from_u32(0x51_af_ef),
    operator: Color::from_u32(0x51_af_ef),
    function: Color::from_u32(0xc6_78_dd),
    method: Color::from_u32(0x46_d9_ff),
    builtin: Color::from_u32(0xc6_78_dd),
    kind: Color::from_u32(0xec_be_7b),
    string: Color::from_u32(0x98_be_65),
    number: Color::from_u32(0xda_85_48),
    constant: Color::from_u32(0xa9_a1_e1),
    variable: Color::from_u32(0xdd_ae_eb),
    comment: Color::from_u32(0x5b_62_68),
    doc: Color::from_u32(0x84_89_8e),
};

const ASHYO_LIGHT_SYNTAX: Syntax = Syntax {
    keyword: Color::from_u32(0xe4_56_49),
    operator: Color::from_u32(0x40_78_f2),
    function: Color::from_u32(0xa6_26_a4),
    method: Color::from_u32(0x01_84_bc),
    builtin: Color::from_u32(0xa6_26_a4),
    kind: Color::from_u32(0x98_68_01),
    string: Color::from_u32(0x50_a1_4f),
    number: Color::from_u32(0xda_85_48),
    constant: Color::from_u32(0xb7_51_b6),
    variable: Color::from_u32(0x6a_18_69),
    comment: Color::from_u32(0x9c_a0_a4),
    doc: Color::from_u32(0x85_88_8b),
};

const fn graphite(highlight: u32) -> Palette {
    Source {
        base: 0x0c_0e_12,
        shadow: 0x1a_1a_1a,
        raised: 0x29_29_29,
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
        raised: 0xc0_c5_cd,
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
        raised: 0x29_29_29,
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
        raised: 0xe2_e2_e2,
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

pub fn dim(color: Color, plain: Color) -> Color {
    let scale = |value: u8| ((u16::from(value) * 105 + 127) / 255) as u8;
    match (color, plain) {
        (Color::Rgb(red, green, blue), _) | (_, Color::Rgb(red, green, blue)) => {
            Color::Rgb(scale(red), scale(green), scale(blue))
        }
        _ => plain,
    }
}
