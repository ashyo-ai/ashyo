use super::*;

#[test]
fn a_box_has_gos_border_padding_and_title() {
    let (mut app, _events) = start();
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let accent = palette(ColorScheme::AshyoDark).border_accent;
    saved_chat(&app, "Chat 0");
    command(&mut app, "/chat");
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))));
    let buffer = draw(&mut app, 80, 24);
    let (border, title, window) = app.box_areas();
    assert_eq!((border.x, border.y, border.width, border.height), (11, 1, 58, 18), "a row above, the notice row below");
    assert_eq!((buffer[(11, 1)].symbol(), buffer[(68, 1)].symbol(), buffer[(11, 18)].symbol()), ("╭", "╮", "╰"));
    assert_eq!(fg_at(&buffer, 11, 1), accent);
    assert_eq!(buffer[(10, 10)].symbol(), " ", "a cell outside the border");
    assert_eq!(buffer[(12, 10)].symbol(), " ", "a cell of padding inside it");
    assert_eq!((title.x, title.y, window.y), (13, 2, 4));
    assert_eq!(cells(&buffer, 2, 11, 69), format!("│ Chats — Modified ↓{}│", " ".repeat(37)), "title: the box's name");
    assert!(buffer[(13, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(cells(&buffer, 3, 11, 69), format!("├{}┤", "─".repeat(56)), "a titlebar line under the title");
    assert!((11..69).all(|x| fg_at(&buffer, x, 3) == accent), "in the border's color");
    assert!(row(&buffer, 4).contains("Chat "));
    let (content, below) = app.box_content();
    assert_eq!((content.bottom(), below.y, below.bottom()), (window.bottom() - 2, content.bottom(), window.bottom()));
    assert_eq!(
        [cells(&buffer, below.y, window.x, window.right()), cells(&buffer, below.y + 1, window.x, window.right())],
        ["─".repeat(54), format!("enter: open, alt+i: import, tab: actions, esc: close{}", " ".repeat(2))],
        "a two-row footer: its rule and its keys"
    );
    assert_eq!((fg_at(&buffer, window.x, below.y), fg_at(&buffer, window.x, below.y + 1)), (P.border, P.muted));
    click(&mut app, 1, 1);
    assert!(!app.boxes.is_empty(), "a click outside the box does nothing");
    let buffer = draw(&mut app, 200, 200);
    let (border, title, _) = app.box_areas();
    assert_eq!(cells(&buffer, title.y, border.x, border.right()).trim_end_matches(['│', ' ']), "│ Chats — Modified ↓");
    type_text(&mut app, "q");
    assert!(composer(&app).is_empty(), "the box owns every key");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn a_popup_is_shifted_capped_and_scrolled_to_fit_its_container() {
    let area = Rect::new(0, 0, 40, 10);
    let mut menu = Popup::menu(["Details", "Rename", "Export"].map(str::to_owned).to_vec());
    let drawn = |menu: &mut Popup| -> Vec<String> {
        let room = Rect { height: 8, ..area };
        let mut buffer = Buffer::empty(room);
        menu.draw(&mut buffer, room, (2, 3));
        rows(&buffer)[4..8].to_vec()
    };
    assert_eq!(
        drawn(&mut menu),
        ["  ╭─────────────╮", "  │ ❯ Details █ │", "  │   Rename  │ │", "  ╰─────────────╯"],
        "capped in height to the room below, the bar widening it"
    );
    menu.handle_key(KeyEvent::from(KeyCode::Up));
    assert_eq!(drawn(&mut menu)[1..3], ["  │   Rename  │ │", "  │ ❯ Export  █ │"], "scrolls to keep highlight in view");
    let detail = Some("Gone for good, every one of them.".to_owned());
    let mut question = Popup::confirm("Delete everything?", detail);
    let mut buffer = Buffer::empty(area);
    question.draw(&mut buffer, area, (36, 0));
    assert_eq!(
        rows(&buffer)[1..6],
        [
            "                    ╭─ Delete everyt… ─╮",
            "                    │ Gone for good,   │",
            "                    │ every one of th… │",
            "                    │ ❯ Keep           │",
            "                    │   Delete         │",
        ],
        "shifted left inside the container, its title and detail cut"
    );
    assert_eq!((fg_at(&buffer, 22, 2), buffer[(23, 1)].modifier), (P.muted, Modifier::BOLD));
    let mut buffer = Buffer::empty(Rect { height: 4, ..area });
    question.draw(&mut buffer, Rect { height: 4, ..area }, (36, 1));
    assert_eq!(
        rows(&buffer)[1..],
        [
            "                    ╭─ Delete everyt… ─╮",
            "                    │ ❯ Keep         █ │",
            "                    ╰──────────────────╯"
        ],
        "with no room on either side it covers the anchor row, the detail giving way first"
    );
}

#[test]
fn each_request_returns_at_once_and_answers_in_its_surface() {
    let (mut app, _events) = start();
    let held = Gate::default();
    app.list_models = held_listing(&held);
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    alt(&mut app, 'm');
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!((row(&buffer, top), fg_at(&buffer, 2, top)), ("  Loading models…".to_owned(), P.muted), "loading row");
    type_text(&mut app, "model-");
    assert_eq!(composer(&app), "model-", "keys are taken meanwhile");
    held.open();
    assert_eq!(dock_values(&mut app), ["test/model-1", "test/model-3"], "rows replace it, narrowed by what was typed");

    let (mut app, _events) = start();
    let held = Gate::default();
    app.list_models = held_listing(&held);
    let gate = Gate::default();
    let providers = gate.clone();
    app.list_model_providers = Arc::new(move |_, _| {
        providers.wait();
        Ok(listed_providers())
    });
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Model");
    assert_shows(&mut app, "Loading models…");
    type_text(&mut app, "three");
    held.open();
    assert_eq!(list_labels(&mut app), ["Model Three •"], "the models replace it, narrowed by what was typed");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    open_row(&mut app, "Model providers");
    assert_shows(&mut app, "Loading…");
    assert_hides(&mut app, NOTHING_TO_ADD);
    gate.open();
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);

    let (mut app, _events) = start();
    routes().route(KOBOLDCPP, koboldcpp_backend);
    new_chat(&mut app);
    connect(&mut app);
    open_settings(&mut app, Category::Connection);
    open_row(&mut app, "Connection");
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        ("Connecting".to_owned(), Some(P.warning))
    );
    press(&mut app, &[KeyCode::Up]);
    assert_ne!(board(&mut app).current().unwrap().label, "Connection", "keys are taken meanwhile");
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");

    let (mut app, _events) = start();
    routes().route(KOBOLDCPP, koboldcpp_backend);
    let id = new_chat(&mut app);
    connect(&mut app);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspect");
    submit(&mut app, "Hi");
    let buffer = draw(&mut app, 120, 40);
    let (_, title, window) = app.box_areas();
    assert_eq!(cells(&buffer, title.y, title.x, title.right()).trim_end(), "Prompt inspector");
    assert_eq!(footer(&mut app), "esc: cancel", "no protocol while it loads");
    assert_eq!(cells(&buffer, window.y, window.x, window.right()).trim_end(), "Loading…", "the loading row");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.live().is_none(), "enter sends nothing before the prompt is there");
    settle(&mut app);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector stays up") };
    let artifact = &inspector.preview.as_ref().unwrap().prompt.artifact;
    assert!(artifact.contains("Hi"), "{artifact:?}");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.live().is_some(), "enter sends once it is there");

    let (mut app, _events) = start();
    let id = chat_with_turns(&mut app, 3);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "message 1")]));
    new_chat(&mut app);
    settle(&mut app);
    let Session { chat: parked, .. } = app.parked.iter().find(|session| session.chat.id == id).unwrap();
    let said: Vec<&str> = (parked.turns.iter()).filter_map(|turn| Some(turn.active()?.content.as_str())).collect();
    assert_eq!((said, parked.pending.is_none()), (vec!["message 0", "message 2"], true), "a delete lands once parked");

    let (mut app, _events) = start();
    let gate = Gate::default();
    let held = gate.clone();
    routes().route(KOBOLDCPP, move |path, body| {
        held.wait();
        koboldcpp_backend(path, body)
    });
    let id = new_chat(&mut app);
    connect(&mut app);
    command(&mut app, "/rename Tea");
    command(&mut app, "/close");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.chat().is_none(), "the picker goes down at once");
    assert_shows(&mut app, "Opening Tea…");
    for text in ["hello", "/close", "/tree"] {
        replace(&mut app, text);
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.notice, Some(Report::Failure(OPENING.to_owned())), "{text}");
        assert_eq!(composer(&app), text, "{text}: the typed text stays");
    }
    app.runtime.flush();
    app.wait(Until::Opened(&id));
    let size = |app: &App| app.chat().and_then(|chat| chat.status.usage).and_then(|usage| usage.size);
    assert!(shown_chat(&app).id == id && size(&app).is_none());
    assert_eq!(composer(&app), "/tree", "opened, what was typed is still there");
    type_text(&mut app, "!");
    assert_eq!(composer(&app), "/tree!", "keys are taken meanwhile");
    app.composer.take();
    gate.open();
    wait_until(&mut app, |app| size(app) == Some(13312));
    app.perform(Action::OpenChat(id.clone()));
    assert!(app.opening.is_empty() && shown_chat(&app).id == id, "the chat shown opens at once");
    let garden = saved_chat(&app, "Garden");
    open_chat(&mut app, &garden);
    app.perform(Action::OpenChat(id.clone()));
    assert!(app.opening.is_empty() && shown_chat(&app).id == id, "a parked chat opens at once");

    let gone = saved_chat(&app, "Gone");
    app.runtime.delete_chat(&gone).unwrap();
    app.perform(Action::OpenChat(gone));
    opened(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Chat not found."));
    assert_eq!(shown_chat(&app).id, id, "a failed open leaves the chat shown before it");

    let held = |app: &App, id: &str| open_chats_named(app, id);
    let twice = saved_chat(&app, "Twice");
    app.perform(Action::OpenChat(twice.clone()));
    app.perform(Action::OpenChat(garden.clone()));
    app.perform(Action::OpenChat(twice.clone()));
    assert_eq!(app.opening.iter().filter(|(id, _)| *id == twice).count(), 1, "a chat opening is not loaded again");
    assert_shows(&mut app, "Opening Twice…");
    opened(&mut app);
    assert_eq!(shown_chat(&app).id, twice, "picked again, it is the newest pick");
    assert_eq!(held(&app, &twice), 1, "never two chats for one id");

    let doomed = saved_chat(&app, "Doomed");
    app.perform(Action::OpenChat(doomed.clone()));
    app.perform(Action::DeleteChat(doomed.clone()));
    assert!(app.opening.is_empty() && shown_chat(&app).id == twice, "the delete forgets the open");
    quiet(&mut app);
    assert_eq!(held(&app, &doomed), 0, "its load lands nowhere");
    assert_eq!(take_report(&mut app), None, "and fails silently");
    assert!(matches!(app.runtime.chat_view(&doomed), Err(Error::ChatNotLoaded)), "nothing left in the runtime");

    let pending = saved_chat(&app, "Pending");
    app.perform(Action::OpenChat(pending));
    quit(&mut app);
    assert!(!app.opening.is_empty(), "the quit never waited for the load");

    let (mut app, _events) = start();
    command(&mut app, "/temp");
    open_chat(&mut app, "missing");
    assert!(app.chat().is_none() && matches!(app.boxes[..], [Surface::Picker(_)]), "with none parked, the picker");
}

