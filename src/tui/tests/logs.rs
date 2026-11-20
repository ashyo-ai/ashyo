use super::*;
use ashyo::config::LogLevel;

use crate::logging::{LOG_FILE, Logging};
use crate::tui::board::LOADING;
use crate::tui::logs::{OFF, SESSION_KEYS, tail};

fn record(level: log::Level, target: &str, message: &str) {
    tui_logger::Drain::new()
        .log(&log::Record::builder().level(level).target(target).args(format_args!("{message}")).build());
}

fn highlighted_target(buffer: &Buffer, target: &str) -> bool {
    let listed = format!(":{target}");
    let y = row_of(buffer, &listed);
    buffer[(column_of(&row(buffer, y), &listed) + 1, y)].bg == P.selected_bg
}

fn session_log() -> App {
    let (mut app, _events) = start();
    record(log::Level::Info, "ashyo::runtime", "Opened.");
    let at = app.started.1;
    app.clock = Box::new(move || (record(log::Level::Warn, "ureq", "A slow answer."), at).1);
    app.tick();
    command(&mut app, "/log");
    app
}

#[test]
fn the_log_viewer_opens_on_this_sessions_tab() {
    let mut app = session_log();
    assert_eq!(box_title(&mut app), "Log viewer");
    assert_eq!(tab_bar(&mut app, 120, 30), (" This session   Log file".to_owned(), " This session ".to_owned()));
}

#[test]
fn shift_and_ctrl_tab_keep_the_log_viewers_tab() {
    assert_shift_and_ctrl_tab_keep_the_view(&mut session_log());
}

#[test]
fn this_sessions_records_show_oldest_first_in_the_themes_colours_one_made_in_the_tick_drawn_after_it() {
    let mut app = session_log();
    let buffer = draw(&mut app, 120, 30);
    let (info, warn) = (row_of(&buffer, "INFO  ashyo::runtime Opened."), row_of(&buffer, "WARN  ureq A slow answer."));
    assert_eq!(warn, info + 1, "time, level, target and message");
    let warning = column_of(&row(&buffer, warn), "WARN");
    assert_eq!((fg_at(&buffer, warning, info), fg_at(&buffer, warning, warn)), (P.text, P.warning));
}

#[test]
fn this_sessions_records_show_beside_their_targets_the_first_highlighted() {
    let mut app = session_log();
    let buffer = draw(&mut app, 120, 30);
    assert!(row(&buffer, row_of(&buffer, "╭Targets")).contains("╭Records"));
    assert!(highlighted_target(&buffer, "ashyo::runtime") && !highlighted_target(&buffer, "ureq"));
}

#[test]
fn this_sessions_footer_notes_the_crates_keys_between_a_blank_row_and_esc() {
    let mut app = session_log();
    let keys = footer_rows(&mut app);
    assert_eq!((keys[0].as_str(), keys.last().unwrap().as_str()), ("", "esc: close"));
    assert_eq!(keys[1..keys.len() - 1].join(" "), SESSION_KEYS);
}

#[test]
fn the_wheel_moves_no_target_and_down_picks_the_next() {
    let mut app = session_log();
    draw(&mut app, 120, 30);
    let window = app.box_content().0;
    mouse(&mut app, MouseEventKind::ScrollDown, window.x, window.y);
    assert!(highlighted_target(&draw(&mut app, 120, 30), "ashyo::runtime"));
    press(&mut app, &[KeyCode::Down]);
    assert!(highlighted_target(&draw(&mut app, 120, 30), "ureq"));
}

#[test]
fn esc_leaves_scrollback_before_it_closes_and_each_opening_leaves_it() {
    let mut app = session_log();
    press(&mut app, &[KeyCode::Char('h'), KeyCode::PageUp]);
    assert_eq!(footer(&mut app), "esc: leave scrollback");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!((footer(&mut app), app.boxes.len()), ("esc: close".to_owned(), 1));
    press(&mut app, &[KeyCode::PageUp, KeyCode::Tab, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "esc closes the box from the log file");
    settle(&mut app);
    command(&mut app, "/log");
    assert_eq!(footer(&mut app), "esc: close");
}

#[test]
fn a_click_on_a_log_viewer_tab_switches_to_it() {
    let mut app = session_log();
    let buffer = draw(&mut app, 120, 30);
    let window = app.box_content().0;
    let tabs = cells(&buffer, window.y, window.x, window.right());
    click(&mut app, window.x + column_of(&tabs, "Log file"), window.y);
    settle(&mut app);
    assert_eq!(tab_bar(&mut app, 120, 30).1, " Log file ");
    click(&mut app, window.x + column_of(&tabs, "This session"), window.y);
    assert_shows(&mut app, "╭Records");
}

#[test]
fn h_hides_the_targets_and_they_stay_hidden_when_the_viewer_opens_again() {
    let mut app = session_log();
    press(&mut app, &[KeyCode::Char('h')]);
    assert_hides(&mut app, "╭Targets");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/log");
    assert_hides(&mut app, "╭Targets");
}

#[test]
fn the_log_level_row_applies_at_once() {
    let (mut app, _events) = start();
    let blocked = logs().join(LOG_FILE);
    app.logging = Some(Logging::new(&blocked));
    app.perform(Action::Set(Target::Ui("log_level"), json!("off")));
    command(&mut app, "/log");
    assert_shows(&mut app, OFF);
    press(&mut app, &[KeyCode::Tab]);
    assert_shows(&mut app, OFF);
    assert!(app.pending.is_empty() && footer(&mut app) == "esc: close", "nothing read");
    press(&mut app, &[KeyCode::Esc]);
    app.perform(Action::Set(Target::Ui("log_level"), json!("info")));
    let refused = format!("{}: ", blocked.join(LOG_FILE).display());
    assert!(failure(&mut app).is_some_and(|text| text.starts_with(&refused)), "turning logging on opens the file");
    assert_eq!(app.ui.log_level, LogLevel::Info, "the level stays set");
}

fn logs() -> PathBuf {
    staging::fixtures().join("logs")
}

fn log_file_tab() -> (App, mpsc::Sender<StreamEvent>) {
    let (mut app, events) = start();
    app.data = logs();
    command(&mut app, "/log");
    press(&mut app, &[KeyCode::Tab]);
    draw(&mut app, 120, 30);
    (app, events)
}

#[test]
fn a_tail_past_its_limit_keeps_the_newest_lines_and_reports_the_cut() {
    assert_eq!(tail(&logs().join("three-lines.log"), 2).unwrap(), ("Two.\nThree.".to_owned(), true));
}

#[test]
fn the_log_file_tab_reads_ashyo_log_lossily_scrolled_to_its_newest_line() {
    let (mut app, _events) = log_file_tab();
    assert_eq!(box_at(&mut app, 120, 30).1[1], LOADING);
    settle(&mut app);
    let (_, rows) = box_at(&mut app, 120, 30);
    assert_eq!(rows.last().map(String::as_str), Some("A bad \u{FFFD} byte."), "scrolled to the newest, read lossily");
    assert_eq!(footer(&mut app), "/: find, n/N: next/previous match, esc: close");
}

#[test]
fn the_log_file_tab_holds_no_search_while_it_has_no_row_to_show_it_on() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    press(&mut app, &[KeyCode::Char('/')]);
    draw(&mut app, 80, 12);
    press(&mut app, &[KeyCode::Char('/')]);
    assert!(app.search.is_none());
}

