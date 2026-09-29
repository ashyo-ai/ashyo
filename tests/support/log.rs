//! One file per process at `target/tmp/log/<binary>-<pid>.log`, so under nextest each test has its own and
//! under `cargo test` a binary's parallel tests read only since their mark.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Once;

use log::LevelFilter;

static CONFIGURE: Once = Once::new();

fn path() -> PathBuf {
    let name = format!("{}-{}.log", env!("CARGO_CRATE_NAME"), std::process::id());
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("log").join(name)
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

/// Configures the logger first.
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

/// Entries at `warn` or `error` naming `id`: what reports a failure or a degradation.
pub fn reports_since(mark: u64, id: &str) -> Vec<String> {
    lines_since(mark)
        .into_iter()
        .filter(|line| line.starts_with("ERROR ") || line.starts_with("WARN "))
        .filter(|line| line.contains(id))
        .collect()
}
