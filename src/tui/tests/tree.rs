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
    assert_eq!(
        tree_box(&mut app).1.last().unwrap(),
        "❯ ▶ assistant: first answer",
        "the leaf a fork, folded, nothing below it"
    );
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
        (&[KeyCode::BackTab], View(TreeViewKind::ActiveBranch), "shift+tab toggles too"),
        (&[KeyCode::BackTab], View(TreeViewKind::All), "and back"),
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
    let (title, (window, below)) = (app.box_areas().1, app.box_content());
    let row = |y: u16| cells(&buffer, y, title.x, title.right()).trim_end().to_owned();
    assert_eq!(
        [row(title.y), row(window.y), row(window.y + 1), row(below.bottom() - 1)],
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
fn the_footer_notes_the_highlighted_row_s_times_swipes_and_model() {
    let (mut app, _events) = start("tree-note");
    let id = app.runtime.create_chat(None);
    let at = |text: &str| {
        ashyo::chat::Timestamp::from_jiff(format!("2026-10-02T{text}Z").parse::<jiff::Timestamp>().unwrap()).unwrap()
    };
    add_turn(&app, &id, |chat| {
        let mut message = HumanMessage::new(chat, &Config::default(), "question".to_owned());
        (message.time_created, message.time_modified) = (at("03:24:07"), Some(at("04:00:00")));
        Message::Human(message)
    });
    let added = app.runtime.with_chat(&id, |chat| {
        let reply = |created: &str, model: Option<&str>| {
            let mut message = ModelMessage::new(chat, &Config::default());
            (message.time_created, message.provider) = (at(created), Some("KoboldCPP".into()));
            message.model = model.map(Arc::from);
            Message::Model(Box::new(message))
        };
        let mut swiped = Turn::new(reply("05:00:00", Some("tiny")));
        swiped.append_item(reply("06:00:00", Some("tiny")));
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
            format!("Created {} · swipe 2/2 · KoboldCPP · tiny", time("06:00:00")),
            format!("Created {}", time("07:00:00")),
        ],
        "the chat's creation, then the shown message's times, swipe and model, the model only beside its provider"
    );
    type_text(&mut app, "zzz");
    assert_eq!(footer_rows(&mut app).len(), 2, "no row, no note");
}

#[test]
fn a_switch_from_the_tree_makes_the_turn_the_leaf() {
    let (mut app, _events) = start("tree-switch");
    let (id, turns) = forked_chat(&mut app);
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Esc, KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "a switch closes the box");
    assert_eq!(transcript(&app), ["first question", "first answer"], "the path ends at the reply");
    let place = (shown_chat(&app).marked(), shown_transcript(&app).pinned);
    assert_eq!(place, (Some(1), true), "with the transcript focused, the mark on the newest");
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
    press(&mut app, &[KeyCode::Right, KeyCode::End, KeyCode::Enter, KeyCode::Home, KeyCode::Enter]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes[..], [Surface::Tree(_)]), "a switch, a restart and a label do nothing mid-reply");
    let chat = app.runtime.open_chat(&id).unwrap();
    assert_eq!(chat.leaf(), Some(turns[0]));
    assert!(chat.turns.iter().all(|turn| turn.label.is_none()));
    assert_eq!(transcript(&app), ["first question"]);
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
    command(&mut app, "/tree");
    assert_eq!(tree_box(&mut app).1, ["  ▶ chat", "❯   assistant: Hi."], "the root a fork, its glyph on the chat row");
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
    press(&mut app, &[KeyCode::Esc]);
    assert!(popup(&app).is_none() && !app.boxes.is_empty(), "esc closes the popup");
    assert_eq!(tree_box(&mut app).1[1], "❯   [startQ] user: first question", "and keeps the label");
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    app.paste("  opening ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question", "new text replaces it");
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
    assert!(refused(&mut app).is_some(), "too long, the popup open");
    let buffer = draw(&mut app, 120, 30);
    let at = row_of(&buffer, &format!("│ Label is {}", LABEL_LIMIT + 1));
    assert!(row(&buffer, at - 1).contains("│ x "), "under the field's wrapped last x:\n{}", rows(&buffer).join("\n"));
    press(&mut app, &[KeyCode::Esc]);
    assert_eq!(tree_box(&mut app).1[1], "❯   [opening] user: first question");
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'a');
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[1], "❯   user: first question", "blank text clears the label");
    press(&mut app, &[KeyCode::End]);
    ctrl(&mut app, 'l');
    let buffer = draw(&mut app, 80, 19);
    let (content, below) = app.box_content();
    let shown = |from: u16, to: u16| -> Vec<String> {
        (from..to).map(|y| cells(&buffer, y, below.x, below.right()).trim_end().to_owned()).collect()
    };
    let created = app.runtime.turn_view(&id, turns[6]).unwrap().active().unwrap().time_created();
    assert_eq!(
        shown(below.y, below.bottom()),
        [
            "─".repeat(usize::from(below.width)),
            format!("Created {}", format::time(created)),
            "enter: save, esc: back".to_owned()
        ],
        "a popup on the last row never covers the footer, its row's note kept"
    );
    assert_eq!(fg_at(&buffer, below.x, below.y + 1), P.text, "the note in plain text");
    assert_eq!(
        (shown(content.y, content.bottom()).iter())
            .filter_map(|row| row.trim_start().chars().next())
            .collect::<String>(),
        "Ac╭│╰❯",
        "it opens above its row, beneath the tab bar"
    );
    let buffer = draw(&mut app, 60, 19);
    let content = app.box_content().0;
    assert!(usize::from(content.width) < LABEL_LIMIT, "{content:?}");
    let border = (content.y..content.bottom())
        .map(|y| cells(&buffer, y, content.x, content.right()).trim().to_owned())
        .find(|row| row.contains('╭'))
        .unwrap();
    assert_eq!(width(&border), usize::from(content.width), "narrowed to a window that cannot hold it");
}

