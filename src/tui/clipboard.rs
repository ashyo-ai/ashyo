use std::io::ErrorKind;
use std::process::Command;

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

fn tools() -> Vec<&'static [&'static str]> {
    let mut tools: Vec<&'static [&'static str]> = Vec::new();
    if cfg!(target_os = "macos") {
        tools.push(&["pbpaste"]);
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        tools.push(&["wl-paste", "--no-newline"]);
    }
    tools.push(&["xclip", "-out", "-selection", "clipboard"]);
    tools.push(&["xsel", "--output", "--clipboard"]);
    tools.push(&["termux-clipboard-get"]);
    tools
}

pub fn read_tool() -> Result<String, String> {
    for tool in tools() {
        match Command::new(tool[0]).args(&tool[1..]).output() {
            Ok(output) if output.status.success() => {
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(output) => return Err(String::from_utf8_lossy(&output.stderr).into_owned()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("No clipboard tool is installed.".to_owned())
}

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

pub fn copy(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", BASE64.encode(text))
}

pub const QUERY: &str = "\x1b]52;c;?\x07";

pub fn answer(reply: &str) -> Option<String> {
    let (_, data) = reply.strip_prefix("52;")?.split_once(';')?;
    String::from_utf8(BASE64.decode(data).ok()?).ok()
}
