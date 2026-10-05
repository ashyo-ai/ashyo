use super::*;

#[test]
fn the_tree_draws_a_row_a_turn_folded_at_forks_and_muted_off_the_path() {
    let (mut app, _events) = start("tree-rows");
    let flat = app.runtime.create_chat(None);
    for n in 0..2 {
        add_user_turn(&app, &flat, &format!("question {n}"));
        add_model_turn(&app, &flat, &format!("answer {n}"), "");
    }
    open_chat(&mut app, &flat);
    command(&mut app, "/tree");
    assert_eq!(footer(&mut app), "enter: switch, esc: close");
    assert_eq!(
        tree_box(&mut app),
        (
            "Turn tree".to_owned(),
            [
                "    chat",
                "    user: question 0",
                "    assistant: answer 0",
                "    user: question 1",
                "❯   assistant: answer 1"
            ]
            .map(str::to_owned)
            .to_vec()
        ),
        "a chat that never went back: one flat list, without glyphs or connectors, no arrow in the title"
    );
    assert_eq!(box_at(&mut app, 120, 30).1[0], " All   Active branch", "the tab bar atop the list");
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    command(&mut app, "/tree");
    assert_eq!(
        tree_box(&mut app).1,
        ["    chat", "    user: question 0", "❯ ▶ assistant: answer 0"],
        "the leaf with one child a fork, nothing below it"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[2..],
        ["❯ ▼ assistant: answer 0", "    └─ user: question 1", "       assistant: answer 1"],
        "its child a last branch, its reply indented by three blanks"
    );
    press(&mut app, &[KeyCode::Esc]);
    forked_chat(&mut app);
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "the fork at the first answer folded, its glyph on its own row");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(footer(&mut app), "enter: switch, → open, esc: close");
    press(&mut app, &[KeyCode::Right]);
    let rows = tree_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: switch, ← close, esc: close");
    assert_eq!(
        rows,
        [
            "    chat",
            "    user: first question",
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    user: other question",
            "    assistant: other answer",
        ],
        "the branch beneath the fork before the main line, the fork inside it folded"
    );
    let (user, assistant, muted) = ((P.user, false), (P.assistant, false), (P.muted, true));
    assert_eq!(
        tree_colors(&mut app),
        [muted, user, assistant, muted, muted, user, assistant],
        "the active path in its role colors, the branch muted"
    );
    press(&mut app, &[KeyCode::Down, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[3..6],
        ["❯ ▼ ├─ user: second question", "    │  ├─ assistant: second answer", "    │  assistant: second answer again"],
        "a fork inside a branch: its own glyph, the outer depth's rail carried"
    );
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1[2..],
        [
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    └─ user: other question",
            "       assistant: other answer",
        ],
        "a fork at the path's end: every child a branch, the last one closing"
    );
    assert_eq!(tree_colors(&mut app)[3..], [muted; 4], "nothing past the leaf on the active path");
    press(&mut app, &[KeyCode::Esc]);
    let drawn = app.runtime.create_chat(None);
    add_user_turn(&app, &drawn, "an older start");
    app.runtime.switch_leaf(&drawn, None).unwrap();
    add_user_turn(&app, &drawn, "show me a markdown table");
    let table = add_model_turn(&app, &drawn, "Here is a simple Markdown table", "").id;
    add_user_turn(&app, &drawn, "| Name | Age | Profession |");
    add_model_turn(&app, &drawn, "Great, you've created a table", "");
    app.runtime.switch_leaf(&drawn, Some(&table)).unwrap();
    add_user_turn(&app, &drawn, "Write some bold and italic text");
    add_model_turn(&app, &drawn, "Sure! Here's some **bold** text", "");
    open_chat(&mut app, &drawn);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    assert_eq!(
        box_at(&mut app, 54, 30).1[1..6],
        [
            "  ▶ chat",
            "    user: show me a markdown table",
            "❯ ▶ assistant: Here is a simple M…",
            "    user: Write some bold and ita…",
            "    assistant: Sure! Here's some …",
        ],
        "the design's collapsed drawing"
    );
    press(&mut app, &[KeyCode::Right]);
    assert_eq!(
        box_at(&mut app, 54, 30).1[1..8],
        [
            "  ▶ chat",
            "    user: show me a markdown table",
            "❯ ▼ assistant: Here is a simple M…",
            "    ├─ user: | Name | Age | Profe…",
            "    │  assistant: Great, you've c…",
            "    user: Write some bold and ita…",
            "    assistant: Sure! Here's some …",
        ],
        "the design's expanded drawing"
    );
}

