//! Where the binary's log entries go: the outputs `ASHYO_LOG_OUTPUT` names, comma-separated
//! among `file`, `stdout`, and `stderr`, `file` when unset, the file being `ashyo.log` in the
//! data directory, appended; at the level `ASHYO_LOG` names among `off`, `error`, `warn`, `info`,
//! `debug`, and `trace`, `info` when unset. Other crates' entries pass at `warn` at most, so no
//! dependency's debug output, which may show a request's headers, reaches a log.

use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::panic::{self, PanicHookInfo};
use std::path::Path;
use std::thread::{self, ThreadId};

use log::{LevelFilter, Record};

/// The variable naming the level.
const LEVEL_VARIABLE: &str = "ASHYO_LOG";

/// The variable naming the outputs.
const OUTPUT_VARIABLE: &str = "ASHYO_LOG_OUTPUT";

/// The log file's name in the data directory.
const LOG_FILE: &str = "ashyo.log";

/// Where entries go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    File,
    Stdout,
    Stderr,
}

/// `name`'s value; none when unset or empty, an error when it is not Unicode.
fn variable(name: &str) -> Result<Option<String>, String> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid Unicode.")),
    }
}

/// The level `value` names, case aside; `info` when there is none.
fn parse_level(value: Option<&str>) -> Result<LevelFilter, String> {
    let Some(value) = value else {
        return Ok(LevelFilter::Info);
    };
    value.trim().parse().map_err(|_| {
        format!(
            "{LEVEL_VARIABLE} is {value:?}, not one of off, error, warn, info, debug, or trace."
        )
    })
}

/// The outputs `value` names, comma-separated, case and surrounding space aside, each once in
/// the order first named; `file` when there is none.
fn parse_outputs(value: Option<&str>) -> Result<Vec<Output>, String> {
    let Some(value) = value else {
        return Ok(vec![Output::File]);
    };
    let mut outputs = Vec::new();
    for name in value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let output = match name.to_ascii_lowercase().as_str() {
            "file" => Output::File,
            "stdout" => Output::Stdout,
            "stderr" => Output::Stderr,
            _ => {
                return Err(format!(
                    "{OUTPUT_VARIABLE} names {name:?}, not one of file, stdout, or stderr."
                ));
            }
        };
        if !outputs.contains(&output) {
            outputs.push(output);
        }
    }
    Ok(outputs)
}

/// A log line: the time in RFC 3339 UTC, the level, the target, and the message.
fn write_line(
    out: fern::FormatCallback,
    time: jiff::Timestamp,
    message: &fmt::Arguments,
    record: &Record,
) {
    out.finish(format_args!(
        "{time:.6} {} {} {message}",
        record.level(),
        record.target()
    ));
}

/// Send every log entry where the environment says, the file under `data_dir`, created with it
/// if need be. Nothing is configured at `off`.
pub fn configure(data_dir: &Path) -> Result<(), String> {
    let level = parse_level(variable(LEVEL_VARIABLE)?.as_deref())?;
    let outputs = parse_outputs(variable(OUTPUT_VARIABLE)?.as_deref())?;
    if level == LevelFilter::Off || outputs.is_empty() {
        return Ok(());
    }
    let mut dispatch = fern::Dispatch::new()
        .format(|out, message, record| write_line(out, jiff::Timestamp::now(), message, record))
        .level(level.min(LevelFilter::Warn))
        .level_for(env!("CARGO_CRATE_NAME"), level);
    for output in outputs {
        dispatch = match output {
            Output::File => {
                let path = data_dir.join(LOG_FILE);
                let file = fs::create_dir_all(data_dir)
                    .and_then(|()| fern::log_file(&path))
                    .map_err(|error: io::Error| format!("{}: {error}", path.display()))?;
                dispatch.chain(file)
            }
            Output::Stdout => dispatch.chain(io::stdout()),
            Output::Stderr => dispatch.chain(io::stderr()),
        };
    }
    dispatch.apply().map_err(|error| error.to_string())
}

/// Wrap the panic hook installed so far, ratatui's once the terminal is initialized: a panic on
/// the calling thread, the main one, runs it as before; a panic on any other thread leaves the
/// terminal alone and is logged instead, see [`on_panic`].
pub fn install_panic_hook() {
    let main = thread::current().id();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| on_panic(info, main, &*previous)));
}

