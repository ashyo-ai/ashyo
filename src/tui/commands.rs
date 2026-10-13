#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    None,
    Text,
    Values(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub argument: Option<&'static str>,
    pub kind: Kind,
    pub description: &'static str,
}

impl Command {
    const fn bare(name: &'static str, description: &'static str) -> Command {
        Command { name, argument: None, kind: Kind::None, description }
    }

    const fn text(name: &'static str, argument: &'static str, description: &'static str) -> Command {
        Command { name, argument: Some(argument), kind: Kind::Text, description }
    }

    pub fn takes_argument(&self) -> bool {
        self.kind != Kind::None
    }
}

pub const MODEL: &str = "/model";
pub const RENAME: &str = "/rename";
pub const NEW: &str = "/new";
pub const TREE: &str = "/tree";
pub const CHAT: &str = "/chat";
pub const CLOSE: &str = "/close";
pub const DELETE: &str = "/delete";
pub const INSPECTOR: &str = "/inspector";
pub const SETTINGS: &str = "/settings";
pub const LIBRARY: &str = "/library";
pub const QUIT: &str = "/quit";
pub const SEND: &str = "/send";
pub const SENDAS: &str = "/sendas";
pub const SYS: &str = "/sys";
pub const SYSGEN: &str = "/sysgen";

pub const TEMP: &str = "temp";

pub const COMMANDS: &[Command] = &[
    Command {
        name: MODEL,
        argument: Some("[<id>]"),
        kind: Kind::Text,
        description: "Open the model picker, or switch straight to one model for later turns",
    },
    Command::text(RENAME, "<title>", "Rename the chat"),
    Command::bare(NEW, "Start a new chat, leaving this one as it is"),
    Command::bare(TREE, "Open the turn tree"),
    Command {
        name: CHAT,
        argument: Some("[temp]"),
        kind: Kind::Values(&[TEMP]),
        description: "Open a chat, or start a temporary one",
    },
    Command::bare(CLOSE, "Close this chat"),
    Command::bare(DELETE, "Delete messages"),
    Command::text(SEND, "<text>", "Add a user message, without generating"),
    Command::text(SENDAS, "<text>", "Add a message as the character, without generating"),
    Command::text(SYS, "<text>", "Add a system message, without generating"),
    Command::text(SYSGEN, "<prompt>", "Generate a system message from a prompt"),
    Command::bare(INSPECTOR, INSPECTOR_OFF),
    Command::bare(SETTINGS, "Open the settings menu"),
    Command::bare(LIBRARY, "Open the library"),
    Command::bare(QUIT, "Exit the application"),
];

const INSPECTOR_OFF: &str = "Inspector: off";
const INSPECTOR_ON: &str = "Inspector: on";

pub fn description(command: &Command, inspector: bool) -> &'static str {
    if command.name == INSPECTOR && inspector { INSPECTOR_ON } else { command.description }
}

pub fn lookup<'a>(commands: &'a [Command], name: &str) -> Option<&'a Command> {
    commands.iter().find(|command| command.name == name)
}

pub fn argument_hint(commands: &[Command], text: &str) -> Option<String> {
    if text.contains('\n') {
        return None;
    }
    let name = text.trim_start().strip_suffix(' ')?;
    let argument = lookup(commands, name)?.argument?;
    Some(argument.replace(['[', ']'], ""))
}