#[test]
fn an_open_lands_by_the_picks_whatever_its_order_or_what_came_between() {
    let arrive = |app: &mut App, id: &str| {
        app.runtime.open_chat(id).unwrap();
        let view = Box::new(app.runtime.chat_view(id).unwrap());
        app.handle_event(StreamEvent::Opened { chat_id: id.to_owned(), view });
        wait_until(app, |app| app.quit || app.opening.iter().all(|(opening, _)| opening != id));
    };
    let pick = |app: &mut App, ids: &[&String]| {
        app.opening = ids.iter().map(|id| ((*id).clone(), String::new())).collect();
    };
    for (name, newest_first) in [("open-order-newest", true), ("open-order-oldest", false)] {
        let (mut app, _events) = start();
        let (older, newer) = (saved_chat(&app, "Older"), saved_chat(&app, "Newer"));
        pick(&mut app, &[&older, &newer]);
        let order = if newest_first { [&newer, &older] } else { [&older, &newer] };
        for id in order {
            arrive(&mut app, id);
        }
        assert_eq!(shown_chat(&app).id, newer, "{name}: the newest pick is shown");
        assert_eq!(app.parked.iter().map(|session| &session.chat.id).collect::<Vec<_>>(), [&older], "{name}");
    }

    let (mut app, _events) = start();
    let shown = new_chat(&mut app);
    pick(&mut app, &[&shown]);
    arrive(&mut app, &shown);
    assert!(open_chats_named(&app, &shown) == 1 && app.opening.is_empty(), "opened elsewhere, its load is dropped");
    let late = saved_chat(&app, "Late");
    pick(&mut app, &[&late]);
    command(&mut app, "/close");
    arrive(&mut app, &late);
    assert!(shown_chat(&app).id == late && open_chats_named(&app, &shown) == 0, "a close leaves the open to land");
    let later = saved_chat(&app, "Later");
    pick(&mut app, &[&later]);
    quit(&mut app);
    arrive(&mut app, &later);
    assert!(app.chat().is_none() && app.parked.is_empty(), "after a quit nothing lands");
}

