use super::*;

#[test]
fn a_box_has_gos_border_padding_title_and_scrollbar() {
    let (mut app, _events) = start("box");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let accent = palette(ColorScheme::AshyoDark).border_accent;
    for n in 0..20 {
        saved_chat(&app, &format!("Chat {n}"));
    }
    command(&mut app, "/chat");
    assert!(matches!(app.boxes.last(), Some(Surface::Picker(_))));
    let buffer = draw(&mut app, 80, 24);
    let (border, title, window) = app.box_areas();
    assert_eq!(
        (border.x, border.y, border.width, border.height),
        (11, 1, 58, 18),
        "a row above, and the notice row below"
    );
    assert_eq!((buffer[(11, 1)].symbol(), buffer[(68, 1)].symbol(), buffer[(11, 18)].symbol()), ("╭", "╮", "╰"));
    assert_eq!(fg_at(&buffer, 11, 1), accent);
    assert_eq!(buffer[(10, 10)].symbol(), " ", "a cell outside the border");
    assert_eq!(buffer[(12, 10)].symbol(), " ", "a cell of padding inside it");
    assert_eq!((title.x, title.y, window.y), (13, 2, 4));
    assert_eq!(
        cells(&buffer, 2, 11, 69),
        format!("│ Chats — Modified ↓{}│", " ".repeat(37)),
        "the title is the box's name"
    );
    assert!(buffer[(13, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(cells(&buffer, 3, 11, 69), format!("├{}┤", "─".repeat(56)), "a titlebar line under the title");
    assert!((11..69).all(|x| fg_at(&buffer, x, 3) == accent), "in the border's color");
    assert!(row(&buffer, 4).contains("Chat "));
    let (content, below) = app.box_content();
    assert_eq!((content.bottom(), below.y, below.bottom()), (window.bottom() - 2, content.bottom(), window.bottom()));
    assert_eq!(
        [cells(&buffer, below.y, window.x, window.right()), cells(&buffer, below.y + 1, window.x, window.right())],
        ["─".repeat(54), format!("enter: open, tab: actions, esc: close{}", " ".repeat(17))],
        "a two-row footer: its rule and its keys"
    );
    assert_eq!((fg_at(&buffer, window.x, below.y), fg_at(&buffer, window.x, below.y + 1)), (P.border, P.muted));
    let bar = window.right() - 1;
    assert_eq!((buffer[(bar, window.y)].symbol(), fg_at(&buffer, bar, window.y)), ("█", P.accent));
    assert_eq!(
        (buffer[(bar, content.bottom() - 1)].symbol(), fg_at(&buffer, bar, content.bottom() - 1)),
        ("│", P.border)
    );
    click(&mut app, 1, 1);
    assert!(!app.boxes.is_empty(), "a click outside the box does nothing");
    let buffer = draw(&mut app, 200, 200);
    let (border, title, window) = app.box_areas();
    assert_eq!(cells(&buffer, title.y, border.x, border.right()).trim_end_matches(['│', ' ']), "│ Chats — Modified ↓");
    let bar = window.right() - 1;
    assert!((window.y..window.bottom()).all(|y| buffer[(bar, y)].symbol() != "█"), "no bar when it fits");
    type_text(&mut app, "q");
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    assert!(!app.quit && composer(&app).is_empty(), "the box owns every key");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    assert!(app.boxes.is_empty());
}

#[test]
fn a_popup_is_shifted_capped_and_scrolled_to_fit_its_container() {
    let (mut app, _events) = start("menu-tight");
    chat_with_turns(&mut app, 30);
    draw(&mut app, 80, 12);
    to_transcript(&mut app);
    chord(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    press(&mut app, &[KeyCode::Down]);
    mouse(&mut app, MouseEventKind::ScrollUp, 10, 0);
    press(&mut app, &[KeyCode::Tab]);
    let menu = |app: &mut App| -> Vec<String> {
        let buffer = draw(app, 80, 12);
        (4..8).map(|y| cells(&buffer, y, 2, 19)).collect()
    };
    assert_eq!(
        menu(&mut app),
        ["╭───────────────╮", "│ ❯ Disable   █ │", "│   Delete    │ │", "╰───────────────╯"],
        "capped in height to the room below, the bar widening it"
    );
    press(&mut app, &[KeyCode::Up]);
    assert_eq!(
        menu(&mut app)[1..3],
        ["│   Copy      │ │", "│ ❯ Edit      █ │"],
        "the list scrolls to keep the highlight in view"
    );
    let area = Rect::new(0, 0, 40, 10);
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
    let (mut app, _events) = start("never-blocks-picker");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    assert!(held.holding(), "the key returned with the listing unanswered");
    assert_eq!(held.arrived(), "/api/v1/models");
    let buffer = draw(&mut app, 80, 24);
    let top = app.layout.dock_top();
    assert_eq!(
        (row(&buffer, top), fg_at(&buffer, 2, top)),
        ("  Loading models...".to_owned(), P.muted),
        "the loading row"
    );
    type_text(&mut app, "model-");
    assert!(composer(&app) == "model-" && held.holding(), "keys are taken meanwhile");
    held.release();
    assert_eq!(
        dock_values(&mut app),
        ["test/model-1", "test/model-3"],
        "the rows replace it, narrowed by what was typed"
    );

    let (mut app, _events) = start("never-blocks-settings-lists");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    let gate = Gate::default();
    let providers = gate.clone();
    app.list_model_providers = Arc::new(move |_, _| {
        providers.pass();
        Ok(listed_providers())
    });
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Model", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding());
    held.arrived();
    assert_shows(&mut app, "Loading models...");
    type_text(&mut app, "three");
    held.release();
    assert_eq!(list_labels(&mut app), ["Model Three •"], "the models replace it, narrowed by what was typed");
    press(&mut app, &[KeyCode::Esc, KeyCode::Esc]);
    select_row(&mut app, "Model providers", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert_shows(&mut app, "Loading...");
    assert_hides(&mut app, NOTHING_TO_ADD);
    gate.open();
    assert_eq!(list_labels(&mut app), ["AtlasCloud · atlas-cloud", "Chutes · chutes", "nameless"]);

    let (mut app, _events) = start("never-blocks-test");
    let held = serve_held(koboldcpp_backend);
    new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    open_settings(&mut app, Category::Connection);
    select_row(&mut app, "Connection", 0);
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding(), "the key returned with the test unanswered");
    assert_eq!(held.arrived(), "/api/extra/generate/stream");
    assert_eq!(
        (value_of(&mut app, "Connection", 0).0, color_of(&mut app, "Connection")),
        ("Connecting".to_owned(), Some(P.warning))
    );
    press(&mut app, &[KeyCode::Up]);
    assert_ne!(board(&mut app).current().unwrap().label, "Connection", "keys are taken meanwhile");
    held.release();
    settle(&mut app);
    assert_eq!(value_of(&mut app, "Connection", 0).0, "Connected");

    let (mut app, _events) = start("never-blocks-inspector");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspector");
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    assert!(held.holding(), "the send returned with the prompt's counts unanswered");
    assert_eq!(held.arrived(), "/api/extra/tokencount");
    let buffer = draw(&mut app, 120, 40);
    let (_, title, window) = app.box_areas();
    assert_eq!(cells(&buffer, title.y, title.x, title.right()).trim_end(), "Prompt inspector");
    assert_eq!(footer(&mut app), "esc: cancel", "no protocol while it loads");
    assert_eq!(cells(&buffer, window.y, window.x, window.right()).trim_end(), "Loading...", "the loading row");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.live().is_none(), "enter sends nothing before the prompt is there");
    held.release();
    settle(&mut app);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector stays up") };
    let artifact = &inspector.preview.as_ref().unwrap().prompt.artifact;
    assert!(artifact.contains("Hi"), "{artifact:?}");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.live().is_some(), "enter sends once it is there");

    let (mut app, _events) = start("never-blocks-branch-parked");
    let id = chat_with_turns(&mut app, 3);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "message 1")]));
    new_chat(&mut app);
    settle(&mut app);
    let Session { chat: parked, .. } = app.parked.iter().find(|session| session.chat.id == id).unwrap();
    let said: Vec<&str> = (parked.turns.iter()).filter_map(|turn| Some(turn.active()?.content())).collect();
    assert_eq!((said, parked.pending.is_none()), (vec!["message 0", "message 2"], true), "a delete lands once parked");

    let (mut app, _events) = start("never-blocks-open");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    command(&mut app, "/rename Tea");
    let empty = draw(&mut app, 80, 24);
    let y = row_of(&empty, "No messages yet.");
    let x = column_of(&row(&empty, y), "No messages yet.");
    command(&mut app, "/close");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.chat().is_none(), "the picker goes down at once");
    let buffer = draw(&mut app, 80, 24);
    assert_eq!(row(&buffer, y), format!("{}Opening Tea…", " ".repeat(x.into())));
    assert_eq!(fg_at(&buffer, x, y), fg_at(&empty, x, y), "muted as the empty transcript is");
    for text in ["hello", "/close", "/tree"] {
        replace(&mut app, text);
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.refusal.as_deref(), Some(OPENING), "{text}");
        assert_eq!(composer(&app), text, "{text}: the typed text stays");
    }
    app.runtime.flush();
    opened(&mut app);
    assert!(held.holding(), "the chat opened with its metadata unanswered");
    assert_eq!(held.arrived(), "/api/extra/true_max_context_length");
    let size = |app: &App| app.chat().and_then(|chat| chat.status.usage).and_then(|usage| usage.size);
    assert!(shown_chat(&app).id == id && size(&app).is_none());
    assert_eq!(composer(&app), "/tree", "opened, what was typed is still there");
    type_text(&mut app, "!");
    assert!(composer(&app) == "/tree!" && held.holding(), "keys are taken meanwhile");
    app.composer.take();
    held.release();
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

    let held = |app: &App, id: &str| app.open_chats_named(id);
    let twice = saved_chat(&app, "Twice");
    app.perform(Action::OpenChat(twice.clone()));
    app.perform(Action::OpenChat(garden.clone()));
    app.perform(Action::OpenChat(twice.clone()));
    assert_eq!(app.opening.iter().filter(|(id, _)| *id == twice).count(), 1, "a chat opening is not loaded again");
    assert_shows(&mut app, "Opening Twice…");
    opened(&mut app);
    quiet(&mut app);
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

    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    let gone = saved_chat(&app, "Gone too");
    app.runtime.delete_chat(&gone).unwrap();
    app.perform(Action::OpenChat(gone.clone()));
    assert!(app.chat().is_none(), "the temporary chat steps aside");
    assert_shows(&mut app, &format!("Opening {gone}…"));
    to_transcript(&mut app);
    ctrl(&mut app, 's');
    opened(&mut app);
    assert_eq!(failure(&mut app).as_deref(), Some("Chat not found."));
    assert_eq!(shown_chat(&app).id, temporary, "a failed open brings the temporary chat back");
    assert!(
        app.focus == Focus::Transcript && matches!(app.boxes[..], [Surface::Picker(_)]),
        "with the focus where it was and the picker opened meanwhile still up"
    );
    open_chat(&mut app, &garden);
    assert!(matches!(app.runtime.chat_view(&temporary), Err(Error::ChatNotLoaded)), "an open discards it");

    let pending = saved_chat(&app, "Pending");
    app.perform(Action::OpenChat(pending));
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    wait_until(&mut app, |app| app.quit);
    assert!(!app.opening.is_empty(), "the quit never waited for the load");
}

