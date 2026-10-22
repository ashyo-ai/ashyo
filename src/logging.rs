use std::fs::{self, File};
use std::io::Write;
use std::mem;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, ThreadId};

use ashyo::config::LogLevel;
use log::{Level, LevelFilter, Record};

pub const LOG_FILE: &str = "ashyo.log";

const CRATE: &str = env!("CARGO_CRATE_NAME");

struct Held {
    time: jiff::Timestamp,
    level: Level,
    target: String,
    message: String,
}

enum Sink {
    Holding(Vec<Held>),
    Open(File),
    Shut,
}

struct State {
    level: LevelFilter,
    sink: Sink,
}

#[derive(Clone)]
pub struct Logging {
    state: Arc<Mutex<State>>,
    data_dir: PathBuf,
}

fn filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Off => LevelFilter::Off,
        LogLevel::Error => LevelFilter::Error,
        LogLevel::Warn => LevelFilter::Warn,
        LogLevel::Info => LevelFilter::Info,
        LogLevel::Debug => LevelFilter::Debug,
        LogLevel::Trace => LevelFilter::Trace,
    }
}

fn line(time: jiff::Timestamp, record: &Record) -> String {
    format!("{time:.6} {} {} {}\n", record.level(), record.target(), record.args())
}

fn deliver(file: Option<&mut File>, time: jiff::Timestamp, record: &Record) {
    if let Some(file) = file {
        let _ = file.write_all(line(time, record).as_bytes());
    }
    tui_logger::Drain::new().log(record);
}

impl Logging {
    pub fn new(data_dir: &Path) -> Logging {
        let state = State { level: LevelFilter::Trace, sink: Sink::Holding(Vec::new()) };
        Logging { state: Arc::new(Mutex::new(state)), data_dir: data_dir.to_owned() }
    }

    pub fn install(data_dir: &Path) -> Logging {
        let logging = Logging::new(data_dir);
        tui_logger::set_default_level(LevelFilter::Trace);
        logging.dispatch().apply().expect("Ashyo installs its logger once");
        logging
    }

    fn dispatch(&self) -> fern::Dispatch {
        let logging = self.clone();
        fern::Dispatch::new()
            .level(LevelFilter::Warn)
            .level_for(CRATE, LevelFilter::Trace)
            .chain(fern::Output::call(move |record| logging.record(record)))
    }

