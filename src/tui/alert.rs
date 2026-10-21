use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

use ashyo::config::ReplyAlert;
use ashyo::runtime::{self, Answer};
use ashyo::view::TurnView;
use log::info;

use super::app::{App, Awaiting};
use super::chat::Chat;
use super::status::TEMPORARY;

pub const BELL: &str = "\x07";

pub type Notifier = Arc<dyn Fn(&str) -> io::Result<()> + Send + Sync>;

#[derive(Clone, Copy)]
pub enum Ending<'a> {
    Replied(&'a TurnView),
    Empty,
    Failed(&'a str),
}

pub fn notify_send(body: &str) -> io::Result<()> {
    let sent =
        Command::new("notify-send").args(["--app-name=Ashyo", "--", "Ashyo", body]).stdin(Stdio::null()).output()?;
    if sent.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{}; {}", sent.status, String::from_utf8_lossy(&sent.stderr).trim())))
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn speaker(chat: &Chat, turn: Option<&TurnView>) -> String {
    let started = chat.live.as_ref().and_then(|live| live.turn.as_ref());
    let message = turn.or(started).and_then(|turn| turn.active());
    message.map_or_else(|| chat.character.clone(), |message| message.participant.to_string())
}

impl App {
    pub fn alert(&mut self, chat_id: &str, ending: Ending) {
        let wanted = match self.ui.reply_alert {
            ReplyAlert::Off => false,
            ReplyAlert::WhenUnfocused => !self.terminal_focused,
            ReplyAlert::Always => true,
        };
        let Some(chat) = self.open_chats().find(|chat| chat.id == chat_id).filter(|_| wanted) else {
            return;
        };
        let name = format!("{}{}", chat.name, if chat.temporary { TEMPORARY } else { "" });
        let body = escaped(&match ending {
            Ending::Replied(turn) => format!("{} replied in {name}", speaker(chat, Some(turn))),
            Ending::Empty => format!("{} sent an empty reply in {name}", speaker(chat, None)),
            Ending::Failed(reason) => format!("Generation failed in {name}: {reason}"),
        });
        let notify = Arc::clone(&self.notify);
        let request = self.runtime.start_request("reply alert", move |_| {
            let path = PathBuf::from("notify-send");
            notify(&body).map(|()| Answer::Alerted).map_err(|error| runtime::Error::Io { path, error })
        });
        self.pending.insert(request, Awaiting::Alert);
    }

    pub fn alert_failed(&mut self, error: &runtime::Error) {
        info!("Could not notify the desktop, so the terminal bell rings: {error}");
        self.output.push(BELL.to_owned());
    }
}