fn quiet(app: &mut App) {
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        app.drain_events();
        std::thread::sleep(Duration::from_millis(5));
    }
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
        let (mut app, _events) = if newest_first { start("open-order-newest") } else { start("open-order-oldest") };
        let (older, newer) = (saved_chat(&app, "Older"), saved_chat(&app, "Newer"));
        pick(&mut app, &[&older, &newer]);
        let order = if newest_first { [&newer, &older] } else { [&older, &newer] };
        for id in order {
            arrive(&mut app, id);
        }
        assert_eq!(shown_chat(&app).id, newer, "{name}: the newest pick is shown");
        assert_eq!(app.parked.iter().map(|session| &session.chat.id).collect::<Vec<_>>(), [&older], "{name}");
    }

    let (mut app, _events) = start("open-races");
    let shown = new_chat(&mut app);
    pick(&mut app, &[&shown]);
    arrive(&mut app, &shown);
    assert!(app.open_chats_named(&shown) == 1 && app.opening.is_empty(), "opened elsewhere, its load is dropped");
    let late = saved_chat(&app, "Late");
    pick(&mut app, &[&late]);
    command(&mut app, "/close");
    arrive(&mut app, &late);
    assert!(shown_chat(&app).id == late && app.open_chats_named(&shown) == 0, "a close leaves the open to land");
    let later = saved_chat(&app, "Later");
    pick(&mut app, &[&later]);
    ctrl(&mut app, 'c');
    ctrl(&mut app, 'c');
    wait_until(&mut app, |app| app.quit);
    arrive(&mut app, &later);
    assert!(app.chat().is_none() && app.parked.is_empty(), "after a quit nothing lands");
}

