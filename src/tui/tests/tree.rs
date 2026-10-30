use super::*;

fn forked_tree() -> (App, String, Vec<Uuid>) {
    let (mut app, _events) = start();
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    (app, id, turns)
}

#[test]
fn a_chat_that_never_went_back_is_one_flat_list_under_the_tab_bar() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[User("question 0"), Model("answer 0", ""), User("question 1"), Model("answer 1", "")]);
    command(&mut app, "/tree");
    assert_eq!(footer(&mut app), "enter: switch, esc: close");
    let flat = [
        "    chat",
        "    user: question 0",
        "    assistant: answer 0",
        "    user: question 1",
        "❯   assistant: answer 1",
    ];
    assert_eq!(tree_box(&mut app), ("Turn tree".to_owned(), flat.map(str::to_owned).to_vec()));
    assert_eq!(box_at(&mut app, 120, 30).1[0], " All   Active branch");
}

#[test]
fn a_fork_is_folded_with_its_glyph_on_its_own_row_and_right_opens_it() {
    let (mut app, ..) = forked_tree();
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(footer(&mut app), "enter: switch, → open, esc: close");
}

fn opened_fork() -> App {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Right]);
    app
}

#[test]
fn an_opened_fork_shows_its_branch_muted_before_the_main_line() {
    let mut app = opened_fork();
    assert_eq!(footer(&mut app), "enter: switch, ← close, esc: close");
    let rows = [
        "    chat",
        "    user: first question",
        "❯ ▼ assistant: first answer",
        "  ▶ ├─ user: second question",
        "    │  assistant: second answer again",
        "    user: other question",
        "    assistant: other answer",
    ];
    assert_eq!(tree_box(&mut app).1, rows);
    let (user, assistant, muted) = ((P.user, false), (P.assistant, false), (P.muted, true));
    assert_eq!(tree_colors(&mut app), [muted, user, assistant, muted, muted, user, assistant]);
}

#[test]
fn a_fork_inside_a_branch_has_its_own_glyph_and_carries_the_outer_rail() {
    let mut app = opened_fork();
    press(&mut app, &[KeyCode::Down, KeyCode::Right]);
    let rows =
        ["❯ ▼ ├─ user: second question", "    │  ├─ assistant: second answer", "    │  assistant: second answer again"];
    assert_eq!(tree_box(&mut app).1[3..6], rows);
}

#[test]
fn a_fork_at_the_paths_end_is_folded_and_opened_has_every_child_a_branch() {
    let mut app = opened_fork();
    press(&mut app, &[KeyCode::Enter]);
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1.last().unwrap(), "❯ ▶ assistant: first answer");
    press(&mut app, &[KeyCode::Right]);
    let rows = [
        "❯ ▼ assistant: first answer",
        "  ▶ ├─ user: second question",
        "    │  assistant: second answer again",
        "    └─ user: other question",
        "       assistant: other answer",
    ];
    assert_eq!(tree_box(&mut app).1[2..], rows);
    assert_eq!(tree_colors(&mut app)[3..], [(P.muted, true); 4], "nothing past the leaf on the active path");
}

