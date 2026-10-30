#![allow(dead_code)]

use std::fmt::Write;
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

use log::LevelFilter;

static CONFIGURE: Once = Once::new();

static WRITTEN: Mutex<String> = Mutex::new(String::new());

fn written() -> MutexGuard<'static, String> {
    WRITTEN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn configure() {
    CONFIGURE.call_once(|| {
        fern::Dispatch::new()
            .format(|out, message, record| {
                out.finish(format_args!("{} {} {message}", record.level(), record.target()));
            })
            .level(LevelFilter::Warn)
            .level_for("ashyo", LevelFilter::Trace)
            .chain(fern::Output::call(|record| {
                let _ = writeln!(written(), "{}", record.args());
            }))
            .apply()
            .unwrap();
    });
}

pub fn mark() -> usize {
    configure();
    written().len()
}

pub fn lines_since(mark: usize) -> Vec<String> {
    written()[mark..].lines().map(str::to_owned).collect()
}

pub fn reports_since(mark: usize, id: &str) -> Vec<String> {
    lines_since(mark)
        .into_iter()
        .filter(|line| line.starts_with("ERROR ") || line.starts_with("WARN "))
        .filter(|line| line.contains(id))
        .collect()
}

pub fn infos_since(mark: usize, text: &str) -> Vec<String> {
    lines_since(mark).into_iter().filter(|line| line.starts_with("INFO ") && line.contains(text)).collect()
}

pub fn errors_since(mark: usize, text: &str) -> Vec<String> {
    lines_since(mark).into_iter().filter(|line| line.starts_with("ERROR ") && line.contains(text)).collect()
}

pub fn messages_since(mark: usize) -> Vec<String> {
    let untargeted = |line: String| {
        let mut parts = line.splitn(3, ' ');
        let level = parts.next().unwrap_or("");
        format!("{level} {}", parts.nth(1).unwrap_or(""))
    };
    lines_since(mark).into_iter().map(untargeted).collect()
}