#[test]
fn a_closed_surface_drops_its_answer_and_failures_are_reported() {
    let (mut app, events) = start("never-blocks-dropped");
    let held = serve_held(|_| (200, MODELS.to_owned()));
    app.list_models = loopback_models(held.port);
    let id = new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
    let Some(Source::Loading(request)) = app.dock.as_ref().map(|dock| dock.source.clone()) else {
        panic!("the picker is loading")
    };
    press(&mut app, &[KeyCode::Esc]);
    let listed =
        vec![ashyo::provider::Model { id: "late/model".to_owned(), name: "Late".to_owned(), context_length: None }];
    events.send(StreamEvent::Answered { request, answer: ashyo::runtime::Answer::Models(listed) }).unwrap();
    app.drain_events();
    assert!(app.dock.is_none() && take_report(&mut app).is_none(), "an answer for a closed dock is dropped");
    held.release();
    app.list_models = Arc::new(|_, _| panic!("a listing panicked on purpose"));
    ctrl(&mut app, 'p');
    assert_eq!(
        failure(&mut app).as_deref(),
        Some("The model listing panicked."),
        "a panicking worker is a failed listing"
    );
    assert!(app.dock.is_none());
    assert_hides(&mut app, "Loading models...");
    command(&mut app, "/close");
    events.send(StreamEvent::Refreshed { chat_id: id.clone() }).unwrap();
    events.send(StreamEvent::RefreshFailed { chat_id: id.clone(), error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(take_report(&mut app), None, "nothing applied to a closed chat");
    let id = new_chat(&mut app);
    events.send(StreamEvent::RefreshFailed { chat_id: id, error: Error::ChatNotLoaded }).unwrap();
    app.drain_events();
    assert_eq!(
        failure(&mut app).as_deref(),
        Some(Error::ChatNotLoaded.to_string().as_str()),
        "a refresh that fails is reported on its chat"
    );

    let (mut app, events) = start("never-blocks-inspector-dropped");
    let held = serve_held(koboldcpp_backend);
    let id = new_chat(&mut app);
    on_koboldcpp(&mut app, held.port);
    let sized = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(8192))]));
    app.runtime.update_chat_settings(&id, &sized).unwrap();
    command(&mut app, "/inspector");
    type_text(&mut app, "Hi");
    press(&mut app, &[KeyCode::Enter]);
    let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("the inspector opens at once") };
    let request = inspector.loading.expect("loading");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty() && composer(&app) == "Hi", "esc closes it meanwhile, the text stays");
    events
        .send(StreamEvent::Answered {
            request,
            answer: Answer::Inspection(Box::new(Preview {
                prompt: synthetic_prompt(),
                previewed: Previewed::Send(None),
            })),
        })
        .unwrap();
    app.drain_events();
    assert!(app.boxes.is_empty(), "an answer for a closed inspector is dropped");
    held.release();
    settle(&mut app);
    let held = serve_held(|path| {
        if path.ends_with("tokencount") { (200, r#"{"value":5000}"#.to_owned()) } else { koboldcpp_backend(path) }
    });
    on_koboldcpp(&mut app, held.port);
    let tiny = settings_patch!(connection_overrides: Map::from_iter([("context_size".to_owned(), json!(64))]));
    app.runtime.update_chat_settings(&id, &tiny).unwrap();
    press(&mut app, &[KeyCode::Enter]);
    assert!(matches!(app.boxes.last(), Some(Surface::Inspector(_))));
    held.release();
    let reported = failure(&mut app);
    assert!(app.boxes.is_empty() && reported.is_some(), "a failed inspection closes the inspector and is reported");

    let (mut app, _events) = start("never-blocks-logout-dropped");
    new_chat(&mut app);
    let issuer = serve_held(|_| (500, String::new()));
    on_codex(&mut app, issuer.port);
    stage_codex_login(&app.runtime);
    app.refresh();
    select_row(&mut app, "Login", 0);
    press(&mut app, &[KeyCode::Enter]);
    choose(&mut app, LOG_OUT);
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    issuer.release();
    assert_eq!(failure(&mut app), None, "a logout that fails after its box closed is dropped");
}

#[test]
fn a_box_popup_opens_under_its_row() {
    let (mut app, _events) = start("box-popup");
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
    assert_eq!(
        buffer[(x + MARKER_WIDTH, y + 1)].symbol(),
        "╭",
        "at the row's text start, under it:\n{}",
        rows(&buffer).join("\n")
    );
}

#[test]
fn a_persona_rename_reaches_the_built_name_of_a_parked_chat() {
    let (mut app, _events) = start("persona-rename-parked");
    let persona = settings_patch!(persona: Some("Ada".to_owned()));
    for name in [None, Some("Own")] {
        let id = new_chat(&mut app);
        app.runtime.update_chat_settings(&id, &persona).unwrap();
        if let Some(name) = name {
            app.perform(Action::RenameChat(name.to_owned()));
        }
    }
    new_chat(&mut app);
    app.perform(Action::RenamePreset(Kind::Persona, "Ada".to_owned(), "Ida".to_owned()));
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "Own", "Ida / Assistant"]);
}

