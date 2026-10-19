use super::*;

#[test]
fn the_inspector_shows_each_generation_before_it_sends_it() {
    let (mut app, _events) = start("inspector-toggle");
    new_chat(&mut app);
    type_text(&mut app, "/insp");
    assert_eq!(app.dock.as_ref().unwrap().rows[0].description, "Inspector: off");
    command(&mut app, "/inspector");
    assert!(shown_chat(&app).inspector);
    type_text(&mut app, "/insp");
    assert_eq!(app.dock.as_ref().unwrap().rows[0].description, "Inspector: on");

    for path in ["send", "sysgen", "swipe", "continue"] {
        let (mut app, _events) = match path {
            "send" => start("inspector-send"),
            "sysgen" => start("inspector-sysgen"),
            "swipe" => start("inspector-swipe"),
            _ => start("inspector-continue"),
        };
        let id = app.runtime.create_chat(None);
        add_user_turn(&app, &id, "Go on.");
        let tail = add_model_turn(&app, &id, "It was late.", "");
        open_chat(&mut app, &id);
        connect(&mut app, &id);
        let model = settings_patch!(connection_overrides: Map::from_iter([("model".to_owned(), json!("tiny"))]));
        app.runtime.update_chat_settings(&id, &model).unwrap();
        app.refresh();
        command(&mut app, "/inspector");
        let generate = match path {
            "send" => Generate::Send("Hi".to_owned()),
            "sysgen" => Generate::Sysgen("Set the scene.".to_owned()),
            "swipe" => Generate::Swipe(tail.id),
            _ => Generate::Continue(tail.id),
        };
        let open = |app: &mut App| match path {
            "send" => {
                app.focus = Focus::Composer;
                if composer(app).is_empty() {
                    type_text(app, "Hi");
                }
                press(app, &[KeyCode::Enter]);
            }
            "sysgen" => command(app, "/sysgen Set the scene."),
            "swipe" => {
                app.focus = Focus::Transcript;
                press(app, &[KeyCode::Right]);
            }
            _ => act(app, "Continue"),
        };
        open(&mut app);
        assert_eq!(failure(&mut app), None, "{path}");
        let Some(Surface::Inspector(inspector)) = app.boxes.last() else { panic!("{path} opens the inspector") };
        assert_eq!(inspector.generate, generate);
        let (title, window) = box_at(&mut app, 120, 40);
        assert_eq!(title, "Prompt inspector");
        let rule = "─".repeat(usize::from(app.box_content().1.width));
        assert_eq!(footer_rows(&mut app), [rule, "enter: send, esc: cancel".to_owned()], "the rule and the keys");
        assert!(window.iter().any(|row| row.contains("Go on.")), "{window:?}");
        if path == "sysgen" {
            assert!(window.iter().any(|row| row.contains("Set the scene.")), "{window:?}");
        }
        press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
        assert!(app.boxes.is_empty() && app.live().is_none(), "esc cancels");
        if path == "send" {
            assert_eq!(composer(&app), "Hi", "the text stays");
        }
        open(&mut app);
        settle(&mut app);
        let Some(Surface::Inspector(inspector)) = app.boxes.last_mut() else { panic!("{path} opens the inspector") };
        let preview = inspector.preview.clone().unwrap();
        let sent = inspector.handle_key(KeyEvent::from(KeyCode::Enter), 10);
        let carried =
            matches!(&sent, Command::Do(Action::Previewed(sent, frozen)) if *sent == generate && *frozen == preview);
        assert!(carried, "{path}: enter sends the prompt the preview froze");
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.boxes.is_empty(), "enter sends");
        assert_eq!(app.live().map(|live| &live.generate), Some(&generate));
        if path == "send" {
            assert_eq!(composer(&app), "");
        }
    }
}