#[test]
fn every_key_of_the_tree_moves_folds_and_switches_views() {
    use After::*;
    let (mut app, ..) = forked_tree();
    for (keys, after, why) in [
        (&[][..], Cursor(4), "the highlight opens on the leaf"),
        (&[KeyCode::Up], Cursor(3), "up"),
        (&[KeyCode::Up, KeyCode::Up, KeyCode::Up, KeyCode::Up], Cursor(0), "and on the chat row, where it stays"),
        (&[KeyCode::End], Cursor(4), "end: the last row"),
        (&[KeyCode::Home], Cursor(0), "home: the first"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Right], Len(7), "right on ▶ shows the fork's branches"),
        (&[KeyCode::Right], Len(7), "right on ▼ does nothing"),
        (&[KeyCode::Down, KeyCode::Right], Len(8), "right on the fork inside them"),
        (&[KeyCode::Left], Len(7), "left on ▼ hides them"),
        (&[KeyCode::Home, KeyCode::Right], Len(7), "right on a row without a glyph does nothing"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Left, KeyCode::End], Rows(&TREE_ROWS), "left folds the fork back"),
        (&[KeyCode::Tab], View(TreeViewKind::ActiveBranch), "tab: the active branch"),
        (
            &[],
            Rows(&[
                "    chat",
                "    user: first question",
                "    assistant: first answer",
                "    user: other question",
                "❯   assistant: other answer",
            ]),
            "only the path, without forks or glyphs, its text where it stood",
        ),
        (&[KeyCode::Tab], View(TreeViewKind::All), "tab: back to all"),
    ] {
        press(&mut app, keys);
        let held = match after {
            Cursor(at) => tree(&mut app).cursor == at,
            Rows(rows) => tree_box(&mut app).1 == rows,
            Len(len) => tree_box(&mut app).1.len() == len,
            View(view) => tree(&mut app).view == view,
        };
        assert!(held, "{why}: {:?}", tree_box(&mut app).1);
    }
}

#[test]
fn shift_and_ctrl_tab_keep_the_trees_view() {
    assert_shift_and_ctrl_tab_keep_the_view(&mut forked_tree().0);
}

#[test]
fn a_search_on_the_active_branch_skips_the_turns_off_the_path() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Tab]);
    type_text(&mut app, "second");
    assert_eq!(tree_box(&mut app).1, ["🔍 second", "  No matches for \"second\"."]);
    assert_eq!(footer(&mut app), "esc: clear", "enter switches to nothing");
}

fn searched(text: &str) -> App {
    let (mut app, ..) = forked_tree();
    type_text(&mut app, text);
    app
}

#[test]
fn a_search_lists_the_turns_that_say_it_flat_in_the_trees_order_from_the_first() {
    let mut app = searched("second");
    let rows = [
        "🔍 second",
        "❯   user: second question",
        "    assistant: second answer",
        "    assistant: second answer again",
    ];
    assert_eq!(tree_box(&mut app).1, rows);
    assert_eq!(footer(&mut app), "enter: switch, esc: clear");
}

#[test]
fn a_narrow_tree_cuts_its_tabs_search_and_keys_and_keeps_its_name() {
    let mut app = searched("second answer again");
    let buffer = draw(&mut app, 30, 20);
    let (title, (window, below)) = (app.box_areas().1, app.box_content());
    let row = |y: u16| cells(&buffer, y, title.x, title.right()).trim_end().to_owned();
    let drawn = [row(title.y), row(window.y), row(window.y + 1), row(below.bottom() - 1)];
    assert_eq!(drawn, ["Turn tree", " All   Active bra…", "🔍 … answer again", "enter: switch, es…"]);
}

#[test]
fn a_cleared_search_folds_its_highlight_away_onto_the_first_row() {
    let mut app = searched("second");
    press(&mut app, &[KeyCode::Backspace; 6]);
    let (_, rows) = tree_box(&mut app);
    assert!(rows[0] == "❯   chat" && rows.len() == 5, "{rows:?}");
}

#[test]
fn a_match_in_a_folded_branch_is_listed_with_the_rest() {
    let mut app = searched("question");
    let rows = ["❯   user: first question", "    user: second question", "    user: other question"];
    assert_eq!(tree_box(&mut app).1[1..], rows);
}

#[test]
fn esc_brings_the_tree_back_its_fork_folded_and_the_highlight_kept() {
    let mut app = searched("question");
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[1..3], ["❯   user: first question", "  ▶ assistant: first answer"]);
}

#[test]
fn a_replys_words_find_only_it_and_esc_clears_them() {
    let mut app = searched("again");
    assert_eq!(search_row(&mut app, 120), "🔍 again|");
    assert_eq!(tree_box(&mut app).1, ["🔍 again", "❯   assistant: second answer again"]);
    press(&mut app, &[KeyCode::Esc]);
    assert!(tree(&mut app).search.is_empty() && tree_box(&mut app).1.len() == 5);
}