#[test]
fn a_label_on_a_row_read_through_a_link_keeps_the_highlight_on_its_row() {
    let (mut app, _events) = start("tree-shared-label");
    let id = app.runtime.create_chat(None);
    let first = add_user_turn(&app, &id, "first question").id;
    add_model_turn(&app, &id, "first answer", "");
    add_user_turn(&app, &id, "second question");
    app.runtime.branch(&id, &ashyo::runtime::Branching::Delete(vec![first])).unwrap();
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Home, KeyCode::Right, KeyCode::End, KeyCode::Up]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(
        tree_box(&mut app).1,
        [
            "  ▼ chat",
            "    ├─ user: first question",
            "    │  assistant: first answer",
            "    │  user: second question",
            "❯   [kept] assistant: first answer",
            "    user: second question",
        ],
        "the shared turn under each branch, the label on the active branch's own copy, highlighted"
    );
    press(&mut app, &[KeyCode::Up]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "theirs");
    press(&mut app, &[KeyCode::Enter]);
    let path: Vec<Uuid> = app.runtime.with_chat(&id, |chat| chat.path().iter().map(|turn| turn.id).collect()).unwrap();
    let shown: Vec<Uuid> = shown_chat(&app).turns.iter().map(|turn| turn.id).collect();
    assert_eq!(shown, path, "a label on the other branch's turn renames the active branch's copy of it as it was");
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
    assert_eq!(app.parked[0].chat.id, id);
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
    let viewed = VIEWED_TREES.with(Cell::get);
    press(&mut app, &[KeyCode::Tab, KeyCode::BackTab]);
    assert_eq!(VIEWED_TREES.with(Cell::get), viewed, "a view switch asks the runtime for no tree");
    let lowered = LOWERED_TEXTS.with(Cell::get);
    press(&mut app, &[KeyCode::Char('z')]);
    assert_eq!(LOWERED_TEXTS.with(Cell::get) - lowered, 201, "the first one lowercases each turn's text");
}

