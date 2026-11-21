use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, ThreadId};

use ashyo::config::LogLevel;
use ashyo::runtime::StreamEvent;
use log::{Level, LevelFilter, Record};

pub const LOG_FILE: &str = "ashyo.log";

const CRATE: &str = env!("CARGO_CRATE_NAME");

const KEPT: usize = 10_000;

pub struct Kept {
    pub time: jiff::Timestamp,
    pub level: Level,
    pub target: String,
    pub message: String,
}

enum Sink {
    Holding,
    Open(File),
    Shut,
}

struct State {
    level: LevelFilter,
    sink: Sink,
    kept: VecDeque<Kept>,
    left: u64,
    screen: Option<(ThreadId, Sender<StreamEvent>)>,
}

#[derive(Clone)]
pub struct Logging {
    state: Arc<Mutex<State>>,
    data_dir: PathBuf,
}

pub fn filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Off => LevelFilter::Off,
        LogLevel::Error => LevelFilter::Error,
        LogLevel::Warn => LevelFilter::Warn,
        LogLevel::Info => LevelFilter::Info,
        LogLevel::Debug => LevelFilter::Debug,
        LogLevel::Trace => LevelFilter::Trace,
    }
}

fn line(kept: &Kept) -> String {
    format!("{:.6} {} {} {}\n", kept.time, kept.level, kept.target, kept.message)
}

fn deliver(file: &mut File, kept: &Kept) {
    let _ = file.write_all(line(kept).as_bytes());
}

impl Logging {
    pub fn new(data_dir: &Path) -> Logging {
        let state =
            State { level: LevelFilter::Trace, sink: Sink::Holding, kept: VecDeque::new(), left: 0, screen: None };
        Logging { state: Arc::new(Mutex::new(state)), data_dir: data_dir.to_owned() }
    }

    pub fn install(data_dir: &Path) -> Logging {
        let logging = Logging::new(data_dir);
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
        let kept = Kept {
            time: jiff::Timestamp::now(),
            level: record.level(),
            target: record.target().to_owned(),
            message: record.args().to_string(),
        };
        if let Sink::Open(file) = &mut state.sink {
            deliver(file, &kept);
        }
        state.kept.push_back(kept);
        if state.kept.len() > KEPT {
            state.kept.pop_front();
            state.left += 1;
        }
        if let Some((screen, wake)) = &state.screen
            && *screen != thread::current().id()
        {
            let _ = wake.send(StreamEvent::Wake);
        }
    }