#[test]
fn a_refresh_refreshes_the_shown_chat_and_no_parked_one() {
    let (mut app, _events) = start("refresh-shown-only");
    for _ in 0..3 {
        new_chat(&mut app);
    }
    let refreshed = REFRESHED_CHATS.with(Cell::get);
    app.refresh();
    assert_eq!(REFRESHED_CHATS.with(Cell::get) - refreshed, 1);
}

#[test]
fn the_picker_opens_or_creates_chats_and_runs_their_actions() {
    let (mut app, _events) = launch("picker");
    assert!(matches!(app.boxes[..], [Surface::Picker(_)]) && app.focus == Focus::Composer, "up at start");
    let buffer = draw(&mut app, 80, 24);
    assert!(row(&buffer, 23).is_empty() && row(&buffer, 0).is_empty(), "with no chat only messages");
    assert_eq!(picker_box(&mut app).1[0], "  (no known chats)");
    type_text(&mut app, "q");
    assert!(!app.quit, "the box owns the keys");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Enter]);
    assert!(app.chat().is_none() && !app.boxes.is_empty(), "nothing with nothing");
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.chat().is_none(), "blanks name nothing");
    press(&mut app, &[KeyCode::Esc]);
    type_text(&mut app, "Book  club");
    press(&mut app, &[KeyCode::Enter]);
    assert!(app.boxes.is_empty());
    let book = shown_chat(&app).id.clone();
    assert_eq!(row(&draw(&mut app, 80, 24), 23), "Book club", "created by the name, collapsed");
    command(&mut app, "/close");
    press(&mut app, &[KeyCode::Esc]);
    for name in ["Tea party", "Picnic", "Garden tea"] {
        saved_chat(&app, name);
    }
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "Shall we  have\ntea?");
    app.runtime.rename_chat(&id, "Tea party").unwrap();
    app.runtime.close_chat(&id).unwrap();
    app.runtime.flush();
    ctrl(&mut app, 's');
    assert_eq!(
        picker_rows(&mut app),
        ["Tea party", "Garden tea", "Picnic", "Tea party", "Book club"],
        "newest modified first"
    );
    let (title, rows) = picker_box(&mut app);
    assert_eq!(
        (title.as_str(), footer(&mut app).as_str()),
        ("Chats — Modified ↓", "enter: open, tab: actions, esc: close")
    );
    assert_eq!(rows[..3], ["❯ Tea party", "  Garden tea", "  Picnic"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert!(app.boxes.is_empty() && app.chat().is_none(), "the picker goes down at once, the chat still opening");
    opened(&mut app);
    assert!(
        shown_chat(&app).name() == "Garden tea" && app.boxes.is_empty() && app.focus == Focus::Composer,
        "enter opens the highlighted chat and takes the picker down"
    );
    command(&mut app, "/new");
    command(&mut app, "/chat temp");
    let temporary = shown_chat(&app).id.clone();
    command(&mut app, "/chat");
    assert_eq!(
        picker_rows(&mut app)[..3],
        ["User / Assistant", "Garden tea", "─"],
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
    let rows = picker_box(&mut app).1;
    assert_eq!(footer(&mut app), "enter: create, esc: clear");
    assert_eq!(rows[1], "  (nothing here says \"tea x\" — enter creates it, esc clears it)");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
    assert_eq!(picker_rows(&mut app).len(), 4, "backspace widens");
    press(&mut app, &[KeyCode::Esc]);
    assert!(picker(&mut app).search.is_empty() && picker_rows(&mut app).len() == 7, "esc clears the text first");
    assert_eq!(picker_box(&mut app).1[0], "  User / Assistant", "and the search row goes");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "then closes");
    ctrl(&mut app, 's');
    ctrl(&mut app, 's');
    assert!(app.boxes.is_empty(), "ctrl+s closes what it opened");

    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(asked(&app), (None, None, vec![IMPORT.to_owned()]), "a chat never saved offers only an import");
    press(&mut app, &[KeyCode::Esc, KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).chosen().unwrap().id, id, "past the rule");
    press(&mut app, &[KeyCode::Tab]);
    let acts = ["Details", "Rename", IMPORT, EXPORT, "Delete"].map(str::to_owned).to_vec();
    assert_eq!(asked(&app), (None, None, acts), "tab opens a menu");
    assert_eq!(picker_box(&mut app).0, "Chats — Modified ↓", "the title reads the box's name and sort alone");
    assert_eq!(footer(&mut app), "↑↓: move, enter: choose, esc: back", "the menu's keys");
    type_text(&mut app, "x");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    assert_eq!(picker(&mut app).search.text(), "", "the menu owns the keys");
    let (cursor, offset) = (picker(&mut app).cursor, picker(&mut app).offset);
    app.handle_input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 10,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!((picker(&mut app).cursor, picker(&mut app).offset), (cursor, offset), "the wheel does nothing");
    press(&mut app, &[KeyCode::Enter]);
    let rows = box_at(&mut app, 240, 30).1;
    assert_eq!(footer(&mut app), "esc: back");
    let entry = app.runtime.list_chats().into_iter().find(|entry| entry.meta.id == id).unwrap();
    let home = crate::tui::files::home();
    let path = entry
        .path
        .strip_prefix(&home)
        .map_or_else(|_| entry.path.display().to_string(), |path| format!("~/{}", path.display()));
    assert_eq!(
        rows[..11],
        [
            "Tea party".to_owned(),
            "Shall we have tea?".to_owned(),
            String::new(),
            "Persona: User".to_owned(),
            "Character: Assistant".to_owned(),
            "Turns: 1".to_owned(),
            format!("Size: {}", super::format::size(entry.file_size)),
            format!("Path: {path}"),
            format!("Created: {}", super::format::time(entry.meta.time_created)),
            format!("Modified: {}", super::format::maybe_time(entry.meta.time_modified)),
            "Duration: —".to_owned(),
        ]
    );
    assert_eq!(super::format::duration(3903), "     1h  5m  3s", "fixed-width units");
    assert_eq!(super::format::duration(42), "            42s");
    press(&mut app, &[KeyCode::Esc]);
    assert!(
        picker(&mut app).mode == Mode::Rows && picker(&mut app).chosen().unwrap().id == id,
        "esc returns to the rows"
    );
    run_act(&mut app, "Delete");
    asks_delete(&mut app, "Delete Tea party?", None);
    backs_to_menu(&mut app, "Delete");
    press(&mut app, &[KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 7, "enter on keep keeps it");
    press(&mut app, &[KeyCode::Tab, KeyCode::Esc]);
    assert_eq!(picker(&mut app).mode, Mode::Rows, "esc closes the menu");
    run_act(&mut app, "Delete");
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && picker_rows(&mut app).len() == 6, "enter on delete deletes it");
    press(&mut app, &[KeyCode::Esc]);
    command(&mut app, "/close");
    let doomed = saved_chat(&app, "Doomed");
    let shown = shown_chat(&app).id.clone();
    open_chat(&mut app, &doomed);
    add_user_turn(&app, &doomed, "Not saved yet");
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(
        picker_box(&mut app).1.contains(&"Turns: 1".to_owned())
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
    let _ = book;
}

#[test]
fn rename_names_a_chat_open_or_on_disk_in_a_field_at_its_row() {
    let (mut app, _events) = start("picker-rename");
    let garden = saved_chat(&app, "Garden");
    let tea = saved_chat(&app, "Tea party");
    saved_chat(&app, "Picnic");
    open_chat(&mut app, &garden);
    new_chat(&mut app);
    ctrl(&mut app, 's');
    type_text(&mut app, "t");
    press(&mut app, &[KeyCode::Down]);
    run_act(&mut app, "Rename");
    assert_eq!(
        (asked(&app), field_text(&app)),
        ((Some("Rename".to_owned()), None, vec![]), Some("Tea party".to_owned()))
    );
    backs_to_menu(&mut app, "Rename");
    let modified = |app: &App| app.runtime.catalog_entry(&tea).unwrap().meta.time_modified;
    let before = modified(&app);
    type_text(&mut app, "  ");
    press(&mut app, &[KeyCode::Enter]);
    assert!(picker(&mut app).mode == Mode::Rows && modified(&app) == before, "unchanged, the field closes unwritten");
    run_act(&mut app, "Rename");
    erase(&mut app);
    type_text(&mut app, " ");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(refused(&mut app).as_deref(), Some("Chat name is required."));
    assert_eq!(field_text(&app).as_deref(), Some(" "), "the field stays open");
    type_text(&mut app, "Iced  coffee");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "Garden", "─", "Iced coffee", "Picnic"]);
    let picker = picker(&mut app);
    assert_eq!(
        (picker.chosen().unwrap().id.as_str(), picker.mode == Mode::Rows),
        (tea.as_str(), true),
        "re-sorted, the highlight on it and the search it left cleared"
    );
    press(&mut app, &[KeyCode::Up]);
    run_act(&mut app, "Rename");
    erase(&mut app);
    type_text(&mut app, "Rose garden");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(picker_rows(&mut app)[1], "Rose garden");
    assert_eq!(app.parked[0].chat.name.as_deref(), Some("Rose garden"), "the parked chat's own name");
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    ctrl(&mut app, 's');
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
    run_act(&mut app, "Rename");
    type_text(&mut app, "s");
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(popup(&app).and_then(|popup| popup.error.as_deref()), Some(OPENING));
}

