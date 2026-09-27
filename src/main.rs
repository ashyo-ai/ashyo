//! Ashyo's terminal interface: the runtime prepared from the XDG locations and its pass loop run
//! on a thread of its own, the interface on the main thread; on quit, even by a panic, the open
//! chat is closed, the terminal restored, and the runtime stopped.

mod tui;

use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

use ashyo::runtime::{Paths, Runtime};

fn main() -> ExitCode {
    let runtime = match Paths::from_env().and_then(Runtime::prepare) {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            eprintln!("ashyo: {error}");
            return ExitCode::FAILURE;
        }
    };
    let events = runtime.stream_events();
    let pass_loop = {
        let runtime = Arc::clone(&runtime);
        thread::spawn(move || runtime.run())
    };
    let mut terminal = ratatui::init();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut app = tui::App::new(Arc::clone(&runtime), events);
        let result = tui::run(&mut terminal, &mut app);
        (result, app.shutdown())
    }));
    ratatui::restore();
    runtime.stop();
    let _ = pass_loop.join();
    let (result, shutdown) = match result {
        Ok(outcome) => outcome,
        Err(panic) => panic::resume_unwind(panic),
    };
    let mut code = ExitCode::SUCCESS;
    if let Err(error) = result {
        eprintln!("ashyo: {error}");
        code = ExitCode::FAILURE;
    }
    if let Err(message) = shutdown {
        eprintln!("ashyo: {message}");
        code = ExitCode::FAILURE;
    }
    code
}