/// Run `previous` for a panic on the `main` thread; log any other at `error` with its thread's
/// name, location, and message, writing nothing to the terminal.
fn on_panic(info: &PanicHookInfo, main: ThreadId, previous: &dyn Fn(&PanicHookInfo)) {
    let thread = thread::current();
    if thread.id() == main {
        previous(info);
        return;
    }
    let name = thread.name().unwrap_or("<unnamed>");
    let location = info
        .location()
        .map_or_else(|| "an unknown location".to_owned(), ToString::to_string);
    let message = info.payload_as_str().unwrap_or("Box<dyn Any>");
    log::error!("Thread {name} panicked at {location}: {message}");
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Once};

    use log::{Log, Metadata};

    use super::*;

    /// Every entry logged in this test binary, as `<LEVEL> <message>`.
    static ENTRIES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Capture;

    impl Log for Capture {
        fn enabled(&self, _: &Metadata) -> bool {
            true
        }

        fn log(&self, record: &Record) {
            let entry = format!("{} {}", record.level(), record.args());
            ENTRIES.lock().unwrap().push(entry);
        }

        fn flush(&self) {}
    }

    fn capture_logs() {
        static CAPTURE: Once = Once::new();
        CAPTURE.call_once(|| {
            log::set_logger(&Capture).unwrap();
            log::set_max_level(LevelFilter::Trace);
        });
    }

    /// Panic with `message` on a thread named `name`, under a hook that runs [`on_panic`] for it
    /// with a previous hook recording that it ran, the main thread being the panicking one when
    /// `main` is set, else this one; every other thread's panic goes to the hook in place.
    /// Returns whether the previous hook ran. Probes take turns, each restoring the hook it found.
    fn probe(name: &'static str, message: &'static str, main: bool) -> bool {
        static HOOK: Mutex<()> = Mutex::new(());
        let _hook = HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous_ran = Arc::new(AtomicBool::new(false));
        let original: Arc<dyn Fn(&PanicHookInfo) + Send + Sync> = Arc::from(panic::take_hook());
        let this = thread::current().id();
        panic::set_hook({
            let previous_ran = Arc::clone(&previous_ran);
            let original = Arc::clone(&original);
            Box::new(move |info| {
                if thread::current().name() == Some(name) {
                    let main = if main { thread::current().id() } else { this };
                    on_panic(info, main, &|_| previous_ran.store(true, Ordering::SeqCst));
                } else {
                    original(info);
                }
            })
        });
        let joined = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || panic!("{message}"))
            .unwrap()
            .join();
        drop(panic::take_hook());
        panic::set_hook(Box::new(move |info| original(info)));
        assert!(joined.is_err());
        previous_ran.load(Ordering::SeqCst)
    }

    fn entries_naming(text: &str) -> Vec<String> {
        let entries = ENTRIES.lock().unwrap();
        entries
            .iter()
            .filter(|e| e.contains(text))
            .cloned()
            .collect()
    }

    #[test]
    fn a_panic_off_the_main_thread_is_logged_and_leaves_the_terminal() {
        capture_logs();
        assert!(!probe(
            "probe-worker",
            "a worker panicked on purpose",
            false
        ));
        let entries = entries_naming("a worker panicked on purpose");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let prefix = format!("ERROR Thread probe-worker panicked at {}:", file!());
        assert!(entries[0].starts_with(&prefix), "{entries:?}");
        assert!(
            entries[0].ends_with(": a worker panicked on purpose"),
            "{entries:?}"
        );
    }

    #[test]
    fn a_panic_on_the_main_thread_runs_the_previous_hook_unlogged() {
        capture_logs();
        assert!(probe(
            "probe-main",
            "the main thread panicked on purpose",
            true
        ));
        assert!(entries_naming("the main thread panicked on purpose").is_empty());
    }

    #[test]
    fn the_level_defaults_to_info_and_takes_each_name() {
        assert_eq!(parse_level(None), Ok(LevelFilter::Info));
        for (name, level) in [
            ("off", LevelFilter::Off),
            ("error", LevelFilter::Error),
            ("warn", LevelFilter::Warn),
            ("info", LevelFilter::Info),
            ("DEBUG", LevelFilter::Debug),
            (" trace ", LevelFilter::Trace),
        ] {
            assert_eq!(parse_level(Some(name)), Ok(level));
        }
        assert!(parse_level(Some("loud")).is_err());
    }

    #[test]
    fn the_outputs_default_to_the_file_and_take_a_list() {
        assert_eq!(parse_outputs(None), Ok(vec![Output::File]));
        assert_eq!(
            parse_outputs(Some("stderr, FILE,,stderr")),
            Ok(vec![Output::Stderr, Output::File])
        );
        assert_eq!(parse_outputs(Some("stdout")), Ok(vec![Output::Stdout]));
        assert!(parse_outputs(Some("file,syslog")).is_err());
    }

    #[test]
    fn a_line_is_the_utc_time_the_level_the_target_and_the_message() {
        let time: jiff::Timestamp = "2026-09-27T12:34:56.789Z".parse().unwrap();
        let (sender, lines) = std::sync::mpsc::channel();
        let dispatch = fern::Dispatch::new()
            .format(move |out, message, record| write_line(out, time, message, record))
            .chain(sender);
        let (_, logger) = dispatch.into_log();
        logger.log(
            &Record::builder()
                .level(log::Level::Warn)
                .target("ashyo::runtime::catalog")
                .args(format_args!("Skipped chat a."))
                .build(),
        );
        assert_eq!(
            lines.recv().unwrap(),
            "2026-09-27T12:34:56.789000Z WARN ashyo::runtime::catalog Skipped chat a.\n"
        );
    }
}