#[test]
fn ctrl_o_and_ctrl_t_sort_the_chats_below_the_rule_and_save_the_choice() {
    let (mut app, _events) = start("picker-sort");
    for name in ["beta", "Alpha", "gamma"] {
        saved_chat(&app, name);
    }
    new_chat(&mut app);
    ctrl(&mut app, 's');
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "─", "gamma", "Alpha", "beta"]);
    press(&mut app, &[KeyCode::Down, KeyCode::Down]);
    for sort in ["Turns", "Duration", "Size", "Name"] {
        ctrl(&mut app, 'o');
        assert_eq!(picker_box(&mut app).0, format!("Chats — {sort} ↓"));
    }
    ctrl(&mut app, 't');
    assert_eq!(picker_box(&mut app).0, "Chats — Name ↑");
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "─", "Alpha", "beta", "gamma"], "the open chat stays first");
    assert_eq!(picker(&mut app).chosen().unwrap().label, "Alpha", "the highlight stays on its chat");
    assert!(app.ui.chat_sort_by == ChatSortBy::DisplayName && app.ui.chat_sort_ascending, "saved");
    type_text(&mut app, "a");
    for key in ['o', 'o', 't'] {
        ctrl(&mut app, key);
    }
    assert_eq!(picker_box(&mut app).0, "Chats — Modified ↓", "wrapped, even with a search typed");
    assert_eq!(picker_rows(&mut app), ["User / Assistant", "─", "gamma", "Alpha", "beta"]);
    assert_eq!(picker(&mut app).search.text(), "a", "the search keeps its text");
    press(&mut app, &[KeyCode::Tab]);
    ctrl(&mut app, 'o');
    assert_eq!(app.ui.chat_sort_by, ChatSortBy::TimeModified, "the keys sort only the list");
}

