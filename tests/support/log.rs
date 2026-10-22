#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Once;

use log::LevelFilter;

use super::scratch::tmpdir;

static CONFIGURE: Once = Once::new();

fn path() -> PathBuf {
    let name = format!("{}-{}.log", env!("CARGO_CRATE_NAME"), std::process::id());
    tmpdir().join("log").join(name)
}

fn configure() {
    CONFIGURE.call_once(|| {
        let path = path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(&path).unwrap();
        fern::Dispatch::new()
            .format(|out, message, record| {
                out.finish(format_args!("{} {} {message}", record.level(), record.target()));
            })
            .level(LevelFilter::Warn)
            .level_for("ashyo", LevelFilter::Trace)
            .chain(file)
            .apply()
            .unwrap();
    });
}

pub fn mark() -> u64 {
    configure();
    fs::metadata(path()).unwrap().len()
}

pub fn lines_since(mark: u64) -> Vec<String> {
    let mut file = File::open(path()).unwrap();
    file.seek(SeekFrom::Start(mark)).unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    text.lines().map(str::to_owned).collect()
}

pub fn reports_since(mark: u64, id: &str) -> Vec<String> {
    lines_since(mark)
        .into_iter()
        .filter(|line| line.starts_with("ERROR ") || line.starts_with("WARN "))
        .filter(|line| line.contains(id))
        .collect()
}

pub fn infos_since(mark: u64, text: &str) -> Vec<String> {
    lines_since(mark).into_iter().filter(|line| line.starts_with("INFO ") && line.contains(text)).collect()
}

pub fn errors_since(mark: u64, text: &str) -> Vec<String> {
    lines_since(mark).into_iter().filter(|line| line.starts_with("ERROR ") && line.contains(text)).collect()
}

pub fn messages_since(mark: u64) -> Vec<String> {
    let untargeted = |line: String| {
        let mut parts = line.splitn(3, ' ');
        let level = parts.next().unwrap_or("");
        format!("{level} {}", parts.nth(1).unwrap_or(""))
    };
    lines_since(mark).into_iter().map(untargeted).collect()
}
