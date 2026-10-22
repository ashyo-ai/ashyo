use std::fs;
use std::io;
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

fn unheard(env: &[(&str, &Path)]) -> Option<i32> {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let mut command = Command::new(env!("CARGO_BIN_EXE_ashyo"));
    command.env_clear().envs(env.iter().copied()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(writer);
    command.status().unwrap().code()
}

#[test]
fn a_missing_home_fails_with_status_1_when_stderr_is_closed() {
    assert_eq!(unheard(&[]), Some(1));
}

#[test]
fn an_unopenable_log_file_fails_with_status_1_when_stderr_is_closed() {
    let root = scratch::made("unopenable");
    let (config, data) = (root.join("config"), root.join("data"));
    fs::create_dir_all(data.join("ashyo").join("ashyo.log")).unwrap();
    assert_eq!(unheard(&[("XDG_CONFIG_HOME", &config), ("XDG_DATA_HOME", &data)]), Some(1));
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