#[test]
fn a_label_is_drawn_before_the_role_and_searched() {
    let (mut app, ..) = forked_tree();
    ctrl(&mut app, 'l');
    submit(&mut app, "  keep ");
    assert_eq!(tree_box(&mut app).1[4], "❯   [keep] assistant: other answer");
    type_text(&mut app, "kee");
    assert_eq!(tree_box(&mut app).1, ["🔍 kee", "❯   [keep] assistant: other answer"]);
}

#[test]
fn a_page_drags_the_highlight_to_the_windows_edge() {
    let (mut app, _events) = start();
    let long = app.runtime.create_chat(false);
    for n in 0..20 {
        add_user_turn(&app, &long, &format!("question {n}"));
        add_model_turn(&app, &long, &format!("answer {n}"), "");
        add_model_turn(&app, &long, &format!("answer {n} continued"), "");
    }
    open_chat(&mut app, &long);
    command(&mut app, "/tree");
    let window = |app: &mut App| box_at(app, 80, 24).1;
    assert_eq!(window(&mut app).last().unwrap(), "❯   assistant: answer 19 continued");
    press(&mut app, &[KeyCode::PageUp, KeyCode::PageUp]);
    assert!(window(&mut app).last().unwrap().starts_with("❯"), "up to the window's last row");
    press(&mut app, &[KeyCode::PageDown]);
    assert!(window(&mut app)[1].starts_with("❯"), "down to its first, under the tab bar");
}

#[test]
fn esc_with_nothing_typed_closes_the_tree() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn enter_on_the_chat_row_starts_over_with_no_greetings_and_no_path() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty() && transcript(&app).is_empty());
}

#[test]
fn the_footer_notes_the_highlighted_row_s_times_message_number_and_model() {
    let (mut app, _events) = launch_on(stepping());
    press(&mut app, &[KeyCode::Esc]);
    let id = app.runtime.create_chat(false);
    let at = |text: &str| {
        ashyo::chat::Timestamp::from_jiff(format!("2026-10-02T{text}Z").parse::<jiff::Timestamp>().unwrap()).unwrap()
    };
    add_turn(&app, &id, |chat| {
        let mut message = Message::human(chat, &Config::default(), "question".to_owned());
        (message.time_created, message.time_modified) = (at("03:24:07"), Some(at("04:00:00")));
        message
    });
    let added = app.runtime.with_chat(&id, |chat| {
        let reply = |created: &str, model: Option<&str>| {
            let mut message = Message { time_created: at(created), ..Message::model(chat, &Config::default()) };
            let part = message.reply_mut();
            (part.provider, part.model) = (Some("KoboldCPP".into()), model.map(Arc::from));
            message
        };
        let mut swiped = Turn::new(reply("05:00:00", Some("tiny")));
        swiped.append_item(reply("06:00:00", Some("tiny")), chat.source.now());
        for turn in [swiped, Turn::new(reply("07:00:00", None))] {
            chat.register_turn(turn);
        }
        chat.time_created
    });
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    let mut notes = Vec::new();
    for _ in 0..4 {
        notes.push(note_row(&mut app));
        press(&mut app, &[KeyCode::Down]);
    }
    let time = |text: &str| format::time(at(text));
    assert_eq!(
        notes,
        [
            format!("Chat created {}", format::time(added.unwrap())),
            format!("Created {} · edited {}", time("03:24:07"), time("04:00:00")),
            format!("Created {} · message 2/2 · KoboldCPP · tiny", time("06:00:00")),
            format!("Created {}", time("07:00:00")),
        ],
        "the chat's creation, then the shown message's times, number and model, the model only beside its provider"
    );
    type_text(&mut app, "zzz");
    assert_eq!(footer_rows(&mut app).len(), 2, "no row, no note");
}

#[test]
fn a_switch_from_the_tree_closes_it_and_makes_the_reply_the_leaf_at_the_bottom() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    assert_eq!(transcript(&app), ["first question", "first answer"]);
    let place = (app.focus, shown_chat(&app).marked(), shown_transcript(&app).pinned);
    assert_eq!(place, (Focus::Composer, None, true));
}