#[test]
fn the_itemization_cycles_its_three_views_by_tab() {
    let (mut app, _events) = start("itemization");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "Answer.", "");
    open_chat(&mut app, &id);
    act(&mut app, "Itemization");
    assert_eq!(box_title(&mut app), "Prompt itemization");
    assert_eq!(footer(&mut app), "esc: close");
    assert_shows(&mut app, "Not recorded");
    assert_shows(&mut app, "Nothing to show for this message.");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "no views");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    let itemization =
        context::Itemization { status: ItemizationStatus::Recorded, prompt: Some(synthetic_prompt()), moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    assert_eq!(footer(&mut app), "esc: close");
    for text in [
        "Recorded",
        "Request: Send",
        "Chat history (3): 1,000 tokens (83%)",
        "  Persona description: 200",
        "Total tokens in prompt: 1,200",
        "Remaining: 2,800",
        "Evicted messages (2): 1,500 tokens",
        "  Evicted oldest-first to fit the context budget.",
        "Evicted lore entries (1): 120 tokens",
        "  Evicted by priority to fit the context budget.",
    ] {
        assert_shows(&mut app, text);
    }
    let screen = rows(&draw(&mut app, 160, 60));
    let at = |text: &str| screen.iter().position(|row| row.contains(text)).unwrap_or_else(|| panic!("no {text:?}"));
    let consecutive = |texts: &[&str]| texts.windows(2).all(|pair| at(pair[1]) == at(pair[0]) + 1);
    assert!(consecutive(&["Effective budget: 4,000", "Lore budget: 340 of 1,920", "Remaining: 2,800"]), "{screen:#?}");
    let skipped = [
        "  Lore (early) · Dragons: 120 tokens",
        "Skipped lore entries (10)",
        "  Lore (late) · Wyverns: Over the lore budget (1,920 tokens)",
        "  Lore (late) · Bells: Delayed until recursion",
        "  Lore (late) · Ships: Delayed until recursion level 2",
        "  Lore (late) · Fog: Failed its roll: 71 of 30%",
        "  Lore (late) · Mist: Lost group “Weather” to “Rain”",
        "  Lore (late) · Ember: On cooldown, 3 more messages",
        "  Lore (late) · Gale: Delayed until the chat holds 10 messages",
        "  Lore outlet · Lost: Outlet “Nowhere” is not used in the prompt",
        "  Lore outlet · Nameless: No outlet name",
        "  Lore after examples · Duel: The example messages are not in the prompt",
    ];
    assert!(consecutive(&skipped), "directly after the evicted lore rows, with no token total: {screen:#?}");
    let exact = draw(&mut app, 59, 50);
    let whole = (row_of(&exact, "│ Chat history (3):"), row_of(&exact, "1,000 tokens (83%) "));
    assert_eq!(whole.0, whole.1, "a row exactly as wide as the box stays on one line");
    let narrow = draw(&mut app, 64, 50);
    for (first, next) in [
        ("  Lore (late) · Wyverns: Over the lore", "    budget (1,920 tokens)"),
        ("  Evicted oldest-first to fit the", "    context budget."),
    ] {
        assert_eq!(row_of(&narrow, next), row_of(&narrow, first) + 1, "{first:?} wraps under a hanging indent");
    }
    let bar = screen.iter().find(|line| line.contains('█')).unwrap();
    assert!(bar.trim_end_matches(['│', ' ']).ends_with(" 30%"), "{bar:?}");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((view(&mut app), footer(&mut app)), (ItemizationView::Breakdown, "enter: open, esc: close".to_owned()));
    assert_shows(&mut app, "▶ System prompt Be kind. ");
    assert_shows(&mut app, "A long reply. A long r");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let open = draw(&mut app, 160, 50);
    let source = row_of(&open, "Context Template · Eviction: Never · Always included");
    assert_eq!(row_of(&open, "  Outlet “Trophies” · Medal"), source + 1, "the entries that fed it, under its source");
    assert_eq!(row_of(&open, "  Be kind."), source + 2);
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    assert_shows(&mut app, "Lore book “World” · Eviction: On overflow · Matched “rain”, rolled 23 of 30%");
    let narrow = draw(&mut app, 80, 50);
    let trigger = row_of(&narrow, "  Lore book “World” · Eviction: On overflow · Matched");
    assert_eq!(row_of(&narrow, "  “rain”, rolled 23 of 30%"), trigger + 1, "the trigger line wraps");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!((view(&mut app), footer(&mut app)), (ItemizationView::Prompt, "esc: close".to_owned()));
    assert_shows(&mut app, "the prompt");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "tab cycles");
    let (breakdown, overview, prompt) =
        (ItemizationView::Breakdown, ItemizationView::Overview, ItemizationView::Prompt);
    for (shown, why) in [
        (prompt, "shift+tab from the overview: the last view"),
        (breakdown, "back"),
        (overview, "back again"),
        (prompt, "wrapping"),
    ] {
        chord(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(view(&mut app), shown, "{why}");
    }
}