#[test]
fn every_key_of_the_tree_moves_folds_narrows_and_acts() {
    let (mut app, _events) = start("tree-keys");
    forked_chat(&mut app);
    command(&mut app, "/tree");
    use After::*;
    for (keys, after, why) in [
        (&[][..], Cursor(4), "the highlight opens on the leaf"),
        (&[KeyCode::Up], Cursor(3), "up"),
        (&[KeyCode::Up], Cursor(2), "up stops on a reply"),
        (&[KeyCode::Up, KeyCode::Up, KeyCode::Up], Cursor(0), "and on the chat row, where it stays"),
        (&[KeyCode::Down, KeyCode::Down], Cursor(2), "down stops on every row"),
        (&[KeyCode::End], Cursor(4), "end: the last row"),
        (&[KeyCode::Home], Cursor(0), "home: the first"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Right], Len(7), "right on ▶ shows the fork's branches"),
        (&[KeyCode::Right], Len(7), "right on ▼ does nothing"),
        (&[KeyCode::Down, KeyCode::Right], Len(8), "right on the fork inside them"),
        (&[KeyCode::Left], Len(7), "left on ▼ hides them"),
        (&[KeyCode::Left], Len(7), "left on ▶ does nothing"),
        (&[KeyCode::Home, KeyCode::Right], Len(7), "nor right on a row without a glyph"),
        (&[KeyCode::Left], Len(7), "nor left"),
        (&[KeyCode::Down, KeyCode::Down, KeyCode::Left, KeyCode::End], Rows(&TREE_ROWS), "left folds the fork back"),
        (&[KeyCode::Tab], View(TreeView::ActiveBranch), "tab: the active branch"),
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
        (&[KeyCode::Tab], View(TreeView::All), "tab: back to all"),
        (&[KeyCode::BackTab], View(TreeView::ActiveBranch), "shift+tab toggles too"),
        (&[KeyCode::BackTab], View(TreeView::All), "and back"),
    ] {
        press(&mut app, keys);
        match after {
            Cursor(at) => assert_eq!(tree(&mut app).cursor, at, "{why}"),
            Rows(rows) => assert_eq!(tree_box(&mut app).1, rows, "{why}"),
            Len(len) => assert_eq!(tree_box(&mut app).1.len(), len, "{why}"),
            View(view) => assert_eq!(tree(&mut app).view, view, "{why}"),
        }
    }
    chord(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_text(&mut app, "second");
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 second", "  (nothing here says \"second\" — esc clears it)"],
        "a turn off the path is not searched on the active branch"
    );
    press(&mut app, &[KeyCode::Tab]);
    let rows = tree_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: switch, esc: clear");
    type_text(&mut app, " answer again");
    let buffer = draw(&mut app, 30, 20);
    let (title, (window, below)) = (box_areas(buffer.area).1, app.box_content());
    let row = |y: u16| cells(&buffer, y, title.x, title.right()).trim_end().to_owned();
    assert_eq!(
        [row(title.y), row(window.y), row(window.y + 1), row(below.y + 1)],
        ["Turn tree", " All   Active bra…", "🔍 … answer again", "enter: switch, es…"],
        "a narrow box cuts the tabs, the search from the left beneath them, and the keys; its title stays the name"
    );
    press(&mut app, &[KeyCode::Backspace; 13]);
    assert_eq!(
        rows,
        [
            "🔍 second",
            "❯   user: second question",
            "    assistant: second answer",
            "    assistant: second answer again",
        ],
        "the turns that say it in the tree's order, flat, no row above them; the highlight's row gone, the first row"
    );
    press(&mut app, &[KeyCode::Backspace; 6]);
    let (_, rows) = tree_box(&mut app);
    assert!(rows[0] == "❯   chat" && rows.len() == 5, "the search cleared, its highlight folded away, the first row");
    type_text(&mut app, "question");
    assert_eq!(
        tree_box(&mut app).1[1..],
        ["❯   user: first question", "    user: second question", "    user: other question"],
        "a match in a folded branch is listed with the rest"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(
        tree_box(&mut app).1[1..3],
        ["❯   user: first question", "  ▶ assistant: first answer"],
        "clearing the search brings the tree back, its fork folded, the highlight kept"
    );
    type_text(&mut app, "again");
    assert_eq!(search_row(&mut app, 120), "🔍 again|", "the search, the cursor after it");
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 again", "❯   assistant: second answer again"],
        "a reply's words find it, and it alone"
    );
    press(&mut app, &[KeyCode::Esc]);
    assert!(tree(&mut app).search.is_empty() && tree_box(&mut app).1.len() == 5, "esc clears the search");
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "  keep ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[4], "❯   [keep] assistant: other answer", "a reply labeled");
    type_text(&mut app, "kee");
    assert_eq!(tree_box(&mut app).1, ["🔍 kee", "❯   [keep] assistant: other answer"], "the label is searched");
    press(&mut app, &[KeyCode::Esc]);
    let long = app.runtime.create_chat(None);
    for n in 0..20 {
        add_user_turn(&app, &long, &format!("question {n}"));
        add_model_turn(&app, &long, &format!("answer {n}"), "");
        add_model_turn(&app, &long, &format!("answer {n} continued"), "");
    }
    press(&mut app, &[KeyCode::Esc]);
    open_chat(&mut app, &long);
    command(&mut app, "/tree");
    let window = |app: &mut App| box_at(app, 80, 24).1;
    assert_eq!(window(&mut app).last().unwrap(), "❯   assistant: answer 19 continued", "the leaf");
    press(&mut app, &[KeyCode::PageUp, KeyCode::PageUp]);
    assert!(window(&mut app).last().unwrap().starts_with("❯"), "dragged up to the window's last row");
    press(&mut app, &[KeyCode::PageDown]);
    assert!(window(&mut app)[1].starts_with("❯"), "dragged down to its first, under the tab bar");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "esc with nothing typed closes");
    press(&mut app, &[KeyCode::Esc, KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty() && transcript(&app).is_empty(), "the chat row starts over; no greetings, no path");
}

