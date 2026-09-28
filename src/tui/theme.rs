
use ratatui::style::{Color, Modifier, Style};

/// Each role's color; the text role is the terminal's own.
pub struct Palette {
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

pub const GRAPHITE: Palette = Palette {
    text: Color::Reset,
    muted: Color::Rgb(0x6b, 0x70, 0x80),
    dim: Color::Rgb(0x88, 0x93, 0xa8),
    accent: Color::Rgb(0xf0, 0xd0, 0x50),
    border: Color::Rgb(0x40, 0x45, 0x50),
    border_accent: Color::Rgb(0x90, 0x98, 0xa8),
    success: Color::Rgb(0x85, 0xa8, 0x82),
    error: Color::Rgb(0xd8, 0x89, 0x89),
    selected_bg: Color::Rgb(0x2d, 0x31, 0x38),
    selection: Color::Rgb(0x26, 0x4f, 0x78),
    user: Color::Rgb(0x82, 0xaa, 0xff),
    assistant: Color::Rgb(0xc7, 0x92, 0xea),
    warning: Color::Rgb(0xe5, 0xc0, 0x7b),
};

/// The palette the screen is drawn in.
pub const P: &Palette = &GRAPHITE;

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
