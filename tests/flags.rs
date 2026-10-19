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

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

#[test]
fn the_version_names_the_package_version_and_the_commit_built_from() {
    let sources = ["status", "--porcelain", "--", "src", "data", "Cargo.toml", "Cargo.lock", "build.rs"];
    let tracked = git(&["ls-files", "--error-unmatch", "--", "Cargo.toml"]);
    let commit = tracked.and_then(|_| git(&["rev-parse", "--short", "HEAD"])).map(|head| {
        let dirty = if git(&sources).unwrap().is_empty() { "" } else { "-dirty" };
        format!(" ({head}{dirty})")
    });
    let version = format!("ashyo {}{}\n", env!("CARGO_PKG_VERSION"), commit.unwrap_or_default());
    assert_eq!(ashyo(&scratch::dir("version"), &["--version"]), (Some(0), version, String::new()));
}

#[test]
fn the_help_lists_the_flags_the_resolved_paths_and_the_logging_variables() {
    let root = scratch::dir("help");
    let help = format!(
        "Usage: ashyo [--help | --version]

Options:
  --help     Print this help and exit.
  --version  Print the version and exit.

Files:
  Config file     {}
  Data directory  {}/

Environment:
  ASHYO_LOG         The log level: off, error, warn, info, debug or trace. Default: info.
  ASHYO_LOG_OUTPUT  Where the log goes: a comma-separated list of file, stdout and stderr.
                    Default: file, which is ashyo.log in the data directory.
",
        root.join("config/ashyo/ashyo.json").display(),
        root.join("data/ashyo").display()
    );
    assert_eq!(ashyo(&root, &["--help"]), (Some(0), help, String::new()));
}

#[test]
fn the_first_unknown_argument_is_refused_or_else_the_first_flag_acts() {
    let root = scratch::dir("arguments");
    let refused = (Some(2), String::new(), "ashyo: unknown option -h; try --help\n".to_owned());
    assert_eq!(ashyo(&root, &["--version", "-h", "-V"]), refused);
    assert_eq!(ashyo(&root, &["--version", "--help"]).1, ashyo(&root, &["--version"]).1);
    assert!(ashyo(&root, &["--help", "--version"]).1.starts_with("Usage: ashyo"));
}