#[test]
fn a_switch_from_the_tree_makes_the_turn_the_leaf() {
    let (mut app, _events) = start("tree-switch");
    let (id, turns) = forked_chat(&mut app);
    mark(&mut app, 0);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes the box");
    assert_eq!(transcript(&app), ["first question", "first answer"], "the path ends at the reply");
    assert!(shown_chat(&app).mark.is_none() && app.transcript.pinned, "the mark back on the newest");
    on_koboldcpp(&mut app, serve(500, String::new()));
    command(&mut app, "third question");
    wait_until(&mut app, |app| app.live().is_none());
    take_report(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Up, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "    chat",
            "    user: first question",
            "❯ ▼ assistant: first answer",
            "  ▶ ├─ user: second question",
            "    │  assistant: second answer again",
            "    ├─ user: other question",
            "    │  assistant: other answer",
            "    user: third question",
        ],
        "the next message a child of the reply switched on"
    );
    press(&mut app, &[KeyCode::Home, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(transcript(&app), ["first question"], "a user turn switched on is left last");
    set_live(&mut app, Generate::Send(String::new()));
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Right, KeyCode::End, KeyCode::Enter]);
    assert!(shown_chat(&app).live.as_ref().unwrap().switched);
    let stray = app.runtime.turn_view(&id, &turns[3]).unwrap();
    app.handle_event(turn_event!(Stopped, &id, stray));
    assert!(shown_chat(&app).live.is_none());
    assert_eq!(transcript(&app), ["first question", "first answer", "third question"]);
}