#[test]
fn a_search_shows_its_text_at_once_and_its_rows_when_its_worker_answers() {
    let (mut app, _events) = start("tree-searching");
    let (id, _) = forked_chat(&mut app);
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
    let stopped = Arc::clone(&tree(&mut app).stopped);
    wait_until(&mut app, |_| stopped.load(std::sync::atomic::Ordering::SeqCst) == 5);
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
    press(&mut app, &[KeyCode::Right]);
    assert!(!tree(&mut app).searching() && search_row(&mut app, 120) == "🔍 f|irst", "a move searches nothing");
    press(&mut app, &[KeyCode::Esc, KeyCode::End]);

    let (mut app, _events) = start("tree-searching-cleared");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree");
    let (hold, stopped) = (Arc::clone(&tree(&mut app).hold), Arc::clone(&tree(&mut app).stopped));
    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    press(&mut app, &[KeyCode::Esc]);
    assert!(!tree(&mut app).searching(), "esc ends the search at once");
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "and brings the tree back");
    drop(held);
    settle(&mut app);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS, "cleared, its result arrives and is dropped");
    assert_eq!(stopped.load(std::sync::atomic::Ordering::SeqCst), 5, "every search stopped before its rows");

    let held = hold.lock().unwrap();
    type_text(&mut app, "second");
    press(&mut app, &[KeyCode::Tab]);
    assert!(tree(&mut app).view == TreeViewKind::ActiveBranch && tree(&mut app).searching(), "tab restarts it");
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
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    let held = hold.lock().unwrap();
    add_user_turn(&app, &id, "fifth question");
    app.refresh();
    assert_eq!(
        tree_box(&mut app).1[..3],
        ["🔍 fourth".to_owned(), "  (searching…)".to_owned(), format!("  ╭─ Label {}╮", "─".repeat(LABEL_LIMIT - 6))],
        "the popup stays drawn while the refreshed tree searches"
    );
    press(&mut app, &[KeyCode::Enter]);
    assert!(popup(&app).is_none(), "enter with no row shown still labels");
    drop(held);
    landed(&mut app);
    assert_eq!(tree_box(&mut app).1[1..], ["❯   [kept] user: fourth question"], "the turn the popup was opened on");
    press(&mut app, &[KeyCode::Esc]);

    let (mut app, _events) = start("tree-searching-closed");
    let (_, turns) = forked_chat(&mut app);
    command(&mut app, "/tree");
    let (hold, stopped) = (Arc::clone(&tree(&mut app).hold), Arc::clone(&tree(&mut app).stopped));
    let held = hold.lock().unwrap();
    type_text(&mut app, "first");
    app.perform(Action::SwitchLeaf(Some(Spot::owned(turns[6]))));
    assert!(app.boxes.is_empty(), "the tree closed while it searched");
    drop(held);
    settle(&mut app);
    assert!(app.boxes.is_empty(), "its result arrives and is dropped");
    assert_eq!(stopped.load(std::sync::atomic::Ordering::SeqCst), 5, "every search stopped with the tree");
    command(&mut app, "/tree");
    assert!(tree(&mut app).search.is_empty() && !tree(&mut app).searching(), "nothing carried into the next tree");

    let (mut app, events) = start("tree-searching-strays");
    let (id, _) = forked_chat(&mut app);
    command(&mut app, "/tree");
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
    assert_eq!(
        (app.notice.clone(), unanswered(&app)),
        (None, 2),
        "the events that came while it waited are not handled inside the key"
    );
    app.drain_events();
    assert_eq!(unanswered(&app), 0, "none lost");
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
fn the_tree_opens_and_closes_by_command_esc_and_enter_on_the_leaf() {
    let (mut app, _events) = start("tree-ways");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "no chat, no tree");
    forked_chat(&mut app);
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
    assert_eq!((opened.view, opened.search.text()), (TreeViewKind::ActiveBranch, ""), "the view it closed on");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tree_box(&mut app).1, TREE_ROWS);
    press(&mut app, &[KeyCode::Esc]);
    set_live(&mut app, Generate::Send(String::new()));
    mark(&mut app, 0);
    draw(&mut app, 80, 12);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 2);
    let top = shown_transcript(&app).top;
    assert!(!shown_transcript(&app).pinned && top > 0);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty(), "enter on the leaf closes");
    assert_eq!(
        (
            shown_chat(&app).live.is_some(),
            shown_chat(&app).mark,
            shown_transcript(&app).top,
            shown_transcript(&app).pinned
        ),
        (true, Some(0), top, false),
        "and nothing else: no switch, the reply still live, the mark and the window where they were"
    );
}

#[test]
fn a_reopen_and_a_label_reuse_the_tree_s_view_and_lineage_while_its_shape_holds() {
    let (mut app, _events) = start("tree-kept");
    let (id, _) = forked_chat(&mut app);
    let counts = || (VIEWED_TREES.with(Cell::get), LINEAGES.with(Cell::get), LOWERED_TEXTS.with(Cell::get));
    command(&mut app, "/tree");
    let opened = counts();
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/tree");
    assert_eq!(counts(), opened, "an unchanged tree reopens on the view and the lineage it closed with");
    type_text(&mut app, "q");
    press(&mut app, &[KeyCode::Esc, KeyCode::End, KeyCode::Up]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(tree_box(&mut app).1[3], "❯   [kept] user: other question");
    type_text(&mut app, "q");
    assert_eq!(
        counts(),
        (opened.0 + 1, opened.1, opened.2 + 7),
        "a label asks for the changed view and keeps the lineage and the lowercased texts"
    );
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    add_user_turn(&app, &id, "third question");
    command(&mut app, "/tree");
    type_text(&mut app, "q");
    assert_eq!(
        counts(),
        (opened.0 + 2, opened.1 + 1, opened.2 + 15),
        "a new turn: a new view and lineage, and the texts lowercased again after the close"
    );
}

#[test]
fn a_search_lowercases_a_text_once_however_many_turns_and_branches_show_it() {
    let (mut app, _events) = start("tree-shared-texts");
    let id = app.runtime.create_chat(None);
    let first = add_user_turn(&app, &id, "first question").id;
    add_model_turn(&app, &id, "first answer", "");
    add_user_turn(&app, &id, "second question");
    app.runtime.branch(&id, &ashyo::runtime::Branching::Delete(vec![first])).unwrap();
    open_chat(&mut app, &id);
    command(&mut app, "/tree");
    press(&mut app, &[KeyCode::End, KeyCode::Up]);
    ctrl(&mut app, 'l');
    type_text(&mut app, "kept");
    press(&mut app, &[KeyCode::Enter]);
    let lowered = LOWERED_TEXTS.with(Cell::get);
    type_text(&mut app, "answer");
    assert_eq!(
        tree_box(&mut app).1[1..],
        ["    assistant: first answer", "❯   [kept] assistant: first answer"],
        "the answer under each branch, its copy carrying the label"
    );
    let texts = app.runtime.with_chat(&id, |chat| chat.turns.iter().filter(|turn| turn.active().is_some()).count());
    assert_eq!(
        (texts.unwrap(), LOWERED_TEXTS.with(Cell::get) - lowered),
        (4, 4),
        "the three texts and the links' empty one, though four turns and five rows hold text"
    );
}
