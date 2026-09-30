//! The frame in `ratatui` over `crossterm` input, runtime stream events drained between.

mod app;
mod board;
mod chat;
mod clipboard;
mod commands;
mod completion;
mod composer;
mod editor;
mod field;
mod format;
mod frame;
mod input;
mod inspector;
mod keyshelp;
mod library;
mod markdown;
mod picker;
mod scroll;
mod settings;
mod status;
pub mod terminal;
#[cfg(test)]
mod tests;
mod theme;
mod transcript;
mod tree;

use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::event;

pub use app::App;

/// How long a wait for input lasts before the stream events are drained.
const TICK: Duration = Duration::from_millis(50);

/// The longest an idle screen goes undrawn, for anything the clock changes that `animating` misses.
const HEARTBEAT: Duration = Duration::from_secs(1);

/// Drawn after input or an event, every tick while animating, else once a heartbeat.
pub fn run(screen: &mut terminal::Screen, app: &mut App) -> io::Result<()> {
    let mut changed = true;
    let mut drawn = Instant::now();
    while !app.quit {
        app.tick();
        if changed || app.animating() || drawn.elapsed() >= HEARTBEAT {
            screen.draw(|frame| app.render(frame))?;
            drawn = Instant::now();
        }
        let mut out = io::stdout();
        for escape in app.output.drain(..) {
            out.write_all(escape.as_bytes())?;
        }
        out.flush()?;
        changed = event::poll(TICK)?;
        if changed {
            app.handle_input(event::read()?);
            while event::poll(Duration::ZERO)? {
                app.handle_input(event::read()?);
            }
        }
        changed |= app.drain_events();
    }
    Ok(())
}
