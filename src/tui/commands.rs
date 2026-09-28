
/// A command: the word typed, leading slash included; what follows it, none for a command taking
/// nothing; and what it does, capitalized because it stands beside the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub argument: Option<&'static str>,
    pub description: &'static str,
}

pub const KEYS: &str = "/keys";
pub const SETTINGS: &str = "/settings";
pub const LIBRARY: &str = "/library";
pub const QUIT: &str = "/quit";

/// In the order they are listed.
pub const COMMANDS: &[Command] = &[
    Command {
        name: KEYS,
        argument: None,
        description: "Show keyboard shortcuts",
    },
    Command {
        name: SETTINGS,
        argument: None,
        description: "Open the settings menu",
    },
    Command {
        name: LIBRARY,
        argument: None,
        description: "Open the library",
    },
    Command {
        name: QUIT,
        argument: None,
        description: "Exit the application",
    },
];

/// The command of `commands` named `name`.
pub fn lookup<'a>(commands: &'a [Command], name: &str) -> Option<&'a Command> {
    commands.iter().find(|command| command.name == name)
}

/// The word typed and the hint for what follows, as the key help lists a command.
pub fn label(command: &Command) -> String {
    match command.argument {
        Some(argument) => format!("{} {argument}", command.name),
        None => command.name.to_owned(),
    }
}

/// What the composer draws after its cursor while it holds `text` with the cursor at its end: a
/// command of `commands` taking an argument, named, and one space, gives its argument's hint,
/// the brackets that mark it optional dropped.
pub fn argument_hint(commands: &[Command], text: &str) -> Option<String> {
    if text.contains('\n') {
        return None;
    }
    let name = text.trim_start().strip_suffix(' ')?;
    let argument = lookup(commands, name)?.argument?;
    Some(argument.replace(['[', ']'], ""))
}