#[test]
fn a_closed_surface_drops_its_answer_and_failures_are_reported() {
    let (mut app, events) = start();
    let held = Gate::default();
    app.list_models = held_listing(&held);
    let id = new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    alt(&mut app, 'm');
    let Some(Source::Loading(request)) = app.dock.as_ref().map(|dock| dock.source.clone()) else {
        panic!("the picker is loading")
    };
    press(&mut app, &[KeyCode::Esc]);
    let listed = vec![model("late/model", "Late", None)];
    events.send(StreamEvent::Answered { request, answer: ashyo::runtime::Answer::Models(listed) }).unwrap();
    app.drain_events();
    assert!(app.dock.is_none() && take_report(&mut app).is_none(), "an answer for a closed dock is dropped");
    held.open();
    app.list_models = Arc::new(|_, _| panic!("a listing panicked on purpose"));
    alt(&mut app, 'm');
    assert_eq!(failure(&mut app).as_deref(), Some("The model listing panicked."), "a worker panic is a failed listing");
    assert!(app.dock.is_none());
    assert_hides(&mut app, "Loading models…");
    command(&mut app, "/close");
    events.send(StreamEvent::Refreshed { chat_id: id.clone() }).unwrap();
    events.send(StreamEvent::RefreshFailed { chat_id: id.clone(), error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(take_report(&mut app), None, "nothing applied to a closed chat");
    press(&mut app, &[KeyCode::Esc]);
    let id = new_chat(&mut app);
    events.send(StreamEvent::RefreshFailed { chat_id: id, error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(
        failure(&mut app).as_deref(),
        Some(Error::ChatNotLoaded.to_string().as_str()),
        "a refresh that fails is reported on its chat"
    );

    let (mut app, events) = start();
    routes().route(KOBOLDCPP, koboldcpp_backend);
    let id = new_chat(&mut app);
    connect(&mut app);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspect");
    submit(&mut app, "Hi");
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens at once") };
    let request = inspector.loading.expect("loading");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && composer(&app) == "Hi", "esc closes it meanwhile, the text stays");
    events
        .send(StreamEvent::Answered {
            request,
            answer: Answer::Inspection(Box::new(Preview { prompt: synthetic_prompt(), draft: None })),
        })
        .unwrap();
    app.drain_events();
    assert!(app.boxes.is_empty(), "an answer for a closed inspector is dropped");
    settle(&mut app);
    routes().route(KOBOLDCPP, |path, body| {
        if path.ends_with("tokencount") { (200, r#"{"value":5000}"#.to_owned()) } else { koboldcpp_backend(path, body) }
    });
    let tiny = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(64))]));
    app.runtime.update_chat_settings(&id, &tiny).unwrap();
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Inspector(_))));
    let reported = failure(&mut app);
    assert!(app.boxes.is_empty() && reported.is_some(), "a failed inspection closes the inspector and is reported");
}