#[test]
fn a_user_turn_switched_on_is_left_last() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(transcript(&app), ["first question"]);
}

#[test]
fn mid_reply_a_switch_a_restart_and_a_label_do_nothing() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Enter]);
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Right, KeyCode::End, KeyCode::Enter, KeyCode::Home, KeyCode::Enter]);
    ctrl(&mut app, 'l');
    submit(&mut app, "kept");
    assert!(matches!(app.boxes[..], [Surface::Tree(_)]));
    assert!(tree_box(&mut app).1.iter().all(|row| !row.contains("[kept]")), "no label");
    assert_eq!(transcript(&app), ["first question"]);
}

#[test]
fn the_chat_row_starts_the_chat_over_beside_its_old_tree() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    app.runtime.update_chat_settings(&id, &settings_patch!(character: Some("Aria".to_owned()))).unwrap();
    add_user_turn(&app, &id, "question");
    add_model_turn(&app, &id, "answer", "");
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, ["  ▶ chat", "❯   assistant: Hi."], "the root a fork, its glyph on the chat row");
}

fn labeling() -> (App, String, Vec<Uuid>) {
    let (mut app, _events) = launch_on(stepping());
    press(&mut app, &[KeyCode::Esc]);
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    (app, id, turns)
}

#[test]
fn the_root_row_has_no_turn_to_label() {
    let (mut app, ..) = labeling();
    ctrl(&mut app, 'l');
    assert!(popup(&app).is_none());
}

#[test]
fn an_unlabeled_turns_popup_opens_empty_and_enter_on_nothing_closes_it() {
    let (mut app, ..) = labeling();
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'l');
    assert_eq!(popup(&app).unwrap().field.as_ref().unwrap().text(), "");
    press(&mut app, &[KeyCode::Enter]);
    assert!(popup(&app).is_none());
}

fn start_q() -> App {
    let (mut app, ..) = labeling();
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "startx");
    press(&mut app, &[KeyCode::Backspace]);
    chord(&mut app, KeyCode::Char('Q'), KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Enter]);
    app
}

const LABELED: &str = "❯   [startQ] user: first question";

#[test]
fn a_label_shows_before_the_role() {
    assert_eq!(tree_box(&mut start_q()).1[1], LABELED);
}

#[test]
fn the_label_popup_holds_the_label_under_the_highlighted_row() {
    let mut app = start_q();
    ctrl(&mut app, 'l');
    let popup = [
        format!("  ╭─ Label {}╮", "─".repeat(LABEL_LIMIT - 6)),
        format!("  │ startQ{} │", " ".repeat(LABEL_LIMIT - 6)),
        format!("  ╰{}╯", "─".repeat(LABEL_LIMIT + 2)),
    ];
    assert_eq!(tree_box(&mut app).1[2..], popup);
}

#[test]
fn esc_closes_the_label_popup_keeping_the_label() {
    let mut app = start_q();
    ctrl(&mut app, 'l');
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && !app.boxes.is_empty());
    assert_eq!(tree_box(&mut app).1[1], LABELED);
}

fn relabeled(app: &mut App, text: &str) {
    ctrl(app, 'l');
    ctrl(app, 'a');
    app.paste(text);
    press(app, &[KeyCode::Enter]);
}

#[test]
fn new_label_text_replaces_the_old() {
    let mut app = start_q();
    relabeled(&mut app, "  opening ");
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question");
}

fn too_long() -> App {
    let mut app = start_q();
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, &"x".repeat(LABEL_LIMIT));
    app
}

#[test]
fn the_label_field_is_exactly_as_wide_as_the_longest_label() {
    let mut app = too_long();
    let buffer = draw(&mut app, 200, 30);
    let longest = format!("│ {} │", "x".repeat(LABEL_LIMIT));
    assert!(row(&buffer, row_of(&buffer, "│ xxx")).contains(&longest), "{}", rows(&buffer).join("\n"));
}

