//! The log a test binary shares: configured once, on first use, at `trace` for Ashyo and `warn`
//! for other crates, to `target/tmp/log/<binary>.log`, emptied first. Tests run in parallel, so
//! a test marks where the log ends before acting and reads only what was written since, keeping
//! the entries naming an id of its own.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Once;

use log::LevelFilter;

static CONFIGURE: Once = Once::new();

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("log")
        .join(concat!(env!("CARGO_CRATE_NAME"), ".log"))
}

/// Configure the logger, once per binary.
fn configure() {
    CONFIGURE.call_once(|| {
        let path = path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(&path).unwrap();
        fern::Dispatch::new()
            .format(|out, message, record| {
                out.finish(format_args!(
                    "{} {} {message}",
                    record.level(),
                    record.target()
                ));
            })
            .level(LevelFilter::Warn)
            .level_for("ashyo", LevelFilter::Trace)
            .chain(file)
            .apply()
            .unwrap();
    });
}

/// Where the log ends now, configuring it first.
pub fn mark() -> u64 {
    configure();
    fs::metadata(path()).unwrap().len()
}

/// Every line written since `mark`.
pub fn lines_since(mark: u64) -> Vec<String> {
    let mut file = File::open(path()).unwrap();
    file.seek(SeekFrom::Start(mark)).unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// Every entry at `warn` or `error` written since `mark` that names `id`: what reports a
/// failure or a degradation.
pub fn reports_since(mark: u64, id: &str) -> Vec<String> {
    lines_since(mark)
        .into_iter()
        .filter(|line| line.starts_with("ERROR ") || line.starts_with("WARN "))
        .filter(|line| line.contains(id))
        .collect()
}
