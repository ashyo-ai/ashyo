use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

const SOURCES: [&str; 5] = ["src", "data", "Cargo.toml", "Cargo.lock", "build.rs"];

const VOCABULARIES: &str = "data/tokenizers";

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

fn compress(name: &str, out: &Path) {
    let source = fs::read(Path::new(VOCABULARIES).join(format!("{name}.json"))).expect("the vocabulary is readable");
    let target = out.join(format!("{name}.json.zst"));
    let kept = fs::read(&target).ok().and_then(|compressed| zstd::decode_all(compressed.as_slice()).ok());
    if kept.is_none_or(|kept| kept != source) {
        let compressed = zstd::bulk::compress(&source, 19).expect("the vocabulary compresses");
        fs::write(target, compressed).expect("the compressed vocabulary is writable");
    }
}

fn vocabularies(out: &Path) {
    let mut names: Vec<String> = fs::read_dir(VOCABULARIES)
        .expect("the vocabularies folder is readable")
        .map(|entry| entry.expect("the vocabularies folder is readable").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| path.file_stem().and_then(|stem| stem.to_str()).expect("a vocabulary name is UTF-8").to_owned())
        .collect();
    names.sort_unstable();
    thread::scope(|scope| {
        for name in &names {
            scope.spawn(move || compress(name, out));
        }
    });
    let mut table = String::from("[\n");
    for name in &names {
        writeln!(table, "    ({name:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}.json.zst\"))),").unwrap();
    }
    table.push(']');
    fs::write(out.join("vocabularies.rs"), table).expect("the vocabulary table is writable");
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
    vocabularies(Path::new(&env::var_os("OUT_DIR").expect("Cargo sets the output folder")));
}