#[test]
fn the_chat_row_starts_the_chat_over_beside_its_old_tree() {
    let (mut app, _events) = start("tree-restart");
    let id = app.runtime.create_chat(None);
    app.runtime.update_chat_settings(&id, &settings_patch!(character: Some("Aria".to_owned()))).unwrap();
    add_user_turn(&app, &id, "question");
    add_model_turn(&app, &id, "answer", "");
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a restart closes the box");
    assert_eq!(transcript(&app), ["Hi."], "the greetings, as a new chat gets them");
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, ["  ▶ chat", "❯   assistant: Hi."], "the root a fork, its glyph on the chat row");
    press(&mut app, &[KeyCode::Up, KeyCode::Right]);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "❯ ▼ chat",
            "    ├─ assistant: Hi.",
            "    │  user: question",
            "    │  assistant: answer",
            "    assistant: Hi."
        ],
        "the old tree kept, the new greeting the root's other child"
    );
}

#[test]
fn a_move_past_a_shared_turn_reads_back_its_copies() {
    let (mut app, _events) = start("tree-move-shared");
    let (_, turns) = forked_chat(&mut app);
    mark(&mut app, 2);
    act(&mut app, "Move up");
    assert_eq!(
        (transcript(&app), shown_chat(&app).marked()),
        (
            vec![
                "first question".to_owned(),
                "other question".to_owned(),
                "first answer".to_owned(),
                "other answer".to_owned()
            ],
            Some(1)
        ),
        "the path re-read with its copies, the mark going along"
    );
    let shown: Vec<&str> = shown_chat(&app).turns().iter().map(|turn| turn.id.as_str()).collect();
    assert!(!shown.contains(&turns[1].as_str()) && !shown.contains(&turns[5].as_str()), "the copies' ids: {shown:?}");
}

#[test]
fn a_label_is_given_in_a_popup_at_its_row_and_an_empty_one_clears_it() {
    let (mut app, _events) = start("tree-label");
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'l');
    assert!(popup(&app).is_none(), "the root has no turn to label");
    press(&mut app, &[KeyCode::Down]);
    ctrl(&mut app, 'l');
    assert_eq!(popup(&app).unwrap().field.as_ref().unwrap().text(), "", "an unlabeled turn's popup opens empty");
    press(&mut app, &[KeyCode::Enter]);
    assert!(popup(&app).is_none(), "enter on nothing closes it");
    assert_eq!(saved_label(&id, &turns[0]), None, "and saves nothing");
    ctrl(&mut app, 'l');
    type_text(&mut app, "startx");
    press(&mut app, &[KeyCode::Backspace]);
    chord(&mut app, KeyCode::Char('Q'), KeyModifiers::SHIFT);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [startQ] user: first question", "the label before the role");
    ctrl(&mut app, 'l');
    assert_eq!(
        tree_box(&mut app).1[2..],
        [
            format!("  ╭─ Label {}╮", "─".repeat(LABEL_LIMIT - 6)),
            format!("  │ startQ{} │", " ".repeat(LABEL_LIMIT - 6)),
            format!("  ╰{}╯", "─".repeat(LABEL_LIMIT + 2)),
        ],
        "the popup holding the label, drawn under the highlighted row"
    );
    assert_eq!(footer(&mut app), "enter: save, esc: back", "the keys the field's");
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && !app.boxes.is_empty(), "esc closes the popup");
    assert_eq!(tree_box(&mut app).1[1], "❯   [startQ] user: first question", "and keeps the label");
    assert_eq!(saved_label(&id, &turns[0]).as_deref(), Some("startQ"));
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    app.paste("  opening ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question", "new text replaces it");
    assert_eq!(saved_label(&id, &turns[0]).as_deref(), Some("opening"));
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, &"x".repeat(LABEL_LIMIT));
    let buffer = draw(&mut app, 200, 30);
    let longest = format!("│ {} │", "x".repeat(LABEL_LIMIT));
    assert!(
        row(&buffer, row_of(&buffer, "│ xxx")).contains(&longest),
        "the field exactly as wide as the longest label:\n{}",
        rows(&buffer).join("\n")
    );
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Enter]);
    let too_long = format!("Label is {} characters; at most {LABEL_LIMIT} are allowed.", LABEL_LIMIT + 1);
    assert_eq!(refused(&mut app), Some(too_long), "too long, the popup open");
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ Label is {}", LABEL_LIMIT + 1));
    assert!(row(&buffer, at - 1).contains("│ x "), "under the field's wrapped last x:\n{}", rows(&buffer).join("\n"));
    assert_eq!(fg_at(&buffer, column_of(&row(&buffer, at), "Label is"), at), P.error);
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question");
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   user: first question", "blank text clears the label");
    assert_eq!(saved_label(&id, &turns[0]), None, "from the saved chat too");
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    let buffer = draw(&mut app, 80, 16);
    let (content, below) = app.box_content();
    let shown = |from: u16, to: u16| -> Vec<String> {
        (from..to).map(|y| cells(&buffer, y, below.x, below.right()).trim_end().to_owned()).collect()
    };
    assert_eq!(
        shown(below.y, below.bottom()),
        ["─".repeat(usize::from(below.width)), "enter: save, esc: back".to_owned()],
        "a popup on the last row never covers the footer"
    );
    assert_eq!(
        (shown(content.y, content.bottom()).iter())
            .filter_map(|row| row.trim_start().chars().next())
            .collect::<String>(),
        "Ac╭│╰❯",
        "it opens above its row, beneath the tab bar"
    );
    let buffer = draw(&mut app, 60, 16);
    let content = app.box_content().0;
    assert!(usize::from(content.width) < LABEL_LIMIT, "{content:?}");
    let border = (content.y..content.bottom())
        .map(|y| cells(&buffer, y, content.x, content.right()).trim().to_owned())
        .find(|row| row.contains('╭'))
        .unwrap();
    assert_eq!(width(&border), usize::from(content.width), "narrowed to a window that cannot hold it");
}