#[test]
fn a_box_popup_opens_under_its_row() {
    let (mut app, _events) = start();
    new_chat(&mut app);
    open_settings(&mut app, Category::Participants);
    select_row(&mut app, "Preset", 1);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 80, 30);
    let window = app.box_areas().2;
    let marker = (window.y..window.bottom())
        .flat_map(|y| (window.x..window.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| buffer[(x, y)].symbol() == "❯")
        .min_by_key(|&(x, _)| x);
    let (x, y) = marker.expect("the highlighted row's marker");
    assert!(row(&buffer, y).contains("Preset"), "{}", rows(&buffer).join("\n"));
    assert_eq!(buffer[(x + MARKER_WIDTH, y + 1)].symbol(), "╭", "under its text start:\n{}", rows(&buffer).join("\n"));
}

#[test]
fn the_picker_opens_chats_and_runs_their_actions() {
    let (mut app, _events) = launch_on(stepping());
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.focus == Focus::Composer, "up at start");
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 23).is_empty() && row(&buffer, 0).is_empty(), "with no chat only messages");
    assert_eq!(picker_box(&mut app).1[0], "  (no chats)");
    press(&mut app, &[KeyCode::Tab]);
    let empty = "alt+i: import, esc: close";
    assert!(popup(&app).is_none() && footer(&mut app) == empty, "an empty list has no actions and nothing to open");
    type_text(&mut app, "q");
    assert!(!app.quit, "the box owns the keys");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.chat().is_none() && !app.boxes.is_empty(), "enter with nothing matching creates nothing");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    for name in ["Tea party", "Picnic", "Garden tea"] {
        saved_chat(&app, name);
    }
    let id = app.runtime.create_chat(false);
    add_user_turn(&app, &id, "Shall we  have\ntea?");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    app.runtime.flush();
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["Tea party", "Garden tea", "Picnic", "Tea party"], "newest modified first");
    let (title, rows) = picker_box(&mut app);
    assert_eq!(
        (title.as_str(), footer(&mut app).as_str()),
        ("Chats — Modified ↓", "enter: open, alt+i: import, tab: actions, esc: close")
    );
    assert_eq!(rows[..3], ["❯ Tea party", "  Garden tea", "  Picnic"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.chat().is_none(), "the picker goes down at once, the chat still opening");
    opened(&mut app);
    assert!(
        shown_chat(&app).name == "Garden tea" && app.boxes.is_empty() && app.focus == Focus::Composer,
        "enter opens the highlighted chat and takes the picker down"
    );
    command(&mut app, "/new");
    let unnamed = shown_chat(&app).name.clone();
    command(&mut app, "/temp");
    let temporary = shown_chat(&app).id.clone();
    command(&mut app, "/chat");
    assert_eq!(
        picker_rows(&mut app)[..3],
        [unnamed.as_str(), "Garden tea", "─"],
        "the open chats pinned, the one shown last first, a temporary chat never listed"
    );
    assert!(picker(&mut app).rows().iter().all(|row| !matches!(row, Row::Chat(entry) if entry.id == temporary)));
    assert_eq!(picker_box(&mut app).1[2], format!("  {}", "─".repeat(82)));
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).cursor, 3, "the rule is stepped over");
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(picker(&mut app).cursor, 1);
    type_text(&mut app, "tea");
    assert_eq!(picker_rows(&mut app), ["Garden tea", "─", "Tea party", "Tea party"], "narrowed ignoring case");
    assert_eq!(picker(&mut app).chosen().unwrap().label, "Garden tea", "the highlight stays on its chat");
    assert_eq!(footer(&mut app), "enter: open, esc: clear");
    assert_eq!(search_row(&mut app, 120), "🔍 tea|", "the search, the cursor after it");
    assert_eq!(
        picker_box(&mut app).1[1..3],
        ["❯ Garden tea".to_owned(), format!("  {}", "─".repeat(82))],
        "the matches below"
    );
    type_text(&mut app, " x");
    assert!(picker_rows(&mut app).is_empty());
    assert_eq!(footer(&mut app), "esc: clear");
    let rows = picker_box(&mut app).1;
    assert_eq!(rows[1], "  No matches for \"tea x\".");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    assert_eq!(picker_rows(&mut app).len(), 4, "backspace widens");
    press(&mut app, &[KeyCode::Esc]);
    assert!(picker(&mut app).search.is_empty() && picker_rows(&mut app).len() == 6, "esc clears the text first");
    assert_eq!(picker_box(&mut app).1[0], format!("  {unnamed}"), "and the search row goes");
    type_text(&mut app, "picn");
    press(&mut app, &[KeyCode::Backspace]);
    ctrl(&mut app, 'z');
    assert_eq!(picker(&mut app).search.text(), "pic", "the search has no undo");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then closes");

    ctrl(&mut app, 's');
    ctrl(&mut app, 's');
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]), "ctrl+s leaves the picker open");
    press(&mut app, &[KeyCode::Tab]);
    let bare = "enter: open, alt+i: import, esc: close";
    assert!(popup(&app).is_none() && footer(&mut app) == bare, "a chat never saved has no actions");
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).chosen().unwrap().id, id, "past the rule");
    press(&mut app, &[KeyCode::Tab]);
    let acts = ["Details", "Rename", EXPORT, "Delete"].map(str::to_owned).to_vec();
    assert_eq!(asked(&app), (None, None, acts), "tab opens a menu");
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the menu's keys");
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).search.text(), "", "the menu owns the keys");
    let (cursor, offset) = (picker(&mut app).cursor, picker(&mut app).offset);
    mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    assert_eq!((picker(&mut app).cursor, picker(&mut app).offset), (cursor, offset), "the wheel does nothing");
    press(&mut app, &[KeyCode::Enter]);
    let rows = box_at(&mut app, 240, 30).1;
    assert_eq!(footer(&mut app), "esc: back");
    assert_eq!(rows[..2], ["Tea party", "Shall we have tea?"], "the name, then the excerpt");
    press(&mut app, &[KeyCode::Esc]);
    assert!(picker(&mut app).mode == Mode::Rows && picker(&mut app).chosen().unwrap().id == id, "esc returns to rows");
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete Tea party?", None);
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 6, "enter on keep keeps it");
    press(&mut app, &[KeyCode::Tab, KeyCode::Esc]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "esc closes the menu");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 5, "enter on delete deletes it");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/close");
    let doomed = saved_chat(&app, "Doomed");
    let shown = shown_chat(&app).id.clone();
    open_chat(&mut app, &doomed);
    add_user_turn(&app, &doomed, "Not saved yet");
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(
        picker_box(&mut app).1.contains(&"Turns:     1".to_owned())
            && app.runtime.list_chats().iter().find(|entry| entry.meta.id == doomed).unwrap().meta.turn_count == 0,
        "an open chat's details are its own, ahead of its last save"
    );
    press(&mut app, &[KeyCode::Esc]);
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(shown_chat(&app).id, shown, "the shown chat deleted, the one shown before it is shown");
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))), "the picker stays up");
    assert!(app.parked.iter().all(|session| session.chat.id != doomed));
    press(&mut app, &[KeyCode::Esc]);
    while app.chat().is_some() {
        command(&mut app, "/close");
    }
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.focus == Focus::Composer, "the last close opens it");

    let held = saved_chat(&app, "Held");
    open_chat(&mut app, &held);
    add_user_turn(&app, &held, "Hello.");
    command(&mut app, "/close");
    app.runtime.wait_idle();
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.runtime.saving() == [held.clone()]);
    app.tick();
    let buffer = draw(&mut app, 120, 30);
    let window = app.box_content().0;
    let y = row_of(&buffer, "Held");
    assert_eq!(
        cells(&buffer, y, window.x, window.right()),
        format!("❯ Held{}Saving…", " ".repeat(71)),
        "its change still unwritten, the row is noted saving"
    );
    assert_eq!(fg_at(&buffer, window.right() - 1, y), P.muted);
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(failure(&mut app).as_deref(), Some(SAVING), "a delete is refused");
    assert_eq!(picker_rows(&mut app)[0], "Held", "and the row stays");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.chat().is_none() && !app.opening.is_empty(), "an open still starts");
    app.runtime.flush();
    opened(&mut app);
    assert!(shown_chat(&app).id == held && transcript(&app) == ["Hello."], "and lands once the write is done");
    ctrl(&mut app, 's');
    app.tick();
    assert_hides(&mut app, "Saving…");
}