#[test]
fn the_itemization_shows_its_views_as_tabs_atop_the_window() {
    let (mut app, _events) = start("itemization-tabs");
    app.ui.color_scheme = ColorScheme::VioletMist;
    let p = palette(ColorScheme::VioletMist);
    let open = |app: &mut App, artifact: &str| {
        let mut prompt = synthetic_prompt();
        prompt.artifact = artifact.to_owned();
        let (status, prompt) = (ItemizationStatus::Recorded, Some(prompt));
        let itemization = context::Itemization { status, prompt, moved: false };
        app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    };
    open(&mut app, "the prompt");
    let bar = |band: &str| (" Overview   Breakdown   Prompt as sent".to_owned(), band.to_owned());
    assert_eq!(tab_bar(&mut app, 120, 30), bar(" Overview "), "the first content row, the current on the accent");
    assert_eq!(box_at(&mut app, 120, 30).1[1], "Recorded", "the view beneath it");
    press(&mut app, &[KeyCode::Tab]);
    assert_eq!(tab_bar(&mut app, 120, 30), bar(" Breakdown "), "tab moves the band");
    press(&mut app, &[KeyCode::Tab]);
    ctrl(&mut app, 'a');
    assert_eq!(
        tab_bar(&mut app, 30, 20),
        (" Prompt as sent".to_owned(), " Prompt as sent ".to_owned()),
        "kept in view"
    );
    let buffer = draw(&mut app, 120, 30);
    let window = app.box_content().0;
    let tabs = cells(&buffer, window.y, window.x, window.right());
    click(&mut app, window.x + column_of(&tabs, "Breakdown"), window.y);
    assert_eq!(view(&mut app), ItemizationView::Breakdown, "a click on Breakdown switches to it");
    assert!(app.selected_text().is_none(), "and takes the prompt's selection down");
    open(&mut app, "");
    let buffer = draw(&mut app, 120, 30);
    let colors = ["Overview", "Breakdown", "Prompt as sent"]
        .map(|label| fg_at(&buffer, window.x + column_of(&tabs, label), window.y));
    assert_eq!(colors, [p.on_accent, p.dim, p.muted], "with no artifact, Prompt as sent unavailable");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(view(&mut app), ItemizationView::Overview, "and skipped by tab");
}

