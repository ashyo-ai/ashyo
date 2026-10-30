mod alert;
mod app;
mod board;
mod chat;
mod clipboard;
mod commands;
mod completion;
mod composer;
mod editor;
mod field;
mod files;
mod format;
mod frame;
mod input;
mod inspector;
mod library;
mod logs;
mod markdown;
mod picker;
mod popup;
mod reader;
mod scroll;
mod search;
mod session;
mod settings;
mod status;
mod surface;
mod tabs;
pub mod terminal;
#[cfg(test)]
mod tests;
mod text_editor;
mod theme;
mod transcript;
mod tree;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event;

pub use app::App;

const TICK: Duration = Duration::from_millis(50);

pub fn run(screen: &mut terminal::Screen, app: &mut App, termination: &AtomicBool, enhanced: bool) -> io::Result<()> {
    let mut terminated = false;
    while !app.quit {
        app.tick();
        screen.draw(|frame| app.render(frame))?;
        let mut out = io::stdout();
        for escape in app.output.drain(..) {
            out.write_all(escape.as_bytes())?;
        }
        out.flush()?;
        let mut wait = TICK;
        while event::poll(wait)? {
            app.handle_input(terminal::received(event::read()?, enhanced));
            wait = Duration::ZERO;
        }
        if !terminated && termination.load(Ordering::SeqCst) {
            terminated = true;
            app.terminate();
        }
        app.drain_events();
    }
    Ok(())
}
