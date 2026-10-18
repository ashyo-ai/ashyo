use super::lore::repoint;
use super::{Config, RegexScript};

pub const REGEX_SCRIPTS: &str = "regex_scripts";

impl Config {
    pub fn regex_script(&self, name: &str) -> Option<&RegexScript> {
        self.regex_scripts.iter().find(|script| script.name == name)
    }

    pub(super) fn repoint_regex_script(&mut self, name: &str, to: Option<&str>) {
        for character in &mut self.characters {
            repoint(&mut character.regex_scripts, name, to);
        }
    }
}