#[test]
fn an_itemization_breakdown_row_right_aligns_its_count() {
    let (mut app, _events) = start("itemization-breakdown");
    let status = ItemizationStatus::Recorded;
    let prompt = Some(synthetic_prompt());
    let itemization = context::Itemization { status, prompt, moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    press(&mut app, &[KeyCode::Tab]);
    let padded = |rows: &[String], lead: &str, count: &str| {
        let row = rows.iter().find(|row| row.starts_with(lead)).unwrap_or_else(|| panic!("no row {lead:?}"));
        let gap = row.strip_prefix(lead).and_then(|rest| rest.strip_suffix(count));
        assert!(
            gap.is_some_and(|gap| !gap.is_empty() && gap.trim().is_empty()),
            "{row:?}: {lead:?}, spaces, {count:?}"
        );
        row.chars().count()
    };
    let rows = box_at(&mut app, 120, 40).1;
    let width = usize::from(app.box_areas().2.width);
    assert_eq!(padded(&rows, "▶ Chat Message Hello there", "4 tokens"), width, "a short preview's count ends the row");
    let long = rows.iter().find(|row| row.starts_with("▶ Chat Message · Turn 3")).unwrap();
    assert!(long.ends_with("… 40 tokens"), "the cut, one space, the count: {long:?}");
    assert_eq!(long.chars().count(), width, "counts end in the same column");
    press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let rows = box_at(&mut app, 120, 40).1;
    assert_eq!(padded(&rows, "▼ System prompt", "3 tokens"), width, "an open row: header and count, no preview");
}

#[test]
fn a_moved_replys_itemization_notes_its_context_is_from_before_the_move() {
    const NOTE: &str = "Moved after it was generated. This is the context it was generated from, not its context now.";
    let (mut app, _events) = start("itemization-moved");
    let open = |app: &mut App, moved| {
        let status = ItemizationStatus::Recorded;
        let prompt = Some(synthetic_prompt());
        let itemization = context::Itemization { status, prompt, moved };
        app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    };
    open(&mut app, false);
    assert_hides(&mut app, "Moved after it was generated.");
    open(&mut app, true);
    let buffer = draw(&mut app, 160, 60);
    let (_, _, window) = app.box_areas();
    let note = row_of(&buffer, NOTE);
    assert!(row(&buffer, note - 1).contains(ItemizationStatus::Recorded.description()), "under the status description");
    assert_eq!(cells(&buffer, note + 1, window.x, window.right()).trim(), "", "before the blank row");
    assert_eq!(fg_at(&buffer, window.x, note), P.muted);
}

#[test]
fn a_drag_on_a_cluster_in_the_prompt_as_sent_takes_it_whole() {
    let (mut app, _events) = start("itemization-cluster");
    let heart = "\u{2665}\u{FE0F}";
    let mut prompt = synthetic_prompt();
    prompt.artifact = format!("a{heart}b");
    let status = ItemizationStatus::Recorded;
    let itemization = context::Itemization { status, prompt: Some(prompt), moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    let buffer = draw(&mut app, 60, 24);
    let window = app.box_areas().2;
    let y = row_of(&buffer, "a\u{2665}");
    let x = (window.x..window.right()).find(|&x| buffer[(x, y)].symbol().starts_with('\u{2665}')).unwrap();
    assert_eq!(drag_select(&mut app, (x - 1, y), (x + 1, y)), format!("a{heart}"), "its second cell takes it whole");
}

#[test]
fn the_prompt_as_sent_selects_and_copies_exactly() {
    let (mut app, _events) = start("itemization-copy");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let selection = palette(ColorScheme::AshyoDark).selection;
    let artifact = "  Leading spaces.\n\nA line long enough to wrap across the box at its width.\nEnd.";
    let mut prompt = synthetic_prompt();
    prompt.artifact = artifact.to_owned();
    let status = ItemizationStatus::Recorded;
    let itemization = context::Itemization { status, prompt: Some(prompt), moved: false };
    app.boxes.push(Surface::Itemization(Box::new(Itemization::new(itemization))));
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    ctrl(&mut app, 'a');
    let buffer = draw(&mut app, 60, 24);
    let window = app.box_areas().2;
    let (lead, long) = (row_of(&buffer, "  Leading spaces."), row_of(&buffer, "A line long"));
    let band = |buffer: &Buffer, y: u16| {
        let x: Vec<u16> = (0..buffer.area.width).filter(|&x| buffer[(x, y)].bg == selection).collect();
        x.first().map(|&from| (from, x.len() as u16))
    };
    let shown = cells(&buffer, long, window.x, window.right()).trim_end().to_owned();
    assert_eq!(
        (band(&buffer, lead), band(&buffer, lead + 1), band(&buffer, long), band(&buffer, lead - 1)),
        (Some((window.x, 17)), None, Some((window.x, shown.chars().count() as u16)), None),
        "the leading spaces and the text banded, the padding, the blank row, and the status lines bare"
    );
    ctrl(&mut app, 'c');
    assert_eq!(app.output.last(), Some(&clipboard::copy(artifact)), "the whole artifact, byte for byte");
    assert!(app.selected_text().is_none() && app.boxes.len() == 1);
    let next = cells(&buffer, long + 1, window.x, window.right()).trim_end().to_owned();
    let (from, to) = (artifact.find("long").unwrap(), artifact.find(next.as_str()).unwrap() + 3);
    assert_eq!(&artifact[to - 4..to - 3], " ", "the wrap consumed a space");
    let start = column_of(&row(&buffer, long), "long");
    let backward = drag_select(&mut app, (window.x + 2, long + 1), (start, long));
    assert_eq!(backward, &artifact[from..to], "both ends' characters, whichever comes first");
    assert_eq!(drag_select(&mut app, (start, long), (window.x + 2, long + 1)), &artifact[from..to]);
    draw(&mut app, 90, 30);
    assert_eq!(app.selected_text().as_deref(), Some(&artifact[from..to]), "a resize keeps the text");
    ctrl(&mut app, 'c');
    assert_eq!(app.output.last(), Some(&clipboard::copy(&artifact[from..to])));
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Tab]);
    assert!(app.selected_text().is_none(), "another view takes it down");
    press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
    ctrl(&mut app, 'a');
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.selected_text().is_none() && app.boxes.len() == 1, "the first esc takes it down");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty(), "the next closes the box");
}

