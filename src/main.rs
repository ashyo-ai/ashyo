//! Ashyo's terminal interface: the runtime prepared from the XDG locations and its pass loop run
//! on a thread of its own, the interface on the main thread; on quit, even by a panic, the open
//! chat is closed, the terminal restored, and the runtime stopped. A panic on any other thread
//! leaves the terminal alone and is logged, see [`logging::install_panic_hook`]. Log entries go where
//! [`logging`] says, configured before the runtime is prepared.

mod logging;
mod tui;

use std::fmt::Display;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

use ashyo::report::Chain;
use ashyo::runtime::{Paths, Runtime};

/// Held by a test while it sets the process's panic hook, so no two tests set it at once.
#[cfg(test)]
static PANIC_HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Print `message` for the user, and log `entry`, the message with whatever explains it.
fn fail(message: impl Display, entry: impl Display) {
    eprintln!("ashyo: {message}");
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
    let data_dir = paths.chats_dir.parent().unwrap_or(&paths.chats_dir);
    if let Err(message) = logging::configure(data_dir) {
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
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut app = tui::App::new(Arc::clone(&runtime), events);
        app.keyboard_enhanced = enhanced;
        let result = tui::run(&mut screen, &mut app);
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
    if let Err(error) = result {
        fail(&error, Chain(&error));
        code = ExitCode::FAILURE;
    }
    if let Err(message) = shutdown {
        fail(&message, &message);
        code = ExitCode::FAILURE;
    }
    code
}