#[test]
fn the_model_picker_lists_narrows_and_sets_the_chats_model() {
    let (mut app, _events) = start("model-picker");
    app.list_models = loopback_models(serve(200, MODELS.to_owned()));
    new_chat(&mut app);
    on_openrouter(&mut app, "test/model-3");
    ctrl(&mut app, 'p');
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
    assert_eq!(dock_rows(&mut app), ["  no model matches"], "up with no row");
    press(&mut app, &[KeyCode::Backspace, KeyCode::Down, KeyCode::Enter]);
    assert!(app.dock.is_none() && composer(&app).is_empty(), "enter sets the model and empties the composer");
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-3"));
    ctrl(&mut app, 'u');
    assert_eq!(composer(&app), "model-", "the emptying a step");
    clear(&mut app);
    command(&mut app, "/model");
    assert_eq!(dock_values(&mut app).len(), 3, "a bare /model opens it too");
    press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
    assert!(app.dock.is_none() && shown_chat(&app).status.model.as_deref() == Some("test/model-3"), "esc closes it");
    type_text(&mut app, "draft");
    ctrl(&mut app, 'p');
    assert!(app.dock.is_none(), "ctrl+p only from an empty composer");
    app.composer.take();
    to_transcript(&mut app);
    ctrl(&mut app, 'p');
    assert!(app.dock.is_none(), "and with the composer focused");
    command(&mut app, "/model");
    settle(&mut app);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(shown_chat(&app).status.model.as_deref(), Some("test/model-1"));
    assert_eq!(app.history[0].text, "/model", "the command is recorded; the chord is not");
    command(&mut app, "/model some/unlisted-model");
    assert!(app.dock.is_none() && composer(&app).is_empty());
    assert_eq!(
        row(&draw(&mut app, 80, 24), 23),
        "User / Assistant · openrouter/some/unlisted-model",
        "a model named is set outright"
    );
    command(&mut app, "/model two words");
    assert_eq!(refused(&mut app).as_deref(), Some("usage: /model <id>"));
}

