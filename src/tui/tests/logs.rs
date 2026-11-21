use super::*;
use ashyo::config::LogLevel;
use log::Level;

use crate::logging::tests::{logger, send};
use crate::logging::{Kept, LOG_FILE, Logging};
use crate::tui::logs::{NO_RECORDS, OFF, line};

const SHORT: u16 = 18;

fn logs() -> PathBuf {
    staging::fixtures().join("logs")
}

fn viewer(level: LogLevel, sent: &[(Level, &str)]) -> (App, Box<dyn log::Log>) {
    let (mut app, _events) = start();
    let (logging, logger) = logger(&logs().join(LOG_FILE));
    let _ = logging.apply(level);
    for &(level, message) in sent {
        send(&*logger, level, "ashyo::runtime", message);
    }
    (app.logging, app.ui.log_level) = (Some(logging), level);
    command(&mut app, "/log");
    (app, logger)
}

fn shown(app: &mut App, height: u16) -> Vec<String> {
    let rows = box_at(app, 120, height).1;
    let untimed = |row: &String| row.split_once(' ').map_or(row.clone(), |(_, rest)| rest.to_owned());
    rows[1..].iter().filter(|row| !row.is_empty()).map(untimed).collect()
}

fn visible(app: &mut App) -> usize {
    draw(app, 120, SHORT);
    usize::from(app.box_content().height) - 1
}

fn numbered(logger: &dyn log::Log, count: usize) {
    for n in 1..=count {
        send(logger, Level::Info, "ashyo::runtime", &format!("Record {n}."));
    }
}

fn record(n: usize) -> String {
    format!("INFO  ashyo::runtime Record {n}.")
}

#[test]
fn a_record_reads_as_its_12_hour_time_then_its_padded_level_source_and_message() {
    format::set_zone(jiff::tz::TimeZone::UTC);
    let kept = Kept {
        time: "2026-11-21T13:56:21Z".parse().unwrap(),
        level: Level::Info,
        target: "ashyo::runtime".to_owned(),
        message: "Opened.".to_owned(),
    };
    assert_eq!(line(&kept), "01:56:21pm INFO  ashyo::runtime Opened.");
}

#[test]
fn the_log_viewer_opens_on_the_tab_of_the_log_level() {
    let (mut app, _logger) = viewer(LogLevel::Debug, &[]);
    assert_eq!(box_title(&mut app), "Log viewer");
    assert_eq!(tab_bar(&mut app, 120, 30), (" Error   Warn   Info   Debug   Trace".to_owned(), " Debug ".to_owned()));
}

#[test]
fn shift_and_ctrl_tab_keep_the_log_viewers_tab() {
    assert_shift_and_ctrl_tab_keep_the_view(&mut viewer(LogLevel::Info, &[]).0);
}

#[test]
fn tab_steps_to_the_next_level_whose_tab_shows_it_and_every_more_severe_one() {
    let (mut app, _logger) =
        viewer(LogLevel::Debug, &[(Level::Error, "Failed."), (Level::Warn, "Slow."), (Level::Debug, "Looked.")]);
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(tab_bar(&mut app, 120, 30).1, " Warn ", "Debug steps to Trace, then wraps to Error");
    assert_eq!(shown(&mut app, 30), ["ERROR ashyo::runtime Failed.", "WARN  ashyo::runtime Slow."]);
}

#[test]
fn records_show_oldest_first_each_level_in_its_color() {
    let (mut app, logger) = viewer(LogLevel::Info, &[(Level::Info, "Opened.")]);
    send(&*logger, Level::Warn, "ureq", "A slow answer.");
    assert_eq!(shown(&mut app, 30), ["INFO  ashyo::runtime Opened.", "WARN  ureq A slow answer."]);
    let (buffer, window) = (draw(&mut app, 120, 30), app.box_content());
    let (level, info, warn) = (window.x + 11, window.y + 1, window.y + 2);
    let colors = (fg_at(&buffer, level, info), fg_at(&buffer, level, warn), fg_at(&buffer, level + 6, warn));
    assert_eq!(colors, (P.text, P.warning, P.text), "the level alone in its color");
}

#[test]
fn a_record_too_long_for_the_box_wraps_at_its_width() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    draw(&mut app, 120, 30);
    let long = "x".repeat(usize::from(app.box_content().width));
    send(&*logger, Level::Info, "ashyo::runtime", &long);
    assert_eq!(shown(&mut app, 30), ["INFO  ashyo::runtime".to_owned(), long]);
}

#[test]
fn a_tab_with_no_records_notes_that_in_the_muted_color() {
    let (mut app, _logger) = viewer(LogLevel::Error, &[]);
    let (buffer, window) = (draw(&mut app, 120, 30), app.box_content());
    let note = cells(&buffer, window.y + 1, window.x, window.right());
    assert_eq!((note.trim_end(), fg_at(&buffer, window.x, window.y + 1)), (NO_RECORDS, P.muted));
}

#[test]
fn the_viewer_opens_scrolled_to_the_newest_record() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let rows = visible(&mut app);
    numbered(&*logger, rows + 1);
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/log");
    assert_eq!(shown(&mut app, SHORT), (2..=rows + 1).map(record).collect::<Vec<_>>());
}

