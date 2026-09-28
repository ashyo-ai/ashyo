
use std::io::ErrorKind;
use std::process::Command;

/// The clipboard tools, each the command reading the clipboard to its output, in the order they
/// are looked for.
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

/// The clipboard's text as the first clipboard tool installed reads it; an error when none is,
/// or it fails.
pub fn read_tool() -> Result<String, String> {
    for tool in tools() {
        match Command::new(tool[0]).args(&tool[1..]).output() {
            Ok(output) if output.status.success() => {
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(output) => return Err(String::from_utf8_lossy(&output.stderr).into_owned()),
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("No clipboard tool is installed.".to_owned())
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (i, &byte)| {
            word | u32::from(byte) << (16 - 8 * i)
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(word >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut word, mut bits) = (0u32, 0);
    for c in text.bytes().filter(|&c| c != b'=') {
        let value = ALPHABET.iter().position(|&a| a == c)? as u32;
        word = word << 6 | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((word >> bits & 0xff) as u8);
        }
    }
    Some(out)
}

/// The escape putting `text` on the clipboard through the terminal.
pub fn copy(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", encode(text.as_bytes()))
}

/// The escape asking the terminal for the clipboard.
pub const QUERY: &str = "\x1b]52;c;?\x07";

/// The clipboard's text in the terminal's answer to [`QUERY`] once it arrived whole: what
/// follows `52;`, the selection it names, and `;`.
pub fn answer(reply: &str) -> Option<String> {
    let (_, data) = reply.strip_prefix("52;")?.split_once(';')?;
    String::from_utf8(decode(data)?).ok()
}