#[test]
fn every_box_keeps_one_blank_beside_its_border_and_bar() {
    let (mut app, _events) = start("right-padding");
    let id = app.runtime.create_chat(None);
    for n in 0..30 {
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
    let itemization = || {
        let prompt = Some(synthetic_prompt());
        let status = ItemizationStatus::Recorded;
        let itemization = context::Itemization { status, prompt, moved: false };
        Surface::Itemization(Box::new(Itemization::new(itemization)))
    };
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
        let (padding, bar, gap) = edge(&mut app, fits);
        assert!(padding.trim().is_empty() && bar.is_empty(), "{open}: one blank before the border, no bar");
        assert!(gap == 2 || (!reaches && gap > 2), "{open}: fitting, a full row ends {gap} columns from the border");
        let (padding, bar, gap) = edge(&mut app, (80, 17));
        assert!(padding.trim().is_empty(), "{open}: one blank between the bar and the border");
        assert!(bar.contains('█'), "{open}: the bar is drawn");
        assert!(gap == 4 || (!reaches && gap > 4), "{open}: scrolling, a full row ends {gap} columns from the border");
        app.boxes.clear();
    }
}

#[test]
fn opening_the_picker_rescans_the_chats_folder() {
    let (mut app, _events) = start("rescan");
    let kept = saved_chat(&app, "Kept");
    let gone = saved_chat(&app, "Gone");
    let path =
        |app: &App, id: &str| app.runtime.list_chats().into_iter().find(|entry| entry.meta.id == id).unwrap().path;
    let (kept, gone) = (path(&app, &kept), path(&app, &gone));
    fs::remove_file(&gone).unwrap();
    let renamed = rusqlite::Connection::open(&kept).unwrap();
    renamed.execute("UPDATE chat SET name = 'Renamed'", []).unwrap();
    drop(renamed);
    ashyo::chat::Chat::new(Some("Arrived".to_owned()))
        .save(&ashyo::chat::Store::new(kept.with_file_name("arrived.db")))
        .unwrap();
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