#[test]
fn the_details_start_every_value_one_space_after_the_widest_label() {
    let (mut app, _events) = launch_on(stepping());
    press(&mut app, &[KeyCode::Esc]);
    saved_chat(&app, "Tea party");
    ctrl(&mut app, 's');
    run_act(&mut app, "Details");
    let rows = picker_box(&mut app).1;
    let tags = [
        "Persona:   ",
        "Character: ",
        "Turns:     ",
        "Size:      ",
        "Path:      ",
        "Created:   ",
        "Modified:  ",
        "Duration:  ",
    ];
    for (row, tag) in rows[3..].iter().zip(tags) {
        let value = row.strip_prefix(tag).unwrap_or_else(|| panic!("{row:?} starts with {tag:?}"));
        assert!(!value.is_empty() && !value.starts_with(' '), "{row:?} has its value at the column");
    }
}

#[test]
fn rename_names_a_chat_open_or_on_disk_in_a_field_at_its_row() {
    let (mut app, _events) = launch_on(stepping());
    press(&mut app, &[KeyCode::Esc]);
    let garden = saved_chat(&app, "Garden");
    let tea = saved_chat(&app, "Tea party");
    saved_chat(&app, "Picnic");
    open_chat(&mut app, &garden);
    new_chat(&mut app);
    let default = shown_chat(&app).name.clone();
    ctrl(&mut app, 's');
    app.runtime.wait_idle();
    type_text(&mut app, "t");
    run_act(&mut app, "Rename");
    assert_eq!(
        (asked(&app), field_text(&app)),
        ((Some("Rename".to_owned()), None, vec![]), Some("Tea party".to_owned()))
    );
    backs_to_menu(&mut app, "Rename");
    let mark = logfile::mark();
    submit(&mut app, "  ");
    let renamed = logfile::infos_since(mark, &format!("Renamed chat {tea}"));
    assert!(picker(&mut app).mode == Mode::Rows && renamed.is_empty(), "unchanged, the field closes unwritten");
    run_act(&mut app, "Rename");
    erase(&mut app);
    submit(&mut app, " ");
    assert_eq!(refused(&mut app).as_deref(), Some("Chat name is required."));
    assert_eq!(field_text(&app).as_deref(), Some(" "), "the field stays open");
    submit(&mut app, "Iced  coffee");
    assert_eq!(picker_rows(&mut app), [default.as_str(), "Garden", "─", "Picnic", "Iced coffee"]);
    let picker = picker(&mut app);
    assert_eq!(
        (picker.chosen().unwrap().id.as_str(), picker.mode == Mode::Rows),
        (tea.as_str(), true),
        "in its place, the highlight on it and the search it left cleared"
    );
    press(&mut app, &[KeyCode::Up, KeyCode::Up]);
    run_act(&mut app, "Rename");
    erase(&mut app);
    submit(&mut app, "Rose garden");
    assert_eq!(picker_rows(&mut app)[1], "Rose garden");
    assert_eq!(app.parked[0].chat.name, "Rose garden", "the parked chat's own name");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    run_act(&mut app, "Rename");
    submit(&mut app, "s");
    assert_eq!(popup(&app).and_then(|popup| popup.error.as_deref()), Some(OPENING));
}

