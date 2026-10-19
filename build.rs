use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCES: [&str; 5] = ["src", "data", "Cargo.toml", "Cargo.lock", "build.rs"];

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("--no-optional-locks").args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn watch(path: &Path) {
    println!("cargo::rerun-if-changed={}", path.display());
}

fn commit() -> Option<String> {
    git(&["ls-files", "--error-unmatch", "--", "Cargo.toml"])?;
    let found =
        git(&["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir", "--symbolic-full-name", "HEAD"])?;
    let mut lines = found.lines();
    let (git_dir, common_dir, head) = (PathBuf::from(lines.next()?), PathBuf::from(lines.next()?), lines.next()?);
    watch(&git_dir.join("HEAD"));
    for name in ["packed-refs", "reftable"] {
        let path = common_dir.join(name);
        if path.exists() {
            watch(&path);
        }
    }
    if head != "HEAD"
        && let Some(reference) = common_dir.join(head).ancestors().find(|path| path.exists())
    {
        watch(reference);
    }
    let short = git(&["rev-parse", "--short", "HEAD"])?;
    let dirty = git(&[["status", "--porcelain", "--"].as_slice(), &SOURCES].concat())?;
    Some(format!("{}{}", short.trim(), if dirty.is_empty() { "" } else { "-dirty" }))
}

fn main() {
    for source in SOURCES {
        watch(Path::new(source));
    }
    let version = env::var("CARGO_PKG_VERSION").expect("Cargo sets the package version");
    let line = match commit() {
        Some(commit) => format!("ashyo {version} ({commit})"),
        None => format!("ashyo {version}"),
    };
    println!("cargo::rustc-env=ASHYO_VERSION={line}");
}