    fn record(&self, record: &Record) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if record.level() > state.level {
            return;
        }
        let time = jiff::Timestamp::now();
        match &mut state.sink {
            Sink::Holding(held) => held.push(Held {
                time,
                level: record.level(),
                target: record.target().to_owned(),
                message: record.args().to_string(),
            }),
            Sink::Open(file) => deliver(Some(file), time, record),
            Sink::Shut => deliver(None, time, record),
        }
    }

    pub fn apply(&self, level: LogLevel) -> Result<(), String> {
        let level = filter(level);
        log::set_max_level(level);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.level = level;
        if level == LevelFilter::Off {
            state.sink = Sink::Shut;
            return Ok(());
        }
        let held = match mem::replace(&mut state.sink, Sink::Shut) {
            Sink::Open(file) => {
                state.sink = Sink::Open(file);
                return Ok(());
            }
            Sink::Holding(held) => held,
            Sink::Shut => Vec::new(),
        };
        let path = self.data_dir.join(LOG_FILE);
        let mut file = fs::create_dir_all(&self.data_dir)
            .and_then(|()| fern::log_file(&path))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        for held in held.into_iter().filter(|held| held.level <= level) {
            let message = format_args!("{}", held.message);
            let record = Record::builder().level(held.level).target(&held.target).args(message).build();
            deliver(Some(&mut file), held.time, &record);
        }
        state.sink = Sink::Open(file);
        Ok(())
    }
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

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget;

    use super::*;
    use crate::support::{logs, scratch};

    fn probe(name: &'static str, message: &'static str, main: bool) -> bool {
        let _hook = crate::PANIC_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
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

    fn entries_naming(mark: u64, text: &str) -> Vec<String> {
        logs::messages_since(mark).into_iter().filter(|e| e.contains(text)).collect()
    }

    #[test]
    fn a_worker_panic_is_logged_and_leaves_the_terminal() {
        let mark = logs::mark();
        assert!(!probe("probe-worker", "a worker panicked on purpose", false));
        let entries = entries_naming(mark, "a worker panicked on purpose");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let prefix = format!("ERROR Thread probe-worker panicked at {}:", file!());
        assert!(entries[0].starts_with(&prefix), "{entries:?}");
        assert!(entries[0].ends_with(": a worker panicked on purpose"), "{entries:?}");
    }

    #[test]
    fn a_main_thread_panic_runs_the_previous_hook_unlogged() {
        let mark = logs::mark();
        assert!(probe("probe-main", "the main thread panicked on purpose", true));
        assert!(entries_naming(mark, "the main thread panicked on purpose").is_empty());
    }

    fn logger(data_dir: &Path) -> (Logging, Box<dyn log::Log>) {
        let logging = Logging::new(data_dir);
        let (_, logger) = logging.dispatch().into_log();
        (logging, logger)
    }

    fn send(logger: &dyn log::Log, level: Level, target: &str, message: &str) {
        logger.log(&Record::builder().level(level).target(target).args(format_args!("{message}")).build());
    }

    fn written(data_dir: &Path) -> Vec<String> {
        let text = fs::read_to_string(data_dir.join(LOG_FILE)).unwrap();
        text.lines().map(|line| line.split_once(' ').unwrap().1.to_owned()).collect()
    }

    fn session() -> Vec<String> {
        tui_logger::move_events();
        let area = Rect::new(0, 0, 60, 8);
        let mut buffer = Buffer::empty(area);
        let widget = tui_logger::TuiLoggerWidget::default().output_timestamp(None).output_separator(' ');
        widget.output_file(false).output_line(false).render(area, &mut buffer);
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    }

    #[test]
    fn what_is_held_until_the_level_is_known_is_written_through_it() {
        let data_dir = scratch::made("held");
        let (logging, logger) = logger(&data_dir);
        for (level, target, message) in [
            (Level::Info, "ashyo::runtime", "Kept, ours."),
            (Level::Debug, "ashyo::runtime", "Dropped, ours."),
            (Level::Info, "ureq", "Dropped, theirs."),
            (Level::Warn, "ureq", "Kept, theirs."),
        ] {
            send(&*logger, level, target, message);
        }
        assert!(!data_dir.join(LOG_FILE).exists() && session().is_empty(), "held");
        logging.apply(LogLevel::Info).unwrap();
        assert_eq!(written(&data_dir), ["INFO ashyo::runtime Kept, ours.", "WARN ureq Kept, theirs."]);
        assert_eq!(session(), ["INFO  ashyo::runtime Kept, ours.", "WARN  ureq Kept, theirs."]);
    }

    #[test]
    fn off_drops_what_was_held() {
        let data_dir = scratch::made("off");
        let (logging, logger) = logger(&data_dir);
        send(&*logger, Level::Error, "ashyo::runtime", "Held.");
        logging.apply(LogLevel::Off).unwrap();
        assert_eq!(log::max_level(), LevelFilter::Off, "the macros skip every record");
        assert!(!data_dir.join(LOG_FILE).exists() && session().is_empty());
    }

    #[test]
    fn turning_logging_on_opens_the_file_and_turning_it_off_stops_both_outputs() {
        let data_dir = scratch::made("toggled");
        let (logging, logger) = logger(&data_dir);
        logging.apply(LogLevel::Off).unwrap();
        logging.apply(LogLevel::Debug).unwrap();
        assert!(data_dir.join(LOG_FILE).exists(), "opened as logging turns on");
        send(&*logger, Level::Debug, "ashyo::tui", "On.");
        logging.apply(LogLevel::Off).unwrap();
        send(&*logger, Level::Error, "ashyo::tui", "Off.");
        logging.apply(LogLevel::Error).unwrap();
        send(&*logger, Level::Warn, "ashyo::tui", "Below the level.");
        send(&*logger, Level::Error, "ashyo::tui", "On again.");
        assert_eq!(written(&data_dir), ["DEBUG ashyo::tui On.", "ERROR ashyo::tui On again."]);
        assert_eq!(session(), ["DEBUG ashyo::tui On.", "ERROR ashyo::tui On again."]);
    }

    #[test]
    fn an_unopenable_file_is_reported_and_the_session_still_records() {
        let data_dir = scratch::made("blocked").join("data");
        fs::write(&data_dir, "").unwrap();
        let (logging, logger) = logger(&data_dir);
        let error = logging.apply(LogLevel::Info).unwrap_err();
        assert!(error.starts_with(&format!("{}: ", data_dir.join(LOG_FILE).display())), "{error}");
        send(&*logger, Level::Info, "ashyo::tui", "Still recorded.");
        assert_eq!(session(), ["INFO  ashyo::tui Still recorded."]);
    }

    #[test]
    fn a_line_is_the_utc_time_level_target_and_message() {
        let time: jiff::Timestamp = "2026-09-27T12:34:56.789Z".parse().unwrap();
        let record = Record::builder()
            .level(Level::Warn)
            .target("ashyo::runtime::catalog")
            .args(format_args!("Skipped chat a."))
            .build();
        assert_eq!(line(time, &record), "2026-09-27T12:34:56.789000Z WARN ashyo::runtime::catalog Skipped chat a.\n");
    }
}
