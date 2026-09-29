//! The slash commands, one table the dock, help, and send share.

/// What a command's argument is; a set's values are offered once the name and a space are typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    None,
    Text,
    Values(&'static [&'static str]),
}

/// The name includes the leading slash; the description is capitalized, standing beside the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub argument: Option<&'static str>,
    pub kind: Kind,
    pub description: &'static str,
}

impl Command {
    /// Whether taking the name from the dock leaves a space for an argument after it.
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
pub const KEYS: &str = "/keys";
pub const SETTINGS: &str = "/settings";
pub const LIBRARY: &str = "/library";
pub const QUIT: &str = "/quit";

/// A temporary chat in place of the picker.
pub const TEMP: &str = "temp";

/// In the order they are listed.
pub const COMMANDS: &[Command] = &[
    Command {
        name: MODEL,
        argument: Some("[<id>]"),
        kind: Kind::Text,
        description: "Open the model picker, or switch straight to one model for later turns",
    },
    Command {
        name: RENAME,
        argument: Some("<title>"),
        kind: Kind::Text,
        description: "Rename the chat",
    },
    Command {
        name: NEW,
        argument: None,
        kind: Kind::None,
        description: "Start a new chat, leaving this one as it is",
    },
    Command {
        name: TREE,
        argument: None,
        kind: Kind::None,
        description: "Open the turn tree",
    },
    Command {
        name: CHAT,
        argument: Some("[temp]"),
        kind: Kind::Values(&[TEMP]),
        description: "Open a chat, or start a temporary one",
    },
    Command {
        name: CLOSE,
        argument: None,
        kind: Kind::None,
        description: "Close this chat",
    },
    Command {
        name: DELETE,
        argument: None,
        kind: Kind::None,
        description: "Delete messages",
    },
    Command {
        name: INSPECTOR,
        argument: None,
        kind: Kind::None,
        description: INSPECTOR_OFF,
    },
    Command {
        name: KEYS,
        argument: None,
        kind: Kind::None,
        description: "Show keyboard shortcuts",
    },
    Command {
        name: SETTINGS,
        argument: None,
        kind: Kind::None,
        description: "Open the settings menu",
    },
    Command {
        name: LIBRARY,
        argument: None,
        kind: Kind::None,
        description: "Open the library",
    },
    Command {
        name: QUIT,
        argument: None,
        kind: Kind::None,
        description: "Exit the application",
    },
];

const INSPECTOR_OFF: &str = "Inspector: off";
const INSPECTOR_ON: &str = "Inspector: on";

/// State-carrying commands read their state.
pub fn description(command: &Command, inspector: bool) -> &'static str {
    if command.name == INSPECTOR && inspector {
        INSPECTOR_ON
    } else {
        command.description
    }
}

pub fn lookup<'a>(commands: &'a [Command], name: &str) -> Option<&'a Command> {
    commands.iter().find(|command| command.name == name)
}

/// As the key help lists a command.
pub fn label(command: &Command) -> String {
    match command.argument {
        Some(argument) => format!("{} {argument}", command.name),
        None => command.name.to_owned(),
    }
}

/// For a named argument-taking command and one space at the cursor; optional brackets dropped.
pub fn argument_hint(commands: &[Command], text: &str) -> Option<String> {
    if text.contains('\n') {
        return None;
    }
    let name = text.trim_start().strip_suffix(' ')?;
    let argument = lookup(commands, name)?.argument?;
    Some(argument.replace(['[', ']'], ""))
}
