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
mod popup;
mod scroll;
mod search;
mod settings;
mod status;
mod tabs;
pub mod terminal;
#[cfg(test)]
mod tests;
mod theme;
mod transcript;
mod tree;

use std::io::{self, Write};
use std::time::Duration;

use crossterm::event;

pub use app::App;

const TICK: Duration = Duration::from_millis(50);

pub fn run(screen: &mut terminal::Screen, app: &mut App) -> io::Result<()> {
    format::set_locale(sys_locale::get_locale().as_deref());
    while !app.quit {
        app.tick();
        screen.draw(|frame| app.render(frame))?;
        let mut out = io::stdout();
        for escape in app.output.drain(..) {
            out.write_all(escape.as_bytes())?;
        }
        out.flush()?;
        if event::poll(TICK)? {
            app.handle_input(event::read()?);
            while event::poll(Duration::ZERO)? {
                app.handle_input(event::read()?);
            }
        }
        app.drain_events();
    }
    Ok(())
}
