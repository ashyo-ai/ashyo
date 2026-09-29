
use std::cell::Cell;
use std::ops::Deref;

use ashyo::config::ColorScheme;
use ratatui::style::{Color, Modifier, Style};

/// The background every cell is painted in, and each role's color.
pub struct Palette {
    pub base: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
    pub accent: Color,
    pub border: Color,
    pub border_accent: Color,
    pub success: Color,
    pub error: Color,
    pub selected_bg: Color,
    pub selection: Color,
    pub user: Color,
    pub assistant: Color,
    pub warning: Color,
}

/// A scheme's own colors, each `0xrrggbb`.
struct Source {
    base: u32,
    undertone: u32,
    highlight: u32,
    text: u32,
    error: u32,
    warning: u32,
    success: u32,
}

/// `color` as a 24-bit color.
const fn rgb(color: u32) -> Color {
    Color::Rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

const fn mix(color: u32, percent: u32, base: u32) -> Color {
    const fn channel(color: u32, percent: u32, base: u32, shift: u32) -> u8 {
        let (a, b) = ((color >> shift) & 0xff, (base >> shift) & 0xff);
        ((a * percent + b * (100 - percent) + 50) / 100) as u8
    }
    Color::Rgb(
        channel(color, percent, base, 16),
        channel(color, percent, base, 8),
        channel(color, percent, base, 0),
    )
}

impl Source {
    /// The roles as the scheme fills them.
    const fn palette(&self) -> Palette {
        Palette {
            base: rgb(self.base),
            text: rgb(self.text),
            // Subtle text: the text 45% into the base.
            muted: mix(self.text, 45, self.base),
            // Muted text: the text 68% into the base.
            dim: mix(self.text, 68, self.base),
            accent: rgb(self.highlight),
            border: rgb(self.undertone),
            // `--ui-border-accented`, the highlight 62% into the base.
            border_accent: mix(self.highlight, 62, self.base),
            success: rgb(self.success),
            error: rgb(self.error),
            // A selected panel's background: the undertone 45% into the base.
            selected_bg: mix(self.undertone, 45, self.base),
            selection: mix(self.highlight, 35, self.base),
            user: rgb(self.highlight),
            assistant: rgb(self.success),
            warning: rgb(self.warning),
        }
    }
}

/// A dark scheme in `highlight`.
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
    .palette()
}

/// A light scheme in `highlight`.
const fn mist(highlight: u32) -> Palette {
    Source {
        base: 0xd6dbe3,
        undertone: 0xabb2bf,
        highlight,
        text: 0x0c0e12,
        error: 0xbe5046,
        warning: 0x8a5f1f,
        success: 0x4f6f3a,
    }
    .palette()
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

/// The palette `scheme` fills.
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
    }
}

thread_local! {
    /// The scheme this thread draws in, the config's default until a frame is drawn.
    static SHOWN: Cell<ColorScheme> = const { Cell::new(ColorScheme::BlueGraphite) };
}

/// The palette the screen is drawn in, as `P`.
pub struct Shown;

impl Deref for Shown {
    type Target = Palette;

    fn deref(&self) -> &Palette {
        palette(shown())
    }
}

/// The palette the screen is drawn in: the scheme's [`show`] last chose on this thread.
pub static P: Shown = Shown;

/// Draw in `scheme`'s palette from now on.
pub fn show(scheme: ColorScheme) {
    SHOWN.with(|shown| shown.set(scheme));
}

/// The scheme the screen is drawn in.
pub fn shown() -> ColorScheme {
    SHOWN.with(Cell::get)
}

/// What every cell is painted in before anything is drawn on it: the text on the base.
pub fn screen() -> Style {
    Style::new().bg(P.base).fg(P.text)
}

/// Text in `color`.
pub fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

/// Text in `color`, bold.
pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

/// The band a picker lays under its chosen row: the selectedBg background and the accent.
pub fn band() -> Style {
    Style::new().bg(P.selected_bg).fg(P.accent)
}