#[test]
fn alt_s_and_alt_angle_brackets_sort_the_chats_below_the_rule_and_save_the_choice() {
    let (mut app, _events) = launch_on(stepping());
    press(&mut app, &[KeyCode::Esc]);
    for name in ["beta", "Alpha", "gamma"] {
        saved_chat(&app, name);
    }
    new_chat(&mut app);
    let unnamed = shown_chat(&app).name.clone();
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), [unnamed.as_str(), "─", "gamma", "Alpha", "beta"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    for key in ['o', 't'] {
        ctrl(&mut app, key);
    }
    assert_eq!(picker_box(&mut app).0, "Chats — Modified ↓", "Ctrl+O and Ctrl+T sort nothing");
    for sort in ["Turns", "Duration", "Size", "Name"] {
        alt(&mut app, 's');
        assert_eq!(picker_box(&mut app).0, format!("Chats — {sort} ↓"));
    }
    for _ in 0..2 {
        alt(&mut app, '<');
        assert_eq!(picker_box(&mut app).0, "Chats — Name ↑", "set, not flipped");
    }
    assert_eq!(picker_rows(&mut app), [unnamed.as_str(), "─", "Alpha", "beta", "gamma"], "the open chat stays first");
    assert_eq!(picker(&mut app).chosen().unwrap().label, "Alpha", "the highlight stays on its chat");
    assert!(app.ui.chat_sort_by == ChatSortBy::DisplayName && app.ui.chat_sort_ascending, "saved");
    type_text(&mut app, "a");
    for key in ['s', 's', '>'] {
        alt(&mut app, key);
    }
    assert_eq!(picker_box(&mut app).0, "Chats — Modified ↓", "wrapped, even with a search typed");
    assert_eq!(picker_rows(&mut app), ["gamma", "Alpha", "beta"]);
    assert_eq!(picker(&mut app).search.text(), "a", "the search keeps its text");
    press(&mut app, &[KeyCode::Tab]);
    alt(&mut app, 's');
    assert_eq!(app.ui.chat_sort_by, ChatSortBy::TimeModified, "the keys sort only the list");
}