#[test]
fn a_label_too_long_is_refused_under_the_field_and_esc_keeps_the_old_one() {
    let mut app = too_long();
    submit(&mut app, "x");
    assert!(refused(&mut app).is_some());
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ Label is {}", LABEL_LIMIT + 1));
    assert!(row(&buffer, at - 1).contains("│ x "), "under the field's wrapped last x:\n{}", rows(&buffer).join("\n"));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[1], LABELED);
}

#[test]
fn blank_label_text_clears_the_label() {
    let mut app = start_q();
    relabeled(&mut app, "  ");
    assert_eq!(tree_box(&mut app).1[1], "❯   user: first question");
}

fn labeling_the_leaf() -> (App, String, Vec<Uuid>) {
    let (mut app, id, turns) = labeling();
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    (app, id, turns)
}

#[test]
fn a_label_popup_on_the_last_row_opens_above_it_keeping_the_footer_and_its_note() {
    let (mut app, id, turns) = labeling_the_leaf();
    let buffer = draw(&mut app, 80, 19);
    let (content, below) = app.box_content();
    let shown = |from: u16, to: u16| -> Vec<String> {
        (from..to).map(|y| cells(&buffer, y, below.x, below.right()).trim_end().to_owned()).collect()
    };
    let created = staging::turn_view(&app.runtime, &id, turns[6]).active().unwrap().time_created;
    let footer = [
        "─".repeat(usize::from(below.width)),
        format!("Created {}", format::time(created)),
        "enter: save, esc: back".to_owned(),
    ];
    assert_eq!(shown(below.y, below.bottom()), footer);
    assert_eq!(fg_at(&buffer, below.x, below.y + 1), P.text, "the note in plain text");
    let starts: String =
        shown(content.y, content.bottom()).iter().filter_map(|row| row.trim_start().chars().next()).collect();
    assert_eq!(starts, "Ac╭│╰❯", "above its row, beneath the tab bar");
}

#[test]
fn a_label_popup_narrows_to_a_window_that_cannot_hold_it() {
    let (mut app, ..) = labeling_the_leaf();
    let buffer = draw(&mut app, 60, 19);
    let content = app.box_content().0;
    assert!(usize::from(content.width) < LABEL_LIMIT, "{content:?}");
    let border = (content.y..content.bottom())
        .map(|y| cells(&buffer, y, content.x, content.right()).trim().to_owned())
        .find(|row| row.contains('╭'))
        .unwrap();
    assert_eq!(width(&border), usize::from(content.width));
}

fn linked_tree() -> App {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    let first = add_user_turn(&app, &id, "first question").id;
    add_model_turn(&app, &id, "first answer", "");
    add_user_turn(&app, &id, "second question");
    app.runtime.branch(&id, &ashyo::runtime::Branching::Delete(vec![first])).unwrap();
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home, KeyCode::Right, KeyCode::End, KeyCode::Up]);
    ctrl(&mut app, 'l');
    submit(&mut app, "kept");
    app
}

#[test]
fn a_label_on_a_row_read_through_a_link_keeps_the_highlight_on_its_row() {
    let rows = [
        "  ▼ chat",
        "    ├─ user: first question",
        "    │  assistant: first answer",
        "    │  user: second question",
        "❯   [kept] assistant: first answer",
        "    user: second question",
    ];
    assert_eq!(tree_box(&mut linked_tree()).1, rows, "the label on the active branch's own copy, highlighted");
}

#[test]
fn a_label_on_the_other_branchs_shared_turn_copies_the_active_one_as_it_was_and_the_app_shows_the_copy() {
    let mut app = linked_tree();
    press(&mut app, &[KeyCode::Up]);
    ctrl(&mut app, 'l');
    submit(&mut app, "theirs");
    let rows =
        ["❯   │  [theirs] user: second question", "    [kept] assistant: first answer", "    user: second question"];
    assert_eq!(tree_box(&mut app).1[3..], rows);
    let leaf = tree(&mut app).built.1;
    assert_eq!(shown_chat(&app).turns.back().map(|turn| turn.id), leaf, "the shown path ends at the tree's leaf");
}