#[test]
fn a_tree_fork_opens_the_path_through_the_turn() {
    let (mut app, _events) = start("tree-fork");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home]);
    ctrl(&mut app, 'f');
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))), "the box stays open on the root row");
    assert!(shown_chat(&app).id == id && take_report(&mut app).is_none(), "nothing forked on the root row");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    ctrl(&mut app, 'f');
    assert!(app.boxes.is_empty(), "a fork closes the box");
    opened(&mut app);
    assert_ne!(shown_chat(&app).id, id);
    assert_eq!(
        transcript(&app),
        ["first question", "first answer", "other question"],
        "the copy, down through the highlighted turn"
    );
    assert_eq!(app.parked.len(), 1, "the original left open");
    assert_eq!(app.parked[0].0.id, id);
}

#[test]
fn a_narrow_tree_cuts_a_row_of_wide_clusters_within_its_width() {
    let (mut app, _events) = start("tree-cluster");
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, &"\u{2665}\u{FE0F}".repeat(20));
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    let rows = box_at(&mut app, 30, 20).1;
    let row = rows.iter().find(|row| row.contains("user:")).unwrap();
    assert!(row.ends_with('…'), "{row:?}");
}

#[test]
fn the_tree_lays_out_once_a_change_and_draws_only_its_window() {
    let (mut app, _events) = start("tree-cost");
    let id = app.runtime.create_chat(None);
    add_long_turns(&app, &id, 0..200);
    add_user_turn(&app, &id, &format!("{}late\n\n  words", " ".repeat(2000)));
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    let costs = |app: &mut App, keys: &[KeyCode]| {
        let (laid, drawn) = (LAID_TREES.with(Cell::get), DRAWN_ROWS.with(Cell::get));
        press(app, keys);
        let rows = tree_box(app).1;
        (LAID_TREES.with(Cell::get) - laid, DRAWN_ROWS.with(Cell::get) - drawn, rows)
    };
    let (laid, drawn, rows) = costs(&mut app, &[]);
    assert_eq!((laid, drawn), (0, rows.len()), "a frame draws its window from the rows it kept");
    assert_eq!(rows.last().unwrap(), "❯   user: late words", "an excerpt collapses its space");
    assert_eq!(costs(&mut app, &[KeyCode::Up]).1, 0, "a frame of the same window draws no row");
    let (laid, drawn, rows) = costs(&mut app, &[KeyCode::PageUp, KeyCode::Home]);
    assert_eq!((laid, drawn), (0, rows.len()), "moving the cursor lays out nothing, a moved window draws its rows");
    let lowered = LOWERED_TEXTS.with(Cell::get);
    assert_eq!(costs(&mut app, &[KeyCode::Char('z')]).0, 1, "a search letter lays out once");
    assert_eq!(LOWERED_TEXTS.with(Cell::get) - lowered, 201, "the first one lowercases each turn's text");
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab]);
    type_text(&mut app, "late");
    assert_eq!(tree_box(&mut app).1.last().unwrap(), "❯   user: late words", "the next search finds its turn");
    assert_eq!(
        LOWERED_TEXTS.with(Cell::get) - lowered,
        201,
        "a cleared search and another view keep the lowercased text"
    );
}

