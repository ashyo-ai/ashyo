use std::env;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::path::Path;
use std::thread::{self, ThreadId};

use log::{LevelFilter, Record};

const LEVEL_VARIABLE: &str = "ASHYO_LOG";

const OUTPUT_VARIABLE: &str = "ASHYO_LOG_OUTPUT";

pub const LOG_FILE: &str = "ashyo.log";

const CRATE: &str = env!("CARGO_CRATE_NAME");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    File,
    Stdout,
    Stderr,
}

fn variable(name: &str) -> Result<Option<String>, String> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid Unicode.")),
    }
}

fn parse_level(value: Option<&str>) -> Result<LevelFilter, String> {
    let Some(value) = value else {
        return Ok(LevelFilter::Info);
    };
    value
        .trim()
        .parse()
        .map_err(|_| format!("{LEVEL_VARIABLE} is {value:?}, not one of off, error, warn, info, debug, or trace."))
}

fn parse_outputs(value: Option<&str>) -> Result<Vec<Output>, String> {
    let Some(value) = value else {
        return Ok(vec![Output::File]);
    };
    let mut outputs = Vec::new();
    for name in value.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        let output = match name.to_ascii_lowercase().as_str() {
            "file" => Output::File,
            "stdout" => Output::Stdout,
            "stderr" => Output::Stderr,
            _ => {
                return Err(format!("{OUTPUT_VARIABLE} names {name:?}, not one of file, stdout, or stderr."));
            }
        };
        if !outputs.contains(&output) {
            outputs.push(output);
        }
    }
    Ok(outputs)
}

fn write_line(out: fern::FormatCallback, time: jiff::Timestamp, message: &fmt::Arguments, record: &Record) {
    out.finish(format_args!("{time:.6} {} {} {message}", record.level(), record.target()));
}

fn dispatch(level: LevelFilter, outputs: Vec<Output>, data_dir: &Path) -> Result<fern::Dispatch, String> {
    let mut written =
        fern::Dispatch::new().format(|out, message, record| write_line(out, jiff::Timestamp::now(), message, record));
    for output in outputs {
        written = match output {
            Output::File => {
                let path = data_dir.join(LOG_FILE);
                let file = fs::create_dir_all(data_dir)
                    .and_then(|()| fern::log_file(&path))
                    .map_err(|error: io::Error| format!("{}: {error}", path.display()))?;
                written.chain(file)
            }
            Output::Stdout => written.chain(fern::Output::call(|record| {
                let _ = writeln!(io::stdout(), "{}", record.args());
            })),
            Output::Stderr => written.chain(fern::Output::call(|record| {
                let _ = writeln!(io::stderr(), "{}", record.args());
            })),
        };
    }
    let drain = tui_logger::Drain::new();
    Ok(fern::Dispatch::new()
        .level(level.min(LevelFilter::Warn))
        .level_for(CRATE, level)
        .chain(written)
        .chain(fern::Output::call(move |record| drain.log(record))))
}

pub fn configure(data_dir: &Path) -> Result<bool, String> {
    let level = parse_level(variable(LEVEL_VARIABLE)?.as_deref())?;
    let outputs = parse_outputs(variable(OUTPUT_VARIABLE)?.as_deref())?;
    if level == LevelFilter::Off {
        return Ok(false);
    }
    tui_logger::set_env_filter_from_string(&format!("{},{CRATE}={level}", level.min(LevelFilter::Warn)));
    dispatch(level, outputs, data_dir)?.apply().map_err(|error| error.to_string())?;
    Ok(true)
}

pub fn install_panic_hook() {
    let main = thread::current().id();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| on_panic(info, main, &*previous)));
}

fn on_panic(info: &PanicHookInfo, main: ThreadId, previous: &dyn Fn(&PanicHookInfo)) {
    let thread = thread::current();
    if thread.id() == main {
        previous(info);
        return;
    }
    let name = thread.name().unwrap_or("<unnamed>");
    let location = info.location().map_or_else(|| "an unknown location".to_owned(), ToString::to_string);
    let message = info.payload_as_str().unwrap_or("Box<dyn Any>");
    log::error!("Thread {name} panicked at {location}: {message}");
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Once};

    use log::{Log, Metadata};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget;

    use super::*;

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

    fn probe(name: &'static str, message: &'static str, main: bool) -> bool {
        let _hook = crate::PANIC_HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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
        let joined = thread::Builder::new().name(name.to_owned()).spawn(move || panic!("{message}")).unwrap().join();
        drop(panic::take_hook());
        panic::set_hook(Box::new(move |info| original(info)));
        assert!(joined.is_err());
        previous_ran.load(Ordering::SeqCst)
    }

    fn entries_naming(text: &str) -> Vec<String> {
        let entries = ENTRIES.lock().unwrap();
        entries.iter().filter(|e| e.contains(text)).cloned().collect()
    }

    #[test]
    fn a_worker_panic_is_logged_and_leaves_the_terminal() {
        capture_logs();
        assert!(!probe("probe-worker", "a worker panicked on purpose", false));
        let entries = entries_naming("a worker panicked on purpose");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let prefix = format!("ERROR Thread probe-worker panicked at {}:", file!());
        assert!(entries[0].starts_with(&prefix), "{entries:?}");
        assert!(entries[0].ends_with(": a worker panicked on purpose"), "{entries:?}");
    }

    #[test]
    fn a_main_thread_panic_runs_the_previous_hook_unlogged() {
        capture_logs();
        assert!(probe("probe-main", "the main thread panicked on purpose", true));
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
        assert_eq!(parse_outputs(Some("stderr, FILE,,stderr")), Ok(vec![Output::Stderr, Output::File]));
        assert_eq!(parse_outputs(Some("stdout")), Ok(vec![Output::Stdout]));
        assert!(parse_outputs(Some("file,syslog")).is_err());
    }

    #[test]
    fn what_the_dispatch_passes_reaches_the_session_log() {
        let (_, logger) = dispatch(LevelFilter::Info, Vec::new(), Path::new("")).unwrap().into_log();
        for (level, target, message) in [
            (log::Level::Info, "ashyo::runtime", "Kept, ours."),
            (log::Level::Debug, "ashyo::runtime", "Dropped, ours."),
            (log::Level::Info, "ureq", "Dropped, theirs."),
            (log::Level::Warn, "ureq", "Kept, theirs."),
        ] {
            logger.log(&Record::builder().level(level).target(target).args(format_args!("{message}")).build());
        }
        tui_logger::move_events();
        let area = Rect::new(0, 0, 60, 8);
        let mut buffer = Buffer::empty(area);
        let widget = tui_logger::TuiLoggerWidget::default().output_timestamp(None).output_separator(' ');
        widget.output_file(false).output_line(false).render(area, &mut buffer);
        let lines: Vec<String> = (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
            .filter(|line| line.contains(", "))
            .collect();
        assert_eq!(lines, ["INFO  ashyo::runtime Kept, ours.", "WARN  ureq Kept, theirs."]);
    }

    #[test]
    fn a_line_is_the_utc_time_level_target_and_message() {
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
        assert_eq!(lines.recv().unwrap(), "2026-09-27T12:34:56.789000Z WARN ashyo::runtime::catalog Skipped chat a.\n");
    }
}