#[test]
fn a_fork_on_the_root_row_does_nothing() {
    let (mut app, id, _) = forked_tree();
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'f');
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))));
    assert!(shown_chat(&app).id == id && take_report(&mut app).is_none());
}

#[test]
fn a_tree_fork_opens_a_copy_through_the_turn_leaving_the_original_open() {
    let (mut app, id, _) = forked_tree();
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    ctrl(&mut app, 'f');
    assert!(app.boxes.is_empty());
    opened(&mut app);
    assert!(shown_chat(&app).id != id && transcript(&app) == ["first question", "first answer", "other question"]);
    assert_eq!((app.parked.len(), app.parked[0].chat.id.as_str()), (1, id.as_str()));
}

#[test]
fn a_narrow_tree_cuts_a_row_of_wide_clusters_within_its_width() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, &"\u{2665}\u{FE0F}".repeat(20));
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    let rows = box_at(&mut app, 30, 20).1;
    let row = rows.iter().find(|row| row.contains("user:")).unwrap();
    assert!(row.ends_with('…'), "{row:?}");
}

#[test]
fn an_excerpt_collapses_its_space() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, &format!("{}late\n\n  words", " ".repeat(2000)));
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1.last().unwrap(), "❯   user: late words");
}

type Hold = Arc<std::sync::Mutex<()>>;

struct Held {
    app: App,
    events: mpsc::Sender<StreamEvent>,
    id: String,
    turns: Vec<Uuid>,
    hold: Hold,
    stopped: Arc<std::sync::atomic::AtomicUsize>,
}

fn held_tree() -> Held {
    let (mut app, events) = start();
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    let (hold, stopped) = (Arc::clone(&tree(&mut app).hold), Arc::clone(&tree(&mut app).stopped));
    Held { app, events, id, turns, hold, stopped }
}

fn landed(app: &mut App) {
    wait_until(app, |app| !matches!(app.boxes.last(), Some(Surface::Tree(tree)) if tree.searching()));
}

fn stopped_searches(stopped: &std::sync::atomic::AtomicUsize) -> usize {
    stopped.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_search_shows_its_text_at_once_and_one_searching_row_where_no_match_would_sit() {
    let Held { mut app, hold, .. } = held_tree();
    type_text(&mut app, "zzz");
    let nothing = draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::Esc]);
    let held = hold.lock().unwrap();
    type_text(&mut app, "answer");
    assert_eq!(tree_box(&mut app).1, ["🔍 answer", "  (searching…)"]);
    let buffer = draw(&mut app, 120, 30);
    let ((x, y), line) = (reach(&buffer, "(searching…)", false), row_of(&nothing, "No matches for"));
    assert_eq!((x, y), (column_of(&row(&nothing, line), "No matches"), line));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&nothing, x, line), "muted as it is");
    drop(held);
}

#[test]
fn a_key_on_a_row_acts_on_nothing_while_the_search_runs() {
    let Held { mut app, hold, id, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "answer");
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    ctrl(&mut app, 'f');
    ctrl(&mut app, 'l');
    assert!(tree(&mut app).searching() && popup(&app).is_none());
    assert_eq!(shown_chat(&app).id, id);
    drop(held);
}

#[test]
fn a_search_lands_every_row_together_with_the_highlight_on_the_row_it_was_on() {
    let Held { mut app, hold, stopped, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "answer");
    drop(held);
    landed(&mut app);
    let rows = [
        "🔍 answer",
        "    assistant: first answer",
        "    assistant: second answer",
        "    assistant: second answer again",
        "❯   assistant: other answer",
    ];
    assert_eq!(tree_box(&mut app).1, rows);
    wait_until(&mut app, |_| stopped_searches(&stopped) == 5);
}

