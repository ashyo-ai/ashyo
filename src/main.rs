mod disk;
mod logging;
mod network;
mod tui;

use std::env;
use std::fmt::Display;
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;

use ashyo::config::LogLevel;
use ashyo::report::Chain;
use ashyo::runtime::Runtime;

#[cfg(test)]
static PANIC_HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fail(message: impl Display, entry: impl Display) {
    let _ = writeln!(io::stderr(), "ashyo: {message}");
    log::error!("{entry}");
}

fn main() -> ExitCode {
    let mut version = false;
    for arg in env::args_os().skip(1) {
        if arg != "--version" {
            let _ = writeln!(io::stderr(), "ashyo: unknown option {}", arg.display());
            return ExitCode::from(2);
        }
        version = true;
    }
    if version {
        let _ = writeln!(io::stdout(), "{}", env!("ASHYO_VERSION"));
        return ExitCode::SUCCESS;
    }
    let disk = match disk::Disk::from_env() {
        Ok(disk) => disk,
        Err(error) => {
            let _ = writeln!(io::stderr(), "ashyo: {error}");
            return ExitCode::FAILURE;
        }
    };
    let data = disk.data().to_owned();
    let logging = logging::Logging::install(&data);
    let runtime = match Runtime::prepare(Arc::new(disk), Arc::new(network::Sockets::new())) {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            fail(&error, Chain(&error));
            let _ = logging.apply(LogLevel::Info);
            return ExitCode::FAILURE;
        }
    };
    if let Err(message) = logging.apply(runtime.config().ui.log_level) {
        let _ = writeln!(io::stderr(), "ashyo: {message}");
        return ExitCode::FAILURE;
    }
    let (sender, events) = mpsc::channel();
    runtime.stream_to(sender.clone());
    logging.wake_screen(sender.clone());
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
    let termination = tui::terminal::catch_termination(sender.clone());
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        tui::terminal::read_into(sender.clone(), enhanced);
        let mut app = tui::App::new(Arc::clone(&runtime), (sender, events), data);
        app.logging = Some(logging);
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
    pub(crate) mod http;
    pub(crate) mod json;
    #[path = "log.rs"]
    pub(crate) mod logs;
    pub(crate) mod memory;
    pub(crate) mod scratch;
    pub(crate) mod staging;
    pub(crate) mod transcript;
}