#[test]
fn the_model_picker_lists_narrows_and_sets_the_chats_model() {
    let (mut app, _events) = start();
    app.list_models = listing(models());
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    alt(&mut app, 'm');
    assert_eq!(
        dock_rows(&mut app),
        [
            "❯ Model One      test/model-1                                   262144 context",
            "  Auto Router    openrouter/auto",
            "  Model Three •  test/model-3                                     8192 context",
        ],
        "the name, the chat's marked, its id, and its context when known"
    );
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(composer(&app), "", "tab takes no model");
    for (typed, listed, why) in [
        ("AUTO", vec!["openrouter/auto"], "by name or id, any case"),
        ("model-", vec!["test/model-1", "test/model-3"], "narrowed"),
    ] {
        replace(&mut app, typed);
        assert_eq!(dock_values(&mut app), listed, "{why}");
    }
    type_text(&mut app, "x");
    assert_eq!(dock_rows(&mut app), ["  No matches for \"model-x\"."], "up with no row");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Down, KeyCode::Enter]);
    assert!(app.dock.is_none() && composer(&app).is_empty(), "enter sets the model and empties the composer");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-3"));
    ctrl(&mut app, 'z');
    assert_eq!(composer(&app), "model-", "the emptying a step");
    clear(&mut app);
    command(&mut app, "/model");
    assert_eq!(dock_values(&mut app).len(), 3, "a bare /model opens it too");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(app.dock.is_none() && shown_chat(&app).status.model.as_deref() == Some("test/model-3"), "esc closes it");
    app.list_models = listing(Vec::new());
    alt(&mut app, 'm');
    assert_eq!(dock_rows(&mut app), ["  No models."], "nothing typed and no models");
    press(&mut app, &[KeyCode::Esc]);
    app.list_models = listing(models());
    type_text(&mut app, "draft");
    alt(&mut app, 'm');
    assert!(app.dock.is_none(), "alt+m only from an empty composer");
    app.composer.take();
    ctrl(&mut app, 'p');
    assert!(app.dock.is_none(), "ctrl+p no longer opens it");
    to_transcript(&mut app);
    alt(&mut app, 'm');
    assert!(app.dock.is_none(), "and with the composer focused");
    command(&mut app, "/model");
    settle(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-1"));
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(composer(&app), "/model", "the command is kept; the chord is not");
    command(&mut app, "/model some/unlisted-model");
    assert!(app.dock.is_none() && composer(&app).is_empty());
    let line = format!("{} · openrouter/some/unlisted-model", shown_chat(&app).name);
    assert_eq!(row(&draw(&mut app, 80, 24), 23), line, "set outright");
    command(&mut app, "/model two words");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /model <id>"));
}

fn priced_dock() -> App {
    let (mut app, _events) = start();
    let priced = |input, output, model| ashyo::provider::Model {
        price: Some(ashyo::provider::Price { input, output }),
        ..model
    };
    app.list_models = listing(vec![
        priced(0.000_003, 0.000_015, model("test/model-1", "Model One", Some(262_144))),
        model("openrouter/auto", "Auto Router", Some(2_000_000)),
        priced(0.0, 0.0, model("test/model-3", "Model Three", None)),
        priced(0.000_000_5, 0.000_001_25, model("test/model-4", "Model Four", Some(8192))),
    ]);
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    alt(&mut app, 'm');
    settle(&mut app);
    app
}

fn priced_model_row(app: &mut App, width: u16) -> Vec<String> {
    press(app, &[KeyCode::Esc]);
    open_settings(app, Category::Connection);
    open_row(app, "Model");
    settle(app);
    box_at(app, width, 30).1[..4].to_vec()
}

#[test]
fn openrouter_prices_show_left_of_the_context_in_the_dock_and_the_model_row() {
    let mut app = priced_dock();
    assert_eq!(
        dock_rows(&mut app),
        [
            "❯ Model One      test/model-1                    $3/$15 per M   262144 context",
            "  Auto Router    openrouter/auto                               2000000 context",
            "  Model Three •  test/model-3                            free",
            "  Model Four     test/model-4                $0.5/$1.25 per M     8192 context",
        ],
        "dollars per million tokens in and out, free at zero, none for a router, the context at the edge"
    );
    assert_eq!(
        priced_model_row(&mut app, 120),
        [
            "  General       │  Model One  test/model-1             $3/$15 per M   262144 context",
            "  Appearance    │  Auto Router  openrouter/auto                      2000000 context",
            "  Connection    │❯ Model Three •  test/model-3                 free",
            "  Samplers      │  Model Four  test/model-4        $0.5/$1.25 per M     8192 context",
        ],
        "the Model row lists them alike"
    );
}

#[test]
fn a_model_list_too_narrow_for_the_price_and_the_context_drops_the_context() {
    let mut app = priced_dock();
    let buffer = draw(&mut app, 36, 24);
    let top = app.layout.dock_top();
    let rows: Vec<String> = (top..top + app.layout.dock).map(|y| row(&buffer, y)).collect();
    assert_eq!(
        rows,
        [
            "❯ Model One           $3/$15 per M",
            "  Auto Router",
            "  Model Three •               free",
            "  Model Four      $0.5/$1.25 per M",
        ],
        "the price takes the right edge of a dock too narrow for both"
    );
    assert_eq!(
        priced_model_row(&mut app, 80),
        [
            "  General       │  Model One  test/mode…  $3/$15 per M",
            "  Appearance    │  Auto Router  openrouter/auto",
            "  Connection    │❯ Model Three •  test/model-3    free",
            "  Samplers      │  Model Four  test…  $0.5/$1.25 per M",
        ],
        "and of an 80-column Model row, each name keeping what its own price leaves"
    );
}