#[test]
fn a_retyped_search_lands_only_its_last() {
    let Held { mut app, hold, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    press(&mut app, &[KeyCode::Backspace; 5]);
    type_text(&mut app, "other");
    drop(held);
    landed(&mut app);
    assert_eq!(tree_box(&mut app).1, ["🔍 other", "    user: other question", "❯   assistant: other answer"]);
}

#[test]
fn an_edit_at_the_searchs_start_searches_again_and_a_move_searches_nothing() {
    let Held { mut app, hold, .. } = held_tree();
    type_text(&mut app, "xfirst");
    landed(&mut app);
    let held = hold.lock().unwrap();
    press(&mut app, &[KeyCode::Home, KeyCode::Delete]);
    assert_eq!(tree_box(&mut app).1, ["🔍 first", "  (searching…)"]);
    drop(held);
    landed(&mut app);
    press(&mut app, &[KeyCode::Right]);
    assert!(!tree(&mut app).searching() && search_row(&mut app, 120) == "🔍 f|irst");
}

#[test]
fn esc_ends_a_search_at_once_and_drops_its_result() {
    let Held { mut app, hold, stopped, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!tree(&mut app).searching());
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "the tree back at once");
    drop(held);
    settle(&mut app);
    assert_eq!((tree_box(&mut app).1, stopped_searches(&stopped)), (TREE_ROWS.map(str::to_owned).to_vec(), 5));
}

#[test]
fn tab_restarts_a_search_in_the_view_it_switches_to() {
    let Held { mut app, hold, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "second");
    press(&mut app, &[KeyCode::Tab]);
    assert!(tree(&mut app).view == TreeViewKind::ActiveBranch && tree(&mut app).searching());
    drop(held);
    landed(&mut app);
    assert_eq!(tree_box(&mut app).1, ["🔍 second", "  No matches for \"second\"."]);
}

#[test]
fn a_refreshed_tree_is_searched_again() {
    let Held { mut app, hold, id, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "fourth");
    add_user_turn(&app, &id, "fourth question");
    app.refresh();
    drop(held);
    landed(&mut app);
    assert_eq!(tree_box(&mut app).1, ["🔍 fourth", "❯   user: fourth question"]);
}

#[test]
fn a_label_popup_stays_drawn_while_a_refreshed_tree_searches_and_labels_its_turn() {
    let Held { mut app, hold, id, .. } = held_tree();
    add_user_turn(&app, &id, "fourth question");
    app.refresh();
    type_text(&mut app, "fourth");
    landed(&mut app);
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    let held = hold.lock().unwrap();
    add_user_turn(&app, &id, "fifth question");
    app.refresh();
    let label = format!("  ╭─ Label {}╮", "─".repeat(LABEL_LIMIT - 6));
    assert_eq!(tree_box(&mut app).1[..3], ["🔍 fourth".to_owned(), "  (searching…)".to_owned(), label]);
    press(&mut app, &[KeyCode::Enter]);
    assert!(popup(&app).is_none(), "enter with no row shown still labels");
    drop(held);
    landed(&mut app);
    assert_eq!(tree_box(&mut app).1[1..], ["❯   [kept] user: fourth question"]);
}

#[test]
fn a_tree_closed_while_it_searches_drops_its_result_and_carries_nothing_into_the_next() {
    let Held { mut app, hold, stopped, turns, .. } = held_tree();
    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    app.perform(Action::SwitchLeaf(Some(Spot::owned(turns[6]))));
    assert!(app.boxes.is_empty());
    drop(held);
    settle(&mut app);
    assert_eq!((app.boxes.is_empty(), stopped_searches(&stopped)), (true, 5));
    command(&mut app, "/tree");
    assert!(tree(&mut app).search.is_empty() && !tree(&mut app).searching());
}

