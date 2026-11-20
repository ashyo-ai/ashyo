use std::io::{self, Stdout, Write};
use std::mem::ManuallyDrop;
use std::panic::{self, PanicHookInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;

use ashyo::runtime::StreamEvent;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, Event, KeyCode, KeyEvent,
    KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use crossterm::{cursor, execute};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use signal_hook::consts::{SIGHUP, SIGTERM};
use signal_hook::iterator::Signals;

pub const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";
pub const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

pub type Screen = ManuallyDrop<Terminal<CrosstermBackend<Stdout>>>;

pub fn enter(out: &mut impl Write, enhanced: bool) -> io::Result<()> {
    execute!(out, EnterAlternateScreen, SetTitle("ashyo"), EnableBracketedPaste, EnableFocusChange)?;
    if enhanced {
        let flags =
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
    }
    out.write_all(MOUSE_ON.as_bytes())?;
    out.flush()
}

pub fn leave(out: &mut impl Write, enhanced: bool) -> io::Result<()> {
    out.write_all(MOUSE_OFF.as_bytes())?;
    if enhanced {
        execute!(out, PopKeyboardEnhancementFlags)?;
    }
    execute!(out, DisableFocusChange, DisableBracketedPaste, LeaveAlternateScreen, cursor::Show)
}

pub fn release_on_panic(
    release: impl Fn() + Send + Sync + 'static,
    previous: Box<dyn Fn(&PanicHookInfo) + Send + Sync>,
) -> Box<dyn Fn(&PanicHookInfo) + Send + Sync> {
    Box::new(move |info| {
        release();
        previous(info);
    })
}

pub fn enhanced() -> bool {
    supports_keyboard_enhancement().unwrap_or(false)
}

pub fn received(event: Event, enhanced: bool) -> Event {
    match event {
        Event::Key(key)
            if !enhanced
                && key.code == KeyCode::Char('h')
                && key.modifiers - KeyModifiers::ALT == KeyModifiers::CONTROL =>
        {
            Event::Key(KeyEvent { code: KeyCode::Backspace, modifiers: key.modifiers - KeyModifiers::CONTROL, ..key })
        }
        event => event,
    }
}

pub fn read_into(events: Sender<StreamEvent>, enhanced: bool) {
    let reading = move || loop {
        let read = event::read().map(|event| received(event, enhanced));
        let failed = read.is_err();
        if events.send(StreamEvent::Terminal(read)).is_err() || failed {
            return;
        }
    };
    thread::Builder::new().name("terminal-reader".to_owned()).spawn(reading).expect("the OS starts a thread");
}

pub fn init() -> io::Result<(Screen, bool)> {
    enable_raw_mode()?;
    let enhanced = enhanced();
    panic::set_hook(release_on_panic(move || restore(enhanced), panic::take_hook()));
    let screen = enter(&mut io::stdout(), enhanced).and_then(|()| Terminal::new(CrosstermBackend::new(io::stdout())));
    if screen.is_err() {
        restore(enhanced);
    }
    Ok((ManuallyDrop::new(screen?), enhanced))
}

pub fn catch_termination(wake: Sender<StreamEvent>) -> Arc<AtomicBool> {
    let termination = Arc::new(AtomicBool::new(false));
    let mut signals = Signals::new([SIGHUP, SIGTERM]).expect("SIGHUP and SIGTERM take a handler");
    let caught = Arc::clone(&termination);
    let forwarding = move || {
        for _ in signals.forever() {
            caught.store(true, Ordering::SeqCst);
            let _ = wake.send(StreamEvent::Wake);
        }
    };
    thread::Builder::new().name("signals".to_owned()).spawn(forwarding).expect("the OS starts a thread");
    termination
}

pub fn restore(enhanced: bool) {
    let _ = leave(&mut io::stdout(), enhanced);
    let _ = disable_raw_mode();
}
