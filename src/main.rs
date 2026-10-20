mod logging;
mod network;
mod tui;

use std::env;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use ashyo::report::Chain;
use ashyo::runtime::{self, Paths, Runtime};

#[cfg(test)]
static PANIC_HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fail(message: impl Display, entry: impl Display) {
    let _ = writeln!(io::stderr(), "ashyo: {message}");
    log::error!("{entry}");
}

const VERSION: &str = env!("ASHYO_VERSION");

enum Flag {
    Help,
    Version,
}

fn flag(args: impl Iterator<Item = OsString>) -> Result<Option<Flag>, OsString> {
    let mut first = None;
    for arg in args {
        let flag = match arg.to_str() {
            Some("--help") => Flag::Help,
            Some("--version") => Flag::Version,
            _ => return Err(arg),
        };
        first.get_or_insert(flag);
    }
    Ok(first)
}

fn help(paths: runtime::Result<Paths>) -> String {
    let files = match paths {
        Ok(paths) => format!(
            "  Config file     {}\n  Data directory  {}/",
            paths.config_file.display(),
            paths.data_dir().display()
        ),
        Err(error) => format!("  Unresolved: {error}"),
    };
    format!(
        "Usage: ashyo [--help | --version]

Options:
  --help     Print this help and exit.
  --version  Print the version and exit.

Files:
{files}

Environment:
  ASHYO_LOG         The log level: off, error, warn, info, debug or trace. Default: info.
  ASHYO_LOG_OUTPUT  Where the log goes: a comma-separated list of file, stdout and stderr.
                    Default: file, which is ashyo.log in the data directory.
"
    )
}

fn main() -> ExitCode {
    match flag(env::args_os().skip(1)) {
        Ok(None) => {}
        Ok(Some(flag)) => {
            let text = match flag {
                Flag::Help => help(Paths::from_env()),
                Flag::Version => format!("{VERSION}\n"),
            };
            let _ = io::stdout().write_all(text.as_bytes());
            return ExitCode::SUCCESS;
        }
        Err(arg) => {
            let _ = writeln!(io::stderr(), "ashyo: unknown option {}; try --help", arg.display());
            return ExitCode::from(2);
        }
    }
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("ashyo: {error}");
            return ExitCode::FAILURE;
        }
    };
    let logging = match logging::configure(paths.data_dir()) {
        Ok(logging) => logging,
        Err(message) => {
            eprintln!("ashyo: {message}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match Runtime::prepare(paths, Arc::new(network::Sockets::new())) {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            fail(&error, Chain(&error));
            return ExitCode::FAILURE;
        }
    };
    let events = runtime.stream_events();
    let pass_loop = {
        let runtime = Arc::clone(&runtime);
        thread::Builder::new()
            .name("pass-loop".to_owned())
            .spawn(move || runtime.run())
            .expect("failed to spawn the pass loop thread")
    };
    let (mut screen, enhanced) = match tui::terminal::init() {
        Ok(taken) => taken,
        Err(error) => {
            runtime.stop();
            let _ = pass_loop.join();
            fail(&error, &error);
            return ExitCode::FAILURE;
        }
    };
    logging::install_panic_hook();
    let termination = tui::terminal::catch_termination();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut app = tui::App::new(Arc::clone(&runtime), events);
        app.logging = logging;
        let result = tui::run(&mut screen, &mut app, &termination);
        (result, app.shutdown())
    }));
    tui::terminal::restore(enhanced);
    runtime.stop();
    let _ = pass_loop.join();
    let (result, shutdown) = match result {
        Ok(outcome) => outcome,
        Err(panic) => panic::resume_unwind(panic),
    };
    let mut code = ExitCode::SUCCESS;
    if let Err(error) = result
        && !termination.load(Ordering::SeqCst)
    {
        fail(&error, Chain(&error));
        code = ExitCode::FAILURE;
    }
    if let Err(message) = shutdown {
        fail(&message, &message);
        code = ExitCode::FAILURE;
    }
    code
}

#[cfg(test)]
#[path = "../tests/support"]
mod support {
    #[path = "codex.rs"]
    pub(crate) mod codex_support;
    pub(crate) mod http;
    pub(crate) mod json;
    #[path = "log.rs"]
    pub(crate) mod logs;
    pub(crate) mod port;
    pub(crate) mod scratch;
    pub(crate) mod staging;
    pub(crate) mod transcript;
}