#[test]
fn events_that_come_during_a_searchs_key_are_handled_after_it_in_order() {
    let Held { mut app, events, id, .. } = held_tree();
    let strays = [u64::MAX - 1, u64::MAX];
    let stray = |request| StreamEvent::Answered { request, answer: Answer::Searched(None) };
    for (error, request) in [Error::ChatNotLoaded, Error::ApiKeyRequired].into_iter().zip(strays) {
        app.pending.insert(request, Awaiting::Box);
        events.send(StreamEvent::RefreshFailed { chat_id: id.clone(), error }).unwrap();
        events.send(stray(request)).unwrap();
    }
    let unanswered = |app: &App| strays.iter().filter(|request| app.pending.contains_key(request)).count();
    type_text(&mut app, "first");
    assert_eq!(tree_box(&mut app).1[1..], ["❯   user: first question", "    assistant: first answer"]);
    assert_eq!((app.notice.clone(), unanswered(&app)), (None, 2), "not handled inside the key");
    app.drain_events();
    assert_eq!((unanswered(&app), app.notice.clone()), (0, Some(Report::Failure(Error::ApiKeyRequired.to_string()))));
}

#[test]
fn a_search_finds_its_words_in_order_and_a_capital_only_as_typed() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "\"Hey, what's that you're drinking?\" Kara asked.");
    add_model_turn(&app, &id, "Drinking again? Hey, why not?", "");
    add_user_turn(&app, &id, "İxẞ Tail");
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    let (asked, answered, tail) = (
        "user: \"Hey, what's that you're drinking?\" Kara asked.",
        "assistant: Drinking again? Hey, why not?",
        "user: İxẞ Tail",
    );
    for (search, found, why) in [
        ("hey drinking", &[asked][..], "words apart, in the order typed, whatever their case"),
        ("drinking hey", &[answered], "not in the other order"),
        ("Drinking hey", &[answered], "a word typed with a capital finds only that capital"),
        ("hey Drinking", &["No matches for \"hey Drinking\"."], "and nothing without it"),
        ("x Tail", &[tail], "a letter whose lowercase is another length keeps the words' places"),
    ] {
        type_text(&mut app, search);
        let rows = tree_box(&mut app).1;
        let rows: Vec<&str> = rows[1..].iter().map(|row| row.trim_start_matches(['❯', ' '])).collect();
        assert_eq!(rows, found, "{why}");
        press(&mut app, &[KeyCode::Esc]);
    }
}

fn closed_on_the_active_branch() -> App {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Tab, KeyCode::Home, KeyCode::Right]);
    type_text(&mut app, "q");
    press(&mut app, &[KeyCode::Esc]);
    app
}

#[test]
fn the_trees_first_esc_clears_the_search_and_the_second_closes_it() {
    let mut app = closed_on_the_active_branch();
    assert!(!app.boxes.is_empty());
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn the_tree_reopens_on_the_view_it_closed_on_folded() {
    let mut app = closed_on_the_active_branch();
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/tree");
    let opened = tree(&mut app);
    assert_eq!((opened.view, opened.search.text()), (TreeViewKind::ActiveBranch, ""));
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
}

#[test]
fn enter_on_the_leaf_closes_the_tree_and_changes_nothing_else() {
    let (mut app, ..) = forked_tree();
    press(&mut app, &[KeyCode::Esc]);
    set_live(&mut app, Generate::Send(String::new()));
    mark(&mut app, 0);
    draw(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 2);
    let top = shown_transcript(&app).top;
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    let kept = (
        shown_chat(&app).live.is_some(),
        shown_chat(&app).mark,
        shown_transcript(&app).top,
        shown_transcript(&app).pinned,
    );
    assert_eq!(kept, (true, Some(0), top, false), "the reply live, the mark and the window where they were");
}

#[test]
fn a_search_shows_a_shared_answer_under_each_branch_with_its_label() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    let first = add_user_turn(&app, &id, "first question").id;
    add_model_turn(&app, &id, "first answer", "");
    add_user_turn(&app, &id, "second question");
    app.runtime.branch(&id, &ashyo::runtime::Branching::Delete(vec![first])).unwrap();
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::End, KeyCode::Up]);
    ctrl(&mut app, 'l');
    submit(&mut app, "kept");
    type_text(&mut app, "answer");
    assert_eq!(
        tree_box(&mut app).1[1..],
        ["    assistant: first answer", "❯   [kept] assistant: first answer"],
        "the answer under each branch, its copy carrying the label"
    );
}