#[test]
fn a_priced_list_with_no_context_puts_the_price_at_the_edge() {
    let mut app = priced_dock();
    replace(&mut app, "three");
    assert_eq!(
        dock_rows(&mut app),
        ["❯ Model Three •  test/model-3                                             free"],
        "at the right edge where the context would end"
    );
}

#[test]
fn every_box_keeps_one_blank_beside_its_border_and_bar() {
    let (mut app, _events) = start();
    let id = app.runtime.create_chat(false);
    for n in 0..6 {
        add_user_turn(&app, &id, &format!("message {n} {}", "word ".repeat(40)));
        saved_chat(&app, &format!("Chat {n}"));
    }
    open_chat(&mut app, &id);
    let edge = |app: &mut App, (width, height): (u16, u16)| {
        let buffer = draw(app, width, height);
        let (border, _, window) = app.box_areas();
        let at = |x: u16, y: u16| buffer[(x, y)].symbol().to_owned();
        let padding: String = (window.y..window.bottom()).map(|y| at(border.right() - 2, y)).collect();
        let bar = window.right() - 1;
        let barred: Vec<u16> = (window.y..window.bottom()).filter(|&y| "█│".contains(&at(bar, y))).collect();
        let rows = if barred.is_empty() { (window.y..window.bottom()).collect() } else { barred.clone() };
        let end = if barred.is_empty() { window.right() } else { bar };
        let last = rows.iter().filter_map(|&y| (window.x..end).rev().find(|&x| at(x, y) != " ")).max().unwrap();
        let bar: String = barred.iter().map(|&y| at(bar, y)).collect();
        (padding, bar, border.right() - 1 - last)
    };
    let itemization = || itemized(synthetic_prompt(), false);
    for (open, fits, reaches) in [
        ("/settings", (200, 80), true),
        ("/chat", (200, 80), true),
        ("/tree", (200, 80), true),
        ("itemization", (200, 80), false),
    ] {
        if open == "itemization" {
            app.boxes.push(itemization());
        } else {
            command(&mut app, open);
        }
        if open == "/settings" {
            press(&mut app, &[KeyCode::Down]);
        }
        let (padding, bar, gap) = edge(&mut app, fits);
        assert!(padding.trim().is_empty() && bar.is_empty(), "{open}: one blank before the border, no bar");
        assert!(gap == 2 || (!reaches && gap > 2), "{open}: fitting, a full row ends {gap} columns from the border");
        let (padding, bar, gap) = edge(&mut app, (80, 17));
        assert!(padding.trim().is_empty(), "{open}: one blank between the bar and the border");
        assert!(bar.contains('█'), "{open}: the bar is drawn");
        assert!(gap == 4 || (!reaches && gap > 4), "{open}: scrolling, a full row ends {gap} columns from the border");
        if open == "/chat" {
            let buffer = draw(&mut app, 80, 17);
            let (_, _, window) = app.box_areas();
            let (content, _) = app.box_content();
            let bar = window.right() - 1;
            assert_eq!((buffer[(bar, window.y)].symbol(), fg_at(&buffer, bar, window.y)), ("█", P.accent));
            assert_eq!(
                (buffer[(bar, content.bottom() - 1)].symbol(), fg_at(&buffer, bar, content.bottom() - 1)),
                ("│", P.border)
            );
        }
        app.boxes.clear();
    }
}

#[test]
fn opening_the_picker_rescans_the_chats_folder() {
    let (mut app, _events) = start();
    let kept = saved_chat(&app, "Kept");
    let gone = saved_chat(&app, "Gone");
    let name =
        |app: &App, id: &str| app.runtime.list_chats().into_iter().find(|entry| entry.meta.id == id).unwrap().name;
    let (kept, gone, memory) = (name(&app, &kept), name(&app, &gone), memory());
    memory.remove(Name::Chat(&gone)).unwrap();
    sql(&memory, &kept, "UPDATE chat SET name = 'Renamed'", []);
    let elsewhere = Runtime::prepare(memory.storage(), Arc::new(http::Offline)).unwrap();
    let arrived = elsewhere.create_chat(false);
    elsewhere.rename_chat(&arrived, "Arrived").unwrap();
    elsewhere.close_chat(&arrived).unwrap();
    scratch::saved(&elsewhere, &arrived);
    command(&mut app, "/chat");
    let shows = |app: &App, label: &str| match app.boxes.last() {
        Some(Surface::Picker(picker)) => {
            picker.rows().iter().any(|row| matches!(row, Row::Chat(entry) if entry.label == label))
        }
        _ => false,
    };
    wait_until(&mut app, |app| shows(app, "Arrived"));
    let mut rows = picker_rows(&mut app);
    rows.sort();
    assert_eq!(rows, ["Arrived", "Renamed"], "a new chat read, a changed one read again, a missing one dropped");
}