    pub fn wake_screen(&self, wake: Sender<StreamEvent>) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).screen = Some((thread::current().id(), wake));
    }

    pub fn since(&self, next: &mut u64, mut take: impl FnMut(u64, &Kept)) -> u64 {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(state.sink, Sink::Holding) {
            let from = (*next).max(state.left);
            for (at, kept) in (from..).zip(state.kept.range((from - state.left) as usize..)) {
                take(at, kept);
            }
            *next = state.left + state.kept.len() as u64;
        }
        state.left
    }

    pub fn apply(&self, level: LogLevel) -> Result<(), String> {
        let level = filter(level);
        log::set_max_level(level);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.level = level;
        let holding = matches!(state.sink, Sink::Holding);
        if holding {
            state.kept.retain(|kept| kept.level <= level);
        }
        if level != LevelFilter::Off && matches!(state.sink, Sink::Open(_)) {
            return Ok(());
        }
        state.sink = Sink::Shut;
        if level == LevelFilter::Off {
            return Ok(());
        }
        let path = self.data_dir.join(LOG_FILE);
        let mut file = fs::create_dir_all(&self.data_dir)
            .and_then(|()| fern::log_file(&path))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if holding {
            for kept in &state.kept {
                deliver(&mut file, kept);
            }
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
pub(crate) mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::support::logs;
    use crate::support::staging::fixtures;

    fn probe(message: &'static str, worker: bool) -> bool {
        let _hook = crate::PANIC_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let previous_ran = Arc::new(AtomicBool::new(false));
        let original: Arc<dyn Fn(&PanicHookInfo) + Send + Sync> = Arc::from(panic::take_hook());
        let main = thread::current().id();
        panic::set_hook({
            let previous_ran = Arc::clone(&previous_ran);
            let original = Arc::clone(&original);
            Box::new(move |info| {
                if info.payload_as_str() == Some(message) {
                    on_panic(info, main, &|_| previous_ran.store(true, Ordering::SeqCst));
                } else {
                    original(info);
                }
            })
        });
        let panicked = if worker {
            let spawned = thread::Builder::new().name("probe-worker".to_owned()).spawn(move || panic!("{message}"));
            spawned.unwrap().join().is_err()
        } else {
            panic::catch_unwind(|| panic!("{message}")).is_err()
        };
        drop(panic::take_hook());
        panic::set_hook(Box::new(move |info| original(info)));
        assert!(panicked);
        previous_ran.load(Ordering::SeqCst)
    }

    fn entries_naming(mark: usize, text: &str) -> Vec<String> {
        logs::messages_since(mark).into_iter().filter(|e| e.contains(text)).collect()
    }

    #[test]
    fn a_worker_panic_is_logged_and_leaves_the_terminal() {
        let mark = logs::mark();
        assert!(!probe("a worker panicked on purpose", true));
        let entries = entries_naming(mark, "a worker panicked on purpose");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let prefix = format!("ERROR Thread probe-worker panicked at {}:", file!());
        assert!(entries[0].starts_with(&prefix), "{entries:?}");
        assert!(entries[0].ends_with(": a worker panicked on purpose"), "{entries:?}");
    }

    #[test]
    fn a_main_thread_panic_runs_the_previous_hook_unlogged() {
        let mark = logs::mark();
        assert!(probe("the main thread panicked on purpose", false));
        assert!(entries_naming(mark, "the main thread panicked on purpose").is_empty());
    }

    pub(crate) fn logger(data_dir: &Path) -> (Logging, Box<dyn log::Log>) {
        let logging = Logging::new(data_dir);
        let (_, logger) = logging.dispatch().into_log();
        (logging, logger)
    }

    pub(crate) fn send(logger: &dyn log::Log, level: Level, target: &str, message: &str) {
        logger.log(&Record::builder().level(level).target(target).args(format_args!("{message}")).build());
    }

    pub(crate) fn session(logging: &Logging) -> Vec<String> {
        let mut lines = Vec::new();
        logging.since(&mut 0, |_, kept| lines.push(format!("{:<5} {} {}", kept.level, kept.target, kept.message)));
        lines
    }

    #[test]
    fn off_drops_what_was_held() {
        let data_dir = fixtures().join("absent");
        let (logging, logger) = logger(&data_dir);
        send(&*logger, Level::Error, "ashyo::runtime", "Held.");
        logging.apply(LogLevel::Off).unwrap();
        assert_eq!(log::max_level(), LevelFilter::Off, "the macros skip every record");
        assert!(!data_dir.join(LOG_FILE).exists() && session(&logging).is_empty());
    }

    #[test]
    fn an_unopenable_file_is_reported_and_the_session_still_records() {
        let data_dir = fixtures().join("logs").join(LOG_FILE);
        let (logging, logger) = logger(&data_dir);
        let error = logging.apply(LogLevel::Info).unwrap_err();
        assert!(error.starts_with(&format!("{}: ", data_dir.join(LOG_FILE).display())), "{error}");
        send(&*logger, Level::Info, "ashyo::tui", "Still recorded.");
        assert_eq!(session(&logging), ["INFO  ashyo::tui Still recorded."]);
    }

    #[test]
    fn a_record_made_off_the_screens_thread_wakes_it_and_one_made_on_it_does_not() {
        let ((logging, logger), (wake, woken)) = (logger(&fixtures().join("absent")), std::sync::mpsc::channel());
        logging.wake_screen(wake);
        send(&*logger, Level::Info, "ashyo", "On it.");
        let runtime = crate::support::scratch::runtime();
        runtime.start_request("record", move |_| {
            send(&*logger, Level::Info, "ashyo", "Off it.");
            Ok(ashyo::runtime::Answer::ConnectionTested)
        });
        runtime.wait_idle();
        assert_eq!(woken.try_iter().count(), 1);
    }

    #[test]
    fn a_line_is_the_utc_time_level_target_and_message() {
        let kept = Kept {
            time: "2026-09-27T12:34:56.789Z".parse().unwrap(),
            level: Level::Warn,
            target: "ashyo::runtime::catalog".to_owned(),
            message: "Skipped chat a.".to_owned(),
        };
        assert_eq!(line(&kept), "2026-09-27T12:34:56.789000Z WARN ashyo::runtime::catalog Skipped chat a.\n");
    }
}