#[test]
fn a_search_shows_its_text_at_once_and_its_rows_when_its_worker_answers() {
    let (mut app, _events) = start("tree-searching");
    let (id, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    let landed = |app: &mut App| {
        wait_until(app, |app| !matches!(app.boxes.last(), Some(Surface::Tree(tree)) if tree.searching()))
    };
    let hold = Arc::clone(&tree(&mut app).hold);
    type_text(&mut app, "zzz");
    let nothing = draw(&mut app, 120, 30);
    press(&mut app, &[KeyCode::Esc, KeyCode::End]);
    let counted = || (LAID_TREES.with(Cell::get), LOWERED_TEXTS.with(Cell::get));
    let before = counted();
    let held = hold.lock().unwrap();
    type_text(&mut app, "answer");
    assert_eq!(tree_box(&mut app).1, ["🔍 answer", "  (searching…)"], "the text at once, one line for the rows");
    let buffer = draw(&mut app, 120, 30);
    let (y, line) = (row_of(&buffer, "(searching…)"), row_of(&nothing, "(nothing here says"));
    let x = column_of(&row(&buffer, y), "(searching…)");
    assert_eq!((x, y), (column_of(&row(&nothing, line), "(nothing"), line), "where the nothing-here line sits");
    assert_eq!(fg_at(&buffer, x, y), fg_at(&nothing, x, line), "muted as it is");
    assert_eq!(counted(), before, "nothing searched on the TUI's thread");
    press(&mut app, &[KeyCode::Up, KeyCode::Enter]);
    ctrl(&mut app, 'f');
    ctrl(&mut app, 'l');
    assert!(tree(&mut app).searching() && popup(&app).is_none(), "a key on a row has no row to act on");
    assert_eq!(shown_chat(&app).id, id);
    drop(held);
    landed(&mut app);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "🔍 answer",
            "    assistant: first answer",
            "    assistant: second answer",
            "    assistant: second answer again",
            "❯   assistant: other answer",
        ],
        "every row together, the highlight on the row it was on"
    );
    assert_eq!(counted(), (before.0 + 1, before.1), "one layout for the six letters, the lowercased text kept");
    press(&mut app, &[KeyCode::Esc]);

    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    press(&mut app, &[KeyCode::Backspace; 5]);
    type_text(&mut app, "other");
    drop(held);
    landed(&mut app);
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 other", "    user: other question", "❯   assistant: other answer"],
        "retyped, only the last search lands"
    );
    press(&mut app, &[KeyCode::Esc]);

    let held = hold.lock().unwrap();
    type_text(&mut app, "xfirst");
    press(&mut app, &[KeyCode::Home, KeyCode::Delete]);
    assert_eq!(tree_box(&mut app).1, ["🔍 first", "  (searching…)"], "an edit at the start searches again");
    drop(held);
    landed(&mut app);
    assert_eq!(
        tree_box(&mut app).1[1..],
        ["❯   user: first question", "    assistant: first answer"],
        "only the edited search lands"
    );
    press(&mut app, &[KeyCode::Right]);
    assert!(!tree(&mut app).searching() && search_row(&mut app, 120) == "🔍 f|irst", "a move searches nothing");
    press(&mut app, &[KeyCode::Esc, KeyCode::End]);

    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!tree(&mut app).searching(), "esc ends the search at once");
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "and brings the tree back");
    let dropped = DROPPED_SEARCHES.with(Cell::get);
    drop(held);
    wait_until(&mut app, |_| DROPPED_SEARCHES.with(Cell::get) > dropped);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "cleared, its result arrives and is dropped");

    let held = hold.lock().unwrap();
    type_text(&mut app, "second");
    press(&mut app, &[KeyCode::Tab]);
    assert!(tree(&mut app).view == TreeView::ActiveBranch && tree(&mut app).searching(), "tab restarts it");
    drop(held);
    landed(&mut app);
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 second", "  (nothing here says \"second\" — esc clears it)"],
        "searched in the view tab switched to"
    );
    press(&mut app, &[KeyCode::Esc, KeyCode::Tab]);

    let held = hold.lock().unwrap();
    type_text(&mut app, "fourth");
    add_user_turn(&app, &id, "fourth question");
    app.refresh();
    drop(held);
    landed(&mut app);
    assert_eq!(
        tree_box(&mut app).1,
        ["🔍 fourth", "❯   user: fourth question"],
        "refreshed, the refreshed tree's rows"
    );
    press(&mut app, &[KeyCode::Esc]);

    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    app.perform(Action::SwitchLeaf(Some(turns[6].clone())));
    assert!(app.boxes.is_empty(), "the tree closed while it searched");
    let dropped = DROPPED_SEARCHES.with(Cell::get);
    drop(held);
    wait_until(&mut app, |_| DROPPED_SEARCHES.with(Cell::get) > dropped);
    assert!(app.boxes.is_empty(), "its result arrives and is dropped");
    command(&mut app, "/tree");
    assert!(tree(&mut app).search.is_empty() && !tree(&mut app).searching(), "nothing carried into the next tree");

    let (mut app, events) = start("tree-searching-strays");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree");
    let dropped = DROPPED_SEARCHES.with(Cell::get);
    let stray = |request| StreamEvent::Answered { request, answer: Answer::Worked(Worked(Box::new(()))) };
    for error in [Error::ChatNotLoaded, Error::ApiKeyRequired] {
        events.send(StreamEvent::RefreshFailed { chat_id: id.clone(), error }).unwrap();
        events.send(stray(0)).unwrap();
    }
    type_text(&mut app, "first");
    assert_eq!(tree_box(&mut app).1[1..], ["❯   user: first question", "    assistant: first answer"]);
    assert_eq!(
        (app.notice.clone(), DROPPED_SEARCHES.with(Cell::get) - dropped),
        (None, 0),
        "the events that came while it waited are not handled inside the key"
    );
    app.drain_events();
    assert_eq!(DROPPED_SEARCHES.with(Cell::get) - dropped, 2, "none lost");
    assert_eq!(
        app.notice,
        Some(Report::Failure(Error::ApiKeyRequired.to_string())),
        "but after it, both in the order they came"
    );
}

