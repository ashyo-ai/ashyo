//! Where the binary's log entries go: the outputs `ASHYO_LOG_OUTPUT` names, comma-separated
//! among `file`, `stdout`, and `stderr`, `file` when unset, the file being `ashyo.log` in the
//! data directory, appended; at the level `ASHYO_LOG` names among `off`, `error`, `warn`, `info`,
//! `debug`, and `trace`, `info` when unset. Other crates' entries pass at `warn` at most, so no
//! dependency's debug output, which may show a request's headers, reaches a log.

use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;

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
