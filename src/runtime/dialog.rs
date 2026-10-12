use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

use super::{Result, Runtime};
use crate::files::{read_optional, write_atomic};

const FILE: &str = "file-dialog.json";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct DialogState {
    pub directory: Option<PathBuf>,
    pub hidden: bool,
}

impl Runtime {
    pub fn file_dialog(&self) -> DialogState {
        let saved = read_optional(&self.paths.data_dir().join(FILE)).ok().flatten();
        saved.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save_file_dialog(&self, state: &DialogState) -> Result<()> {
        let directory = state.directory.as_ref().map(|directory| directory.to_string_lossy());
        let text = json!({"directory": directory, "hidden": state.hidden}).to_string();
        Ok(write_atomic(&self.paths.data_dir().join(FILE), &text)?)
    }
}