#[test]
fn records_made_while_the_viewer_shows_the_newest_scroll_into_view() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let rows = visible(&mut app);
    numbered(&*logger, rows + 1);
    draw(&mut app, 120, SHORT);
    send(&*logger, Level::Info, "ashyo::runtime", "Record 0.");
    assert_eq!(shown(&mut app, SHORT).last(), Some(&record(0)));
}

#[test]
fn a_viewer_showing_the_newest_record_still_shows_it_when_its_box_shrinks() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let rows = visible(&mut app);
    numbered(&*logger, rows + 2);
    draw(&mut app, 120, SHORT + 2);
    assert_eq!(shown(&mut app, SHORT).last(), Some(&record(rows + 2)));
}

#[test]
fn scrolled_back_the_viewer_stays_where_it_is_as_records_arrive() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let rows = visible(&mut app);
    numbered(&*logger, rows + 1);
    draw(&mut app, 120, SHORT);
    press(&mut app, &[KeyCode::Up]);
    send(&*logger, Level::Info, "ashyo::runtime", "Record 0.");
    assert_eq!(shown(&mut app, SHORT), (1..=rows).map(record).collect::<Vec<_>>());
}

#[test]
fn a_wheel_turn_scrolls_the_records_by_rows() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let rows = visible(&mut app);
    numbered(&*logger, rows + WHEEL_STEP as usize);
    draw(&mut app, 120, SHORT);
    let window = app.box_content();
    mouse(&mut app, MouseEventKind::ScrollUp, window.x, window.y + 1);
    assert_eq!(shown(&mut app, SHORT), (1..=rows).map(record).collect::<Vec<_>>());
}

#[test]
fn a_wheel_turn_in_the_frame_records_arrive_scrolls_back_from_the_newest() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    let (rows, step) = (visible(&mut app), WHEEL_STEP as usize);
    numbered(&*logger, rows + step);
    draw(&mut app, 120, SHORT);
    let window = app.box_content();
    for n in rows + step + 1..=rows + 2 * step {
        send(&*logger, Level::Info, "ashyo::runtime", &format!("Record {n}."));
    }
    mouse(&mut app, MouseEventKind::ScrollUp, window.x, window.y + 1);
    assert_eq!(shown(&mut app, SHORT), (step + 1..=rows + step).map(record).collect::<Vec<_>>());
}

#[test]
fn ctrl_a_selects_every_record_of_the_tab() {
    let (mut app, _logger) = viewer(LogLevel::Info, &[(Level::Warn, "Slow."), (Level::Info, "Opened.")]);
    draw(&mut app, 120, 30);
    ctrl(&mut app, 'a');
    let selected = app.selected_text().unwrap_or_default().lines().map(|line| line.split_once(' ').unwrap().1);
    assert_eq!(selected.collect::<Vec<_>>(), ["WARN  ashyo::runtime Slow.", "INFO  ashyo::runtime Opened."]);
}

#[test]
fn a_click_on_a_log_viewer_tab_switches_to_it() {
    let (mut app, _logger) = viewer(LogLevel::Trace, &[(Level::Info, "Opened."), (Level::Trace, "Traced.")]);
    let buffer = draw(&mut app, 120, 30);
    let window = app.box_content();
    click(&mut app, window.x + column_of(&cells(&buffer, window.y, window.x, window.right()), "Info"), window.y);
    assert_eq!(shown(&mut app, 30), ["INFO  ashyo::runtime Opened."]);
}

#[test]
fn the_log_level_row_applies_at_once() {
    let (mut app, _events) = start();
    let blocked = logs().join(LOG_FILE);
    app.logging = Some(Logging::new(&blocked));
    app.perform(Action::Set(Target::Ui("log_level"), json!("off")));
    command(&mut app, "/log");
    assert_eq!(box_at(&mut app, 120, 30).1[0], OFF, "only the note, with no tabs");
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::Set(Target::Ui("log_level"), json!("info")));
    let refused = format!("{}: ", blocked.join(LOG_FILE).display());
    assert!(failure(&mut app).is_some_and(|text| text.starts_with(&refused)), "turning logging on opens the file");
    assert_eq!(app.ui.log_level, LogLevel::Info, "the level stays set");
}

#[test]
fn a_click_or_a_wheel_turn_outside_an_open_box_does_nothing() {
    let (mut app, logger) = viewer(LogLevel::Info, &[]);
    draw(&mut app, 240, 30);
    let window = app.box_content();
    numbered(&*logger, usize::from(window.height));
    let selected = drag_select(&mut app, (window.x, window.y + 2), (window.x + 6, window.y + 2));
    click(&mut app, 1, window.y + 2);
    assert_eq!(app.selected_text(), Some(selected.as_str()), "a click on a side panel beside the box does nothing");
    let status = app.layout.status_top();
    click(&mut app, 120, status);
    assert_eq!(app.selected_text(), Some(selected.as_str()), "nor does one in the center below the box");
    let shown = box_at(&mut app, 240, 30).1;
    mouse(&mut app, MouseEventKind::ScrollUp, window.x - 3, window.y + 2);
    assert_eq!(box_at(&mut app, 240, 30).1, shown, "nor does a wheel turn on the panel in the column beside it");
    click(&mut app, window.x + 2, window.y);
    assert_eq!(tab_bar(&mut app, 240, 30).1, " Error ", "a click on the box over the panel reaches it");
}
