use std::path::Path;
use std::process::{Command, Stdio};

use crate::scratch;

fn ashyo(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ashyo"))
        .args(args)
        .env_clear()
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!root.exists(), "{args:?} touches no file");
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (output.status.code(), text(output.stdout), text(output.stderr))
}

#[test]
fn the_version_prints_the_version_line_the_build_stamped() {
    let version = format!("{}\n", env!("ASHYO_VERSION"));
    assert_eq!(ashyo(&scratch::dir("version"), &["--version"]), (Some(0), version, String::new()));
}

#[test]
fn the_first_unknown_argument_is_refused_and_help_is_unknown() {
    let root = scratch::dir("arguments");
    let refused = |arg: &str| (Some(2), String::new(), format!("ashyo: unknown option {arg}\n"));
    assert_eq!(ashyo(&root, &["--help"]), refused("--help"));
    assert_eq!(ashyo(&root, &["--version", "-h", "-V"]), refused("-h"));
}