#[test]
fn the_log_file_tabs_find_line_covers_its_top_row_on_the_shadow_and_scrolls_to_the_first_match() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    press(&mut app, &[KeyCode::Home, KeyCode::Char('/')]);
    draw(&mut app, 120, 30);
    let window = app.box_content().0;
    type_text(&mut app, "30 OF");
    let drawn = draw(&mut app, 120, 30);
    let (bar, fill) = (drawn[(window.right() - 1, window.y + 1)].symbol(), drawn[(window.x + 9, window.y + 1)].bg);
    let shown = box_at(&mut app, 120, 30).1;
    let line = (format!("{}|{bar}", shown[1..3].join("|")), fill);
    assert_eq!(line, ("🔍 30 OF|Line 2 of the log.|█".to_owned(), P.shadow), "its top row on the shadow, bar kept");
    click(&mut app, window.x + 1, window.y);
    assert_eq!(box_at(&mut app, 120, 30).1, shown, "the tabs take no click meanwhile");
    press(&mut app, &[KeyCode::Enter]);
    let buffer = draw(&mut app, 120, 30);
    let at = column_of(&row(&buffer, window.y + 1), "30 of");
    assert_eq!(box_at(&mut app, 120, 30).1[1], "Line 30 of the log.", "the first match atop the window");
    assert_eq!(buffer[(at, window.y + 1)].bg, P.accent, "the current match");
    press(&mut app, &[KeyCode::Char('/')]);
    drag(&mut app, (window.x, window.y + 5), (window.x, window.y + 1));
    assert_eq!(box_at(&mut app, 120, 30).1[2], "Line 30 of the log.", "a drag onto the line scrolls up a row");
}

#[test]
fn n_and_shift_n_step_through_the_log_file_tabs_matches_wrapping_both_ways() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    press(&mut app, &[KeyCode::Home, KeyCode::Char('/')]);
    type_text(&mut app, "30 OF");
    press(&mut app, &[KeyCode::Enter, KeyCode::Char('N')]);
    assert_eq!(box_at(&mut app, 120, 30).1[1], "Line 230 of the log.");
    press(&mut app, &[KeyCode::Char('n')]);
    assert_eq!(box_at(&mut app, 120, 30).1[1], "Line 30 of the log.");
    let window = app.box_content().0;
    let y = window.y + 2;
    assert_eq!(drag_select(&mut app, (window.x, y), (window.x + 6, y)), "Line 31");
}

#[test]
fn a_click_or_a_wheel_turn_outside_an_open_box_does_nothing() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    draw(&mut app, 240, 30);
    let window = app.box_content().0;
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
    assert_eq!(tab_bar(&mut app, 240, 30).1, " This session ", "a click on the box over the panel reaches it");
}

#[test]
fn the_log_file_tab_reads_ashyo_log_again_each_time_it_is_shown() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    app.data = logs().join("fresh");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    settle(&mut app);
    assert_eq!(box_at(&mut app, 120, 30).1[1..3], ["Fresh.", ""], "read again, whole, on each showing");
}

#[test]
fn a_drag_while_the_log_file_tab_reads_again_selects_nothing() {
    let (mut app, _events) = log_file_tab();
    settle(&mut app);
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    let window = app.box_content().0;
    drag(&mut app, (window.x, window.y + 2), (window.x + 7, window.y + 2));
    assert_eq!(app.selected_text(), None);
}

#[test]
fn the_log_file_tab_shows_a_failed_read_in_the_error_colour() {
    let (mut app, _events) = start();
    app.data = staging::fixtures().join("absent");
    command(&mut app, "/log");
    press(&mut app, &[KeyCode::Tab]);
    settle(&mut app);
    let buffer = draw(&mut app, 120, 30);
    let failure = "Could not read ashyo.log: No such file or directory (os error 2)";
    assert_eq!(fg_at(&buffer, app.box_content().0.x, row_of(&buffer, failure)), P.error);
}
