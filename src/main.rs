mod logging;
mod tui;

use std::fmt::Display;
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use ashyo::report::Chain;
use ashyo::runtime::{Paths, Runtime};

#[cfg(test)]
static PANIC_HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fail(message: impl Display, entry: impl Display) {
    let _ = writeln!(io::stderr(), "ashyo: {message}");
    log::error!("{entry}");
}

fn main() -> ExitCode {
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("ashyo: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(message) = logging::configure(paths.data_dir()) {
        eprintln!("ashyo: {message}");
        return ExitCode::FAILURE;
    }
    let runtime = match Runtime::prepare(paths) {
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