#[test]
fn the_prompt_boxes_build_their_rows_only_when_what_they_show_changes() {
    let (mut app, _events) = start("prompt-box-cost");
    let mut prompt = synthetic_prompt();
    prompt.artifact = (0..1000).map(|i| format!("Word {i}. ")).collect();
    let fits = |app: &mut App, act: &dyn Fn(&mut App)| {
        let was = FITTED_PROMPTS.with(Cell::get);
        act(app);
        FITTED_PROMPTS.with(Cell::get) - was
    };
    let frame = |app: &mut App| drop(draw(app, 120, 40));
    let resize = |app: &mut App| drop(draw(app, 100, 40));
    let preview = Preview { prompt: prompt.clone(), previewed: Previewed::Send(None) };
    app.boxes.push(Surface::Inspector(Inspector::new(preview, Generate::Send("Hi".to_owned()))));
    assert_eq!((fits(&mut app, &frame), fits(&mut app, &frame)), (1, 0), "a second frame wraps nothing");
    assert_eq!(fits(&mut app, &resize), 1, "a resize wraps again, once");
    let itemization = context::Itemization { status: ItemizationStatus::Recorded, prompt: Some(prompt), moved: false };
    app.boxes = vec![Surface::Itemization(Box::new(Itemization::new(itemization)))];
    frame(&mut app);
    for key in [KeyCode::Tab, KeyCode::Down, KeyCode::Enter, KeyCode::Enter, KeyCode::Tab] {
        assert_eq!(fits(&mut app, &frame), 0, "a frame of the same {:?} builds nothing", view(&mut app));
        assert_eq!(fits(&mut app, &|app| press(app, &[key])), 0, "{key:?} alone builds nothing");
        assert_eq!(fits(&mut app, &frame), 1, "{key:?} rebuilds");
    }
    assert_eq!((fits(&mut app, &frame), fits(&mut app, &resize)), (0, 1), "the prompt as sent, then a resize");
    let window = app.box_areas().2;
    let (x, y) = (window.x + 2, window.y + 8);
    let mouse = |app: &mut App| {
        click(app, x, y);
        drag(app, (x, y), (x + 5, y + 2));
        drag(app, (x, y), (x, 39));
    };
    assert_eq!(fits(&mut app, &mouse), 0, "a click, a drag and a drag below the window wrap nothing");
    assert!(app.selected_text().is_some_and(|text| text.len() > 1000), "the drag below scrolled and selected");
    let up = |app: &mut App, offset: usize, from: u16, to: u16| {
        let Some(Surface::Itemization(itemization)) = app.boxes.last_mut() else { panic!("the itemization is open") };
        itemization.reader.offset = offset;
        drag(app, (x, from), (x, to));
        let Some(Surface::Itemization(itemization)) = app.boxes.last() else { panic!("the itemization is open") };
        (itemization.reader.offset, app.selected_text().unwrap())
    };
    let above = up(&mut app, 10, y, window.y);
    assert_eq!(above, up(&mut app, 9, y + 1, window.y + 1), "a drag above scrolls up one and selects to the top row");
    let (offset, text) = up(&mut app, 0, y, window.y);
    assert!(offset == 0 && text.starts_with("rd 0. "), "at the top the view stays and the drag reaches the first row");
}
