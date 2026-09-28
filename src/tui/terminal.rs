
use std::io::{self, Stdout, Write};
use std::panic::{self, PanicHookInfo};

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use crossterm::{cursor, execute};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// Mouse reporting in cell-motion mode, a drag reported with its button and bare motion not, in
/// SGR's encoding.
pub const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";
pub const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

pub type Screen = Terminal<CrosstermBackend<Stdout>>;

/// Take the screen: the alternate screen and the mouse to `out`, the paste bracketed, and the
/// keys disambiguated if `enhanced`.
pub fn enter(out: &mut impl Write, enhanced: bool) -> io::Result<()> {
    execute!(
        out,
        EnterAlternateScreen,
        SetTitle("ashyo"),
        EnableBracketedPaste
    )?;
    if enhanced {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
    }
    out.write_all(MOUSE_ON.as_bytes())?;
    out.flush()
}

/// Give the screen back: everything [`enter`] took, in reverse.
pub fn leave(out: &mut impl Write, enhanced: bool) -> io::Result<()> {
    out.write_all(MOUSE_OFF.as_bytes())?;
    if enhanced {
        execute!(out, PopKeyboardEnhancementFlags)?;
    }
    execute!(
        out,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        cursor::Show
    )
}

/// The hook running `release`, then `previous`, for a panic: the terminal is given back before
/// the panic is reported, so the report is readable.
pub fn release_on_panic(
    release: impl Fn() + Send + Sync + 'static,
    previous: Box<dyn Fn(&PanicHookInfo) + Send + Sync>,
) -> Box<dyn Fn(&PanicHookInfo) + Send + Sync> {
    Box::new(move |info| {
        release();
        previous(info);
    })
}

/// Whether the terminal disambiguates keys, which [`enter`] asks of it when it does.
pub fn enhanced() -> bool {
    supports_keyboard_enhancement().unwrap_or(false)
}

/// Take the terminal in raw mode, and give it back if a panic comes first. Returns the screen,
/// and whether its keys are disambiguated.
pub fn init() -> io::Result<(Screen, bool)> {
    enable_raw_mode()?;
    let enhanced = enhanced();
    panic::set_hook(release_on_panic(
        move || restore(enhanced),
        panic::take_hook(),
    ));
    let screen = enter(&mut io::stdout(), enhanced)
        .and_then(|()| Terminal::new(CrosstermBackend::new(io::stdout())));
    if screen.is_err() {
        restore(enhanced);
    }
    Ok((screen?, enhanced))
}

/// Give the terminal back, as it was before [`init`]; a failure is past mending.
pub fn restore(enhanced: bool) {
    let _ = leave(&mut io::stdout(), enhanced);
    let _ = disable_raw_mode();
}
