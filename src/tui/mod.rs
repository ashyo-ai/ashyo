//! The terminal interface: the application drawn with `ratatui` and driven by `crossterm`'s
//! key events, the runtime's stream events drained between them.

mod app;
mod chat;
mod editor;
mod field;
mod format;
mod home;
mod inspector;
mod library;
mod modal;
mod settings;
#[cfg(test)]
mod tests;

use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

pub use app::App;
use app::{Screen, Status};

/// How long a wait for a key lasts before the stream events are drained and the screen redrawn.
const TICK: Duration = Duration::from_millis(50);

/// Draw `app` and feed it keys and stream events until it quits.
pub fn run(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    while !app.quit {
        app.tick();
        terminal.draw(|frame| render(frame, app))?;
        if event::poll(TICK)?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.handle_key(key);
        }
        app.drain_events();
    }
    Ok(())
}

/// The keys the top screen offers.
fn hints(app: &App) -> &'static str {
    match app.screen() {
        Screen::Home(_) => {
            "↑↓ select · Enter open · r rename · d delete · PgUp/PgDn page · L library · q quit"
        }
        Screen::Chat(chat) if chat.focus == chat::Focus::Composer => {
            "Enter send · ←→ swipe · Tab transcript · Esc stop · Ctrl+C quit"
        }
        Screen::Chat(_) => {
            "↑↓ turn · e edit · R reasoning · z thinking · t toggle · d delete · K/J move · ←→ swipe · c continue · i itemization · v select · p inspector · n rename · s settings · q close"
        }
        Screen::Settings(_) => {
            "Tab tab · ↑↓ field · Enter edit · u reset · s save · a save as · r rename · x delete · m model · L library · Esc back"
        }
        Screen::Library(_) => "←→ pane · ↑↓ select · Enter edit · m model · Esc back",
        Screen::Inspector(_) => "↑↓ PgUp/PgDn scroll · Enter send prompt · Esc cancel generation",
        Screen::Itemization(_) => "Tab tab · ↑↓ move · Enter expand · Esc close",
    }
}

/// The top screen's title.
fn title(app: &App) -> &'static str {
    match app.screen() {
        Screen::Home(_) => "Home",
        Screen::Chat(_) => "Chat",
        Screen::Settings(_) => "Chat settings",
        Screen::Library(_) => "Library",
        Screen::Inspector(_) => "Prompt inspector",
        Screen::Itemization(_) => "Prompt itemization",
    }
}

/// Draw `app`: the header, the top screen, the status line, the key hints, and the modal.
pub fn render(frame: &mut Frame, app: &App) {
    let [header, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(2),
    ])
    .areas(frame.area());
    frame.render_widget(
        Line::from(vec!["Ashyo".bold(), format!(" · {}", title(app)).into()]),
        header,
    );
    match app.screen() {
        Screen::Home(home) => home.render(frame, body),
        Screen::Chat(chat) => chat.render(frame, body, app.live.as_ref()),
        Screen::Settings(settings) => settings.render(frame, body),
        Screen::Library(library) => library.render(frame, body),
        Screen::Inspector(inspector) => inspector.render(frame, body),
        Screen::Itemization(itemization) => itemization.render(frame, body),
    }
    match &app.status {
        Some(Status::Error(message)) => {
            frame.render_widget(Line::from(message.as_str()).red(), status)
        }
        Some(Status::Info(message)) => {
            frame.render_widget(Line::from(message.as_str()).green(), status)
        }
        None => {}
    }
    frame.render_widget(
        Paragraph::new(hints(app)).dim().wrap(Wrap { trim: true }),
        keys,
    );
    if let Some(modal) = &app.modal {
        modal::render(frame, body, modal);
    }
}