#[test]
fn a_search_finds_its_words_in_order_and_a_capital_only_as_typed() {
    let (mut app, _events) = start("tree-search");
    let id = app.runtime.create_chat(None);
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
        ("hey Drinking", &["(nothing here says \"hey Drinking\" — esc clears it)"], "and nothing without it"),
        ("x Tail", &[tail], "a letter whose lowercase is another length keeps the words' places"),
    ] {
        type_text(&mut app, search);
        let rows = tree_box(&mut app).1;
        let rows: Vec<&str> = rows[1..].iter().map(|row| row.trim_start_matches(['❯', ' '])).collect();
        assert_eq!(rows, found, "{why}");
        press(&mut app, &[KeyCode::Esc]);
    }
}

#[test]
fn the_tree_opens_and_closes_by_command_esc_and_switch() {
    let (mut app, _events) = start("tree-ways");
    command(&mut app, "/tree");
    assert_eq!(refused(&mut app).as_deref(), Some(NO_CHAT));
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "no chat, no tree");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree now");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /tree"));
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "draft");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "not with text in the composer");
    clear(&mut app);
    press(&mut app, &[KeyCode::Esc]);
    assert!(matches!(app.boxes.last(), Some(Surface::Tree(_))), "esc on an empty composer");
    press(&mut app, &[KeyCode::Tab, KeyCode::Home, KeyCode::Right]);
    type_text(&mut app, "q");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!app.boxes.is_empty(), "the first esc clears the search");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "the second closes");
    command(&mut app, "/tree");
    let opened = tree(&mut app);
    assert_eq!((opened.view, opened.search.text()), (TreeView::ActiveBranch, ""), "the view it closed on");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/close");
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    assert_eq!(tree(&mut app).view, TreeView::ActiveBranch, "the chat remembers it");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes");
}
