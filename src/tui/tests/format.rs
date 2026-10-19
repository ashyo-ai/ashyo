use super::*;

#[test]
fn wrap_breaks_at_words_and_long_words() {
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
    assert_eq!(wrap("a  b", 10), ["a  b"]);
    assert_eq!(wrap(" b", 10), [" b"], "a line keeps the spaces it begins with");
    assert_eq!(wrap("a\n  b c", 4), ["a", "  b", "c"]);
    assert_eq!(wrap("   ", 2), ["  ", " "]);
    assert_eq!(wrap_ranges("one two\nthree", 4), [0..3, 4..7, 8..12, 12..13]);
}

#[test]
fn wrap_ranges_breaks_only_between_whole_clusters() {
    let text = "a\u{2665}\u{FE0F}b";
    let ranges = wrap_ranges(text, 2);
    assert_eq!(ranges, [0..1, 1..7, 7..8]);
    assert!(ranges.iter().all(|range| width(&text[range.clone()]) <= 2));
}

#[test]
fn a_presentation_selector_never_carries_a_line_past_its_width() {
    let lines = format::wrap_words("a\u{263A}\u{FE0F}", 2);
    assert!(lines.iter().all(|line| width(line) <= 2), "{lines:?}");
    let text = "a\u{263A}\u{FE0F}b";
    for room in 1..=4 {
        assert!(width(&format::truncate(text, room)) <= room, "truncate to {room}");
    }
}

#[test]
fn a_settings_preview_is_cut_at_a_cluster_start() {
    let emoji = "\u{2665}\u{FE0F}";
    let long = format!("{}{emoji}x", "a".repeat(79));
    assert_eq!(super::super::field::truncate(&long), format!("{}{emoji}…", "a".repeat(79)));
    let whole = format!("{}{emoji}", "a".repeat(79));
    assert_eq!(super::super::field::truncate(&whole), whole);
}

#[test]
fn fixed_rounds_an_exact_half_up_and_carries_through_a_nine() {
    assert_eq!(format::fixed(0.125, 2), "0.13");
    assert_eq!(format::fixed(0.625, 2), "0.63");
    assert_eq!(format::fixed(0.195, 2), "0.20");
}

#[test]
fn each_markdown_element_renders_as_recorded() {
    let (mut app, _events) = start("markdown-elements");
    app.ui.highlight_dialogue = false;
    let content = "# Title\n\n## Sub\n\nSome *em*, **strong**, ~~gone~~, and `code`.\nNext line.\n\n\
                   ```\nplain  code\n```\n\n> quoted\n> more\n\n- one\n- two\n  - nested\n\n\
                   1. first\n2. second\n\n- [ ] todo\n- [x] done\n\n---\n\n\
                   A [link](https://example.com), ![alt](https://img.png), and <b>html</b>.\n\n\
                   | a | bb |\n|:--|--:|\n| 1 | 2 |\n| long cell | x |";
    reply_chat(&mut app, content);
    let rule = format!("   {}", "─".repeat(app.text_width() - 3));
    let fence = format!("    plain  code{}", " ".repeat(app.text_width() - 15));
    assert_eq!(
        rendered(&app),
        [
            "   # Title",
            "   ",
            "   ## Sub",
            "   ",
            "   Some em, strong, gone, and code.",
            "   Next line.",
            "   ",
            &fence,
            "   ",
            "   ┃ quoted",
            "   ┃ more",
            "   ",
            "   • one",
            "   • two",
            "     ◦ nested",
            "   ",
            "   1. first",
            "   2. second",
            "   ",
            "   [ ] todo",
            "   [✓] done",
            "   ",
            &rule,
            "   ",
            "   A link (https://example.com), alt (https://img.png), and <b>html</b>.",
            "   ",
            "   ┌───────────┬────┐",
            "   │ a         │ bb │",
            "   ├───────────┼────┤",
            "   │ 1         │  2 │",
            "   │ long cell │  x │",
            "   └───────────┴────┘",
        ]
    );
    let muted = Style::new().fg(P.muted);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let link = Style::new().fg(P.user).add_modifier(Modifier::UNDERLINED);
    for (text, style, what) in [
        ("# ", muted, "a heading's marks"),
        ("Title", bold, "a heading"),
        ("em", italic(), "emphasis"),
        ("strong", bold, "strong"),
        ("gone", Style::new().add_modifier(Modifier::CROSSED_OUT), "strikethrough"),
        ("code", Style::new().fg(P.success), "inline code"),
        ("plain  code", Style::new().bg(P.code_fill), "a fence with no language is plain on the code fill"),
        ("┃ ", muted, "a quote's bar"),
        ("quoted", Style::new().fg(P.dim), "a quote"),
        ("• ", muted, "a bullet"),
        ("◦ ", muted, "a nested bullet"),
        ("1. ", muted, "a number"),
        ("[ ] ", muted, "a box"),
        ("✓", Style::new().fg(P.accent), "a tick"),
        (&rule[3..], Style::new().fg(P.border), "a rule"),
        ("link", link, "a link"),
        (" (https://example.com)", muted, "its target"),
        ("alt", link, "an image is its link"),
        ("a", bold, "a header cell"),
        (" │ ", muted, "a table's border"),
    ] {
        assert_eq!(style_of(&app, text), style, "{what}");
    }
}

#[test]
fn a_fence_is_highlighted_or_drawn_plain_on_its_scheme_s_code_fill() {
    let (mut app, _events) = start("markdown-fences");
    let fill = Color::Rgb(0x22, 0x25, 0x2a);
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```");
    let spans = spans_of(&app, "fn main");
    assert_eq!(spans[0], (" ".to_owned(), Style::new().bg(fill)));
    assert!(
        (spans[1..spans.len() - 1].iter()).all(|(_, style)| style.bg == Some(fill) && style.fg.is_some()),
        "{spans:?}"
    );
    assert!(spans[1].0 == "fn" && spans[1].1.fg != spans[3].1.fg, "fn and main are told apart");
    let pad = spans.last().unwrap();
    assert!(pad.0.trim().is_empty() && pad.1.bg == Some(fill), "painted to the width");
    assert!(
        spans_of(&app, "\"hi\"").iter().all(|(_, style)| style.fg != Some(P.accent)),
        "dialogue is left alone in code"
    );
    assert_eq!(rendered(&app)[1], "        \"hi\";".to_owned() + &" ".repeat(app.text_width() - 13));
    app.ui.highlight_code_syntax = false;
    let plain = Style::new().bg(fill);
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {".to_owned(), plain));
    app.ui.highlight_code_syntax = true;
    reply_chat(&mut app, "```nosuchlanguage\nfn main() {}\n```");
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {}".to_owned(), plain));
    app.ui.color_scheme = ColorScheme::AshyoDark;
    draw(&mut app, 80, 24);
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```\n\n```\nplain();\n```");
    let fill = Some(Color::Rgb(0x21, 0x24, 0x2b));
    let (code, string) = (spans_of(&app, "fn main"), spans_of(&app, "\"hi\""));
    assert!(code.iter().chain(&string).all(|(_, style)| style.bg == fill), "Ashyo Dark's fill: {code:?}");
    assert!(spans_of(&app, "plain()").iter().all(|(_, style)| style.bg == fill), "and a plain block on it");
    assert_eq!((&code[1].0[..], code[1].1.fg), ("fn", Some(Color::Rgb(0x51, 0xaf, 0xef))), "a keyword in blue");
    let hi = string.iter().find(|(text, _)| text.contains("hi")).unwrap();
    assert_eq!(hi.1.fg, Some(Color::Rgb(0x98, 0xbe, 0x65)), "a string in green");
    app.ui.color_scheme = ColorScheme::BlueMist;
    reply_chat(&mut app, "```rust\nfn main() {\n    let said = 1;\n}\n```");
    let buffer = draw(&mut app, 80, 24);
    let mist = palette(ColorScheme::BlueMist);
    let fill = Color::Rgb(0xc4, 0xc9, 0xd4);
    let y = row_of(&buffer, "fn main");
    let x = column_of(&row(&buffer, y), "fn");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].bg), (Color::Rgb(0xe4, 0x56, 0x49), fill), "Ashyo Light's keyword");
    let y = row_of(&buffer, "let said");
    let x = column_of(&row(&buffer, y), "said");
    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].bg), (mist.text, fill), "a plain identifier in Mist's text");
    assert_eq!(buffer[(0, y)].bg, mist.base, "the gutter");
}

#[test]
fn a_code_line_or_table_wider_than_its_room_is_cut_and_prose_wraps() {
    let (mut app, _events) = start("markdown-cut");
    reply_chat(
        &mut app,
        "Prose beside them wraps across rows at forty columns.\n\n\
         ```\nlet said = \"a code line far too wide for its room\";\nnext();\n```\n\n\
         | a | b |\n|---|---|\n| 1 | a cell far too wide to fit in forty |",
    );
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    assert_eq!(
        (row(&buffer, at("Prose")), row(&buffer, at("Prose") + 1)),
        ("     Prose beside them wraps across".to_owned(), "     rows at forty columns.".to_owned())
    );
    let code = at("let said");
    assert_eq!(row(&buffer, code), "      let said = \"a code line far too…");
    assert_eq!((buffer[(37, code)].symbol(), buffer[(37, code)].bg), ("…", P.code_fill), "in the fill");
    assert_eq!(row(&buffer, code + 1).trim_end(), "      next();", "the next code line on the next row");
    let table = at("┌───┬");
    assert_eq!(
        (table..table + 5).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        [
            "     ┌───┬───────────────────────────…",
            "     │ a │ b                         …",
            "     ├───┼───────────────────────────…",
            "     │ 1 │ a cell far too wide to fit…",
            "     └───┴───────────────────────────…",
        ],
        "the border counts in the width, so the right edge is cut"
    );
    assert!((table..table + 5).all(|y| fg_at(&buffer, 37, y) == P.border), "the cut in the border's style");
}

#[test]
fn a_quote_and_its_wrapped_rows_draw_a_heavy_bar_repeated_when_nested() {
    let (mut app, _events) = start("markdown-quote-bar");
    draw(&mut app, 40, 30);
    reply_chat(&mut app, "> A quoted line that wraps at forty columns.\n>\n> > Nested.");
    let buffer = draw(&mut app, 40, 30);
    let at = row_of(&buffer, "A quoted");
    assert_eq!(
        (at..at + 4).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        ["     ┃ A quoted line that wraps at", "     ┃ forty columns.", "     ┃", "     ┃ ┃ Nested."]
    );
}

#[test]
fn a_streamed_reply_parses_only_its_pending_block() {
    let (mut app, events) = start("markdown-streaming");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let streamed = |app: &App| -> Vec<String> {
        (all_rows(app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect()
    };
    let send = |app: &mut App, text: &str| {
        events.send(delta(&chat_id, Uuid::nil(), text)).unwrap();
        app.drain_events();
    };
    send(&mut app, "# Head\n\nFirst paragraph.\n\n```rust\nfn main");
    assert_eq!(
        blocks_rendered(|| {
            all_rows(&app);
        }),
        3,
        "the heading, the paragraph, and the pending fence"
    );
    let before = streamed(&app);
    assert_eq!(&before[..4], ["   # Head", "   ", "   First paragraph.", "   "]);
    assert_eq!(spans_of(&app, "fn main")[1].0, "fn", "the open fence is terminated and highlighted");
    assert_eq!(
        blocks_rendered(|| {
            all_rows(&app);
        }),
        0,
        "nothing new, nothing parsed"
    );
    for text in ["() {", "\n    body();", "\n}"] {
        send(&mut app, text);
        assert_eq!(
            blocks_rendered(|| {
                all_rows(&app);
            }),
            1,
            "only the pending fence after {text:?}"
        );
        assert_eq!(streamed(&app)[..4], before[..4], "the committed blocks unchanged");
    }
    assert_eq!((streamed(&app).iter()).filter(|row| row.contains("fn main() {") || row.contains("body();")).count(), 2);
}

#[test]
fn a_rendering_takes_one_line_as_its_whole_list_holds_it() {
    let text = "# Head\n\n[r]: https://x\n\nFirst\nparagraph.\n\n- one\n- two\n\n```rust\nfn main";
    for markdown in [true, false] {
        let flags = Flags { markdown, dialogue: true, code: true, scheme: ColorScheme::AshyoDark };
        let mut rendering = Rendering::new(flags, Style::new());
        rendering.update(text, Style::new(), flags, true);
        let lines = rendering.lines();
        assert!(lines.len() > 8);
        for n in 0..lines.len() + 2 {
            assert_eq!(rendering.line(n), lines.get(n).copied(), "line {n} with markdown {markdown}");
        }
    }
}

#[test]
fn an_unfinished_link_streams_as_its_text_alone() {
    let flags = Flags { markdown: true, dialogue: true, code: true, scheme: ColorScheme::AshyoDark };
    for (text, shown) in [
        ("She nods. [OOC: let us pause", "She nods. OOC: let us pause"),
        ("See [the docs](https://exa", "See the docs"),
    ] {
        let mut rendering = Rendering::new(flags, Style::new());
        rendering.update(text, Style::new(), flags, true);
        let lines: Vec<String> = rendering.lines().iter().map(|line| line.text()).collect();
        assert_eq!(lines, [shown], "{text:?}");
    }
}

#[test]
fn with_markdown_off_paragraphs_split_on_blank_lines() {
    let (mut app, _events) = start("markdown-plain");
    app.ui.render_markdown = false;
    app.ui.highlight_dialogue = false;
    reply_chat(&mut app, "# Not *a* heading\nsecond line\n\n\n\n[x](y)\r\n\r\n  indented");
    assert_eq!(rendered(&app), ["   # Not *a* heading", "   second line", "   ", "   [x](y)", "   ", "     indented"]);
}

#[test]
fn ashyo_dark_draws_headings_and_roleplay_in_doom_one_s_hues() {
    let (mut app, _events) = start("markdown-ashyo");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    draw(&mut app, 80, 24);
    reply_chat(&mut app, "# Title\n\n\"Hi,\" she said, *waving*.");
    let red = Color::Rgb(0xff, 0x6c, 0x6b);
    assert_eq!(style_of(&app, "Title"), Style::new().fg(red).add_modifier(Modifier::BOLD), "a heading in red, bold");
    assert_eq!(style_of(&app, "Hi,").fg, Some(Color::Rgb(0x51, 0xaf, 0xef)), "dialogue in the accent");
    assert_eq!(
        style_of(&app, "waving"),
        Style::new().fg(palette(ColorScheme::AshyoDark).dim).add_modifier(Modifier::ITALIC),
        "an action italic in dim, without the dim attribute"
    );
}

#[test]
fn dialogue_is_highlighted_as_the_parser_reads_it() {
    let (mut app, _events) = start("markdown-dialogue");
    let plain = Style::new();
    let quote = Style::new().fg(P.dim);
    let s = |text: &str, style: Style| (text.to_owned(), style);
    type Case<'a> = (&'a str, &'a str, Vec<(String, Style)>, &'a str);
    let cases: [Case; 6] = [
        (
            "\"Hi,\" she said.",
            "she said",
            vec![s("\"", dialogue()), s("Hi,", dialogue()), s("\"", dialogue()), s(" she said.", plain)],
            "a quote",
        ),
        ("He said \"hi and left.", "left", vec![s("He said \"hi and left.", plain)], "no closer"),
        (
            "\u{201c}Hi\" x \u{201d} done",
            "done",
            vec![s("\u{201c}", dialogue()), s("Hi", dialogue()), s("\"", dialogue()), s(" x \u{201d} done", plain)],
            "a quote opens only before its own closer, and any quote closes dialogue",
        ),
        (
            "\"Look *here* now\" and _waves_ at _\"you\"_.",
            "waves",
            vec![
                s("\"", dialogue()),
                s("Look ", dialogue()),
                s("here", dialogue().patch(italic())),
                s(" now", dialogue()),
                s("\"", dialogue()),
                s(" and ", plain),
                s("waves", action()),
                s(" at ", plain),
                s("\"", italic().patch(dialogue())),
                s("you", italic().patch(dialogue())),
                s("\"", italic().patch(dialogue())),
                s(".", plain),
            ],
            "markdown's emphasis: in dialogue, an action, and quoted",
        ),
        (
            "- \"Item,\" she said.",
            "Item",
            vec![
                s("• ", Style::new().fg(P.muted)),
                s("\"", dialogue()),
                s("Item,", dialogue()),
                s("\"", dialogue()),
                s(" she said.", plain),
            ],
            "a list item",
        ),
        (
            "> *sighs* \"Quote.\"",
            "sighs",
            vec![
                s("┃ ", Style::new().fg(P.muted)),
                s("sighs", quote.patch(action())),
                s(" ", quote),
                s("\"", quote.patch(dialogue())),
                s("Quote.", quote.patch(dialogue())),
                s("\"", quote.patch(dialogue())),
            ],
            "a block quote",
        ),
    ];
    for (said, anchor, expected, why) in &cases {
        reply_chat(&mut app, said);
        let spans = spans_of(&app, anchor);
        let from = spans.len().saturating_sub(expected.len());
        assert_eq!(&spans[from..], &expected[..], "{why}");
    }
    reply_chat(&mut app, "```\n\"code\" *stars*\n```");
    assert_eq!(spans_of(&app, "code")[1], s("\"code\" *stars*", Style::new().bg(P.code_fill)), "a fence is left alone");
    app.ui.render_markdown = false;
    reply_chat(&mut app, "*waves* \"Hi *you*,\" 2 * 3\nnext\n\nOne \"two");
    assert_eq!(
        spans_of(&app, "waves"),
        [
            s("waves", action()),
            s(" ", plain),
            s("\"", dialogue()),
            s("Hi ", dialogue()),
            s("you", dialogue().patch(italic())),
            s(",", dialogue()),
            s("\"", dialogue()),
            s(" 2 * 3", plain),
        ],
        "a literal * without another after it stays"
    );
    assert_eq!(spans_of(&app, "two"), [s("One \"two", plain)], "each paragraph on its own");
}

#[test]
fn a_rendering_is_cached_until_its_inputs_change() {
    let (mut app, _events) = start("markdown-cache");
    let id = app.runtime.create_chat(None);
    add_model_turn(&app, &id, "One.\n\nTwo.", "*Thinks.*");
    open_chat(&mut app, &id);
    shown_chat_mut(&mut app).open = Some(true);
    let drawn = |app: &mut App| {
        blocks_rendered(|| {
            draw(app, 80, 24);
        })
    };
    assert_eq!(drawn(&mut app), 3);
    assert_shows(&mut app, "    Thinks.");
    assert_eq!(drawn(&mut app), 0, "cached");
    app.ui.highlight_dialogue = false;
    assert_eq!((drawn(&mut app), drawn(&mut app)), (3, 0), "a flag changed, then cached again");
    let turn = shown_chat(&app).turns[0].clone();
    let message = turn.active().unwrap().id();
    app.perform(Action::EditMessage(turn.id, message, "One.\n\nThree.".to_owned()));
    assert_eq!((drawn(&mut app), drawn(&mut app)), (2, 0), "the content changed");
    app.perform(Action::EditReasoning(turn.id, message, "Thinks more.".to_owned()));
    assert_eq!(drawn(&mut app), 1, "the reasoning changed");
    assert_shows(&mut app, "    Thinks more.");
}

#[test]
fn an_appearance_change_renders_the_transcript_and_its_cards_again() {
    let (mut app, _events) = start("markdown-appearance");
    let id = app.runtime.create_chat(None);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, content_duration: 2.0, ..Figures::default() });
    add_model_turn(&app, &id, "A [link](https://example.com).", "");
    open_chat(&mut app, &id);
    let (name, time) = participant_and_time(&app);
    assert_shows(&mut app, &format!("#1 {name} · {time} · koboldcpp · m"));
    assert_shows(&mut app, "  A link (https://example.com).");
    open_settings(&mut app, Category::Appearance);
    for label in ["Show message indices", "Show message token count", "Show message duration", "Render markdown"] {
        select_row(&mut app, label, 0);
        press(&mut app, &[KeyCode::Enter]);
    }
    pick(&mut app, "Message timing", 0, "Under header");
    press(&mut app, &[KeyCode::Esc]);
    assert!(app.boxes.is_empty());
    assert_shows(&mut app, &format!("{name} · {time} · koboldcpp · m · 20t · 2.00s"));
    assert_hides(&mut app, "#1 ");
    assert_shows(&mut app, "  Token rate: 10.0 t/s");
    assert_shows(&mut app, "  A [link](https://example.com).");
}

#[test]
fn a_drag_over_rendered_rows_copies_the_markdown_as_said() {
    let (mut app, _events) = start("markdown-selection");
    let said = "**Bold** start of a line that wraps across rows at forty columns.\n\n\
                - An item.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n---\n\nThe end.";
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    assert_eq!(row(&buffer, at("Bold")), "     Bold start of a line that wraps");
    assert_eq!(row(&buffer, at("An item")), "     • An item.");
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(
        drag_select(&mut app, (2, at("Bold")), (39, at("The end"))),
        said,
        "from before the first row's text to past the last's, marks, bullet, table, and rule and all"
    );
    assert_eq!(
        drag_select(&mut app, (6, at("Bold")), (10, at("Bold"))),
        "old** s",
        "a drag inside a line copies the markdown between the two characters"
    );
    assert_eq!(drag_select(&mut app, (5, at("Bold")), (8, at("Bold"))), "Bold");
    let across = row(&buffer, at("across")).find("across").unwrap() as u16;
    assert_eq!(
        drag_select(&mut app, (across, at("across")), (7, at("An item"))),
        &said[from("across")..from("- An") + 3],
        "across rows, from the first character's byte to the last's"
    );
    let table = at("┌───┬");
    assert_eq!(
        drag_select(&mut app, (2, table), (39, table + 5)),
        &said[from("| a")..from("| 3 | 4 |") + 9],
        "the whole grid copies as its markdown"
    );
    for y in [table, table + 2, table + 5] {
        assert_eq!(drag_select(&mut app, (5, y), (13, y)), "", "a table's border has no text of its own");
    }
    assert_eq!(
        drag_select(&mut app, (7, at("a │ b")), (7, at("1 │ 2"))),
        &said[from("a |")..from("1 |") + 1],
        "the border keeps the selection whole"
    );
    let cut = "let a = \"a code line far too wide for its room\";";
    reply_chat(&mut app, &format!("```rust\n{cut}\nlet b = 2;\n```"));
    let buffer = draw(&mut app, 40, 30);
    let at = row_of(&buffer, "let a");
    assert_eq!(drag_select(&mut app, (2, at), (39, at)), cut, "a cut row copies its whole line as said");
    assert_eq!(drag_select(&mut app, (6, at), (36, at)), &cut[..31], "short of the … only the cells covered");
}

#[test]
fn the_selection_band_covers_only_the_text_a_copy_takes() {
    let (mut app, _events) = start("selection-band");
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let selection = palette(ColorScheme::AshyoDark).selection;
    reply_chat(&mut app, "A paragraph that wraps across rows at forty columns.\n\n- An item.\n\nThe end.");
    let buffer = draw(&mut app, 40, 30);
    let (first, last) = (row_of(&buffer, "A paragraph"), row_of(&buffer, "The end"));
    drag(&mut app, (2, first), (39, last));
    let buffer = draw(&mut app, 40, 30);
    let band = |y: u16| {
        let x: Vec<u16> = (0..40).filter(|&x| buffer[(x, y)].bg == selection).collect();
        x.first().map(|&from| (from, x.len() as u16))
    };
    let bands: Vec<_> = (first..=last).map(band).collect();
    assert_eq!(
        bands,
        [Some((5, 29)), Some((5, 22)), None, Some((7, 8)), None, Some((5, 8))],
        "from the text column after the card indent and the bullet lead to the text end, the blank rows bare"
    );
}

#[test]
fn crlf_and_non_ascii_text_renders_and_copies_as_said() {
    let (mut app, events) = start("markdown-crlf");
    let said =
        "# Café ☕\r\n\r\nNaïve **bôld** téxt\r\nsécond line\r\n\r\n- ítem\r\n\r\n```\r\ncödé\r\n```\r\n\r\nÉnd.";
    reply_chat(&mut app, said);
    let fence = format!("    cödé{}", " ".repeat(app.text_width() - 8));
    assert_eq!(
        rendered(&app),
        [
            "   # Café ☕",
            "   ",
            "   Naïve bôld téxt",
            "   sécond line",
            "   ",
            "   • ítem",
            "   ",
            &fence,
            "   ",
            "   Énd."
        ]
    );
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    let from = |text: &str| said.find(text).unwrap();
    assert_eq!(drag_select(&mut app, (2, at("Café")), (39, at("Énd"))), said);
    assert_eq!(
        drag_select(&mut app, (7, at("Naïve")), (12, at("Naïve"))),
        &said[from("ïve")..from("bôld") + "bô".len()]
    );
    assert_eq!(
        drag_select(&mut app, (9, at("Naïve")), (7, at("sécond"))),
        &said[from("e **")..from("sécond") + "séc".len()],
        "across a line ending said as \\r\\n"
    );
    assert_eq!(drag_select(&mut app, (7, at("cödé")), (8, at("cödé"))), "öd");
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["Ünï **cödé** one\r", "\ntwo é\r", "\r", "\nthree"] {
        events.send(delta(&chat_id, Uuid::nil(), text)).unwrap();
        app.drain_events();
        all_rows(&app);
    }
    let rows: Vec<String> =
        (all_rows(&app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect();
    assert_eq!(rows, ["   Ünï cödé one", "   two é", "   ", "   three"]);
}

#[test]
fn copying_a_whole_code_block_or_into_or_out_of_one_keeps_its_fences() {
    let (mut app, _events) = start("markdown-fence-copy");
    let said = "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.";
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    let (begin, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    let code = "let a = 1;\nlet b = 2;\nlet c = 3;";
    assert_eq!(drag_select(&mut app, begin("let a"), end("let c = 3;")), format!("```rust\n{code}\n```"), "whole");
    assert_eq!(drag_select(&mut app, begin("let a"), end("let b = 2;")), code[..21], "short of the whole");
    assert_eq!(drag_select(&mut app, begin("Before"), end("After the code.")), said, "through it");
    assert_eq!(
        drag_select(&mut app, begin("Before"), end("let b = 2;")),
        "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\n```",
        "into it"
    );
    assert_eq!(
        drag_select(&mut app, begin("let b"), end("After the code.")),
        "```rust\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.",
        "out of it"
    );
    reply_chat(&mut app, "~~~python\nx = 1\ny = 2\n~~~\n\n> ```rust\n> let q = 1;\n> let r = 2;\n> ```");
    let buffer = draw(&mut app, 40, 30);
    let (begin, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    assert_eq!(drag_select(&mut app, begin("x = 1"), end("y = 2")), "~~~python\nx = 1\ny = 2\n~~~");
    let bar = (column_of(&row(&buffer, begin("let q").1), "┃"), begin("let q").1);
    assert_eq!(drag_select(&mut app, bar, end("let r = 2;")), "> ```rust\n> let q = 1;\n> let r = 2;\n> ```");
    reply_chat(&mut app, "Cut off.\n\n````rust extra\nlet a = 1;\nlet b = 2;");
    let buffer = draw(&mut app, 40, 30);
    let (begin, end) = (|text| reach(&buffer, text, false), |text| reach(&buffer, text, true));
    assert_eq!(
        drag_select(&mut app, begin("let a"), end("let b = 2;")),
        "````rust extra\nlet a = 1;\nlet b = 2;\n````"
    );
}

#[test]
fn each_reading_format_centers_the_prose_at_its_measure() {
    use ashyo::config::ReadingFormat::{Accessible, Classic, Fast, Narrow};
    let (mut app, _events) = start("reading-format");
    measured_chat(&mut app);
    for (format, measure) in [(Narrow, 45), (Classic, 66), (Accessible, 80), (Fast, 100)] {
        app.ui.reading_format = format;
        let buffer = draw(&mut app, 160, 40);
        let x = (160 - measure) / 2;
        let header = row_of(&buffer, "#2 User");
        let mut expected = vec![format!("{}┃ #2 User", " ".repeat(x - 5))];
        expected.extend(measured_rows(x, measure));
        let shown: Vec<String> = (header..header + expected.len() as u16).map(|y| row(&buffer, y)).collect();
        assert_eq!(shown, expected, "{format:?}: the index right-aligned left of x, the bar two cells left of it");
    }
    app.ui.reading_format = Classic;
    let buffer = draw(&mut app, 160, 40);
    let first = row_of(&buffer, "Reading");
    assert_eq!(drag_select(&mut app, (47 + 8, first), (47 + 14, first)), "formats", "a drag selects centered text");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Tab]);
    let buffer = draw(&mut app, 160, 40);
    let header = row_of(&buffer, "#1 User");
    assert_eq!(cells(&buffer, header + 1, 44, 46), "╭─", "the menu at the header's first cell");
}

#[test]
fn a_reading_format_yields_to_the_outdent_and_lays_out_full_width_on_a_narrow_screen() {
    use ashyo::config::ReadingFormat::{FullWidth, Narrow};
    let (mut app, _events) = start("reading-narrow");
    measured_chat(&mut app);
    app.ui.reading_format = Narrow;
    let body = |app: &mut App, width: u16| -> Vec<String> {
        let buffer = draw(app, width, 40);
        let y = row_of(&buffer, "Reading");
        (y..buffer.area.height).map(|y| row(&buffer, y)).take_while(|line| line.contains(char::is_alphabetic)).collect()
    };
    assert_eq!(body(&mut app, 52), measured_rows(5, 45), "x pushed right of the outdent");
    assert_eq!(body(&mut app, 51), measured_rows(5, 44), "full width once x + M passes the edge");
    let narrow = rows(&draw(&mut app, 51, 40));
    app.ui.reading_format = FullWidth;
    assert_eq!(rows(&draw(&mut app, 51, 40)), narrow, "cell for cell");
    app.ui.reading_format = Narrow;
    assert_eq!(body(&mut app, 160), measured_rows(57, 45), "centered again on a resize back");
}

#[test]
fn a_figure_wider_than_the_measure_is_centered_across_the_screen() {
    let (mut app, _events) = start("reading-figure");
    app.ui.show_message_timestamps = false;
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    let cell = "a cell sixty cells wide, whose needle sits well past measure";
    let wide = format!("let wide = \"{}\";", "w".repeat(110));
    reply_chat(
        &mut app,
        &format!("Some prose.\n\n| a | b |\n|---|---|\n| 1 | {cell} |\n\n```\nshort();\n```\n\n```\n{wide}\n```"),
    );
    to_transcript(&mut app);
    let buffer = draw(&mut app, 100, 40);
    let margin = |width: usize| " ".repeat(width);
    assert_eq!(row(&buffer, row_of(&buffer, "Some prose.")), format!("{}┃    Some prose.", margin(22)));
    let table = row_of(&buffer, "┌───┬");
    assert_eq!(
        (table..table + 5).map(|y| row(&buffer, y)).collect::<Vec<_>>(),
        [
            format!("{}┌───┬{}┐", margin(16), "─".repeat(62)),
            format!("{}│ a │ b{}│", margin(16), margin(60)),
            format!("{}├───┼{}┤", margin(16), "─".repeat(62)),
            format!("{}│ 1 │ {cell} │", margin(16)),
            format!("{}└───┴{}┘", margin(16), "─".repeat(62)),
        ],
        "one block at max(2, ⌊(W − 68) / 2⌋), border and columns intact"
    );
    assert_ne!(fg_at(&buffer, 22, table + 3), P.accent, "no bar on a row whose figure covers its column");
    let short = row(&buffer, row_of(&buffer, "short();"));
    assert_eq!((column_of(&short, "short();"), &short[..22]), (28, margin(22).as_str()), "a fitting block stays at x");
    assert_eq!(buffer[(22, row_of(&buffer, "short();"))].symbol(), "┃");
    let code = row_of(&buffer, "let wide");
    assert_eq!(cells(&buffer, code, 0, 99), format!("   {}… ", &wide[..94]), "at the gutter, cut at R");
    assert_eq!(drag_select(&mut app, (22, table + 3), (27, table + 3)), "a cell", "a figure's rows start at its edge");
    find(&mut app, "needle");
    let buffer = draw(&mut app, 100, 40);
    let y = row_of(&buffer, "1 │ a cell");
    let at = 22 + column_of(cell, "needle");
    assert_eq!((buffer[(at - 1, y)].bg == P.accent, buffer[(at, y)].bg), (false, P.accent), "the match");
}

#[test]
fn notes_the_empty_line_and_the_spinner_start_at_the_measure() {
    let (mut app, _events) = start("reading-notes");
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    new_chat(&mut app);
    let buffer = draw(&mut app, 100, 30);
    assert_eq!(row(&buffer, row_of(&buffer, "No messages")), format!("{}No messages yet.", " ".repeat(27)));
    let failure = "the provider refused the request, so nothing was sent and no reply was received";
    shown_chat_mut(&mut app).note(Report::Failure(failure.to_owned()));
    set_live(&mut app, Generate::Send(String::new()));
    let buffer = draw(&mut app, 100, 30);
    let note = row_of(&buffer, "error:");
    let expected: Vec<String> = (wrap(&format!("error: {failure}"), 45).iter())
        .map(|line| format!("{}{line}", " ".repeat(27)).trim_end().to_owned())
        .collect();
    assert_eq!((note..note + expected.len() as u16).map(|y| row(&buffer, y)).collect::<Vec<_>>(), expected);
    assert_eq!(row(&buffer, app.layout.transcript + 1), format!("{}⠋ Generating… 0s", " ".repeat(27)));
}

#[test]
fn a_frame_renders_and_wraps_only_the_blocks_it_shows() {
    let (mut app, _events) = start("virtual-frame");
    long_chat(&mut app, 200);
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "three paragraphs of each of the three blocks under the window");
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "the same window again");
    to_transcript(&mut app);
    let wraps = chat::WRAPPED_BODIES.with(Cell::get);
    let rendered = blocks_rendered(|| {
        press(&mut app, &[KeyCode::Home]);
        draw(&mut app, 80, 24);
    });
    assert_eq!((rendered, chat::WRAPPED_BODIES.with(Cell::get) - wraps), (9, 3), "the top's three, built at the key");
    assert_eq!(costs(&mut app, 80, 24), (0, 0));
}

#[test]
fn a_delete_move_or_insert_rebuilds_no_surviving_body() {
    let (mut app, events) = start("virtual-reorder");
    let id = long_chat(&mut app, 200);
    to_transcript(&mut app);
    costs(&mut app, 80, 24);
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 0 ")]));
    settle(&mut app);
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "a delete above the window");
    let buffer = draw(&mut app, 80, 24);
    let y = row_of(&buffer, "Turn 199 opens");
    assert!(row(&buffer, y - 2).contains("#199 Assistant"), "renumbered: {}", row(&buffer, y - 2));
    assert_eq!(buffer[(0, y)].symbol(), "┃", "the mark on the newest");
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 199 ")], 197));
    settle(&mut app);
    assert_eq!(costs(&mut app, 80, 24), (0, 0), "a move within the window");
    let buffer = draw(&mut app, 80, 24);
    let (moved, passed) = (row_of(&buffer, "Turn 199 opens"), row_of(&buffer, "Turn 198 opens"));
    assert!(moved < passed && row(&buffer, moved - 2).contains("#198 ") && row(&buffer, passed - 2).contains("#199 "));
    assert!(buffer[(0, moved)].symbol() == "┃" && buffer[(0, passed)].symbol() != "┃", "the mark goes with it");
    let added = add_model_turn(&app, &id, "Turn 200 opens.\n\nIt goes on.\n\nIt closes.", "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    assert_eq!(costs(&mut app, 80, 24), (3, 1), "the inserted block's body alone");
    assert_shows(&mut app, "#200 Assistant");
    let renumbered = chat::RENUMBERED_TURNS.with(Cell::get);
    command(&mut app, "/delete 196-198");
    settle(&mut app);
    assert_eq!(chat::RENUMBERED_TURNS.with(Cell::get) - renumbered, 2, "three gone, the two below renumbered");
}

#[test]
fn a_change_lays_out_only_what_it_changed_and_leaves_what_a_whole_layout_would() {
    let (mut app, _events) = start("virtual-relay");
    let id = app.runtime.create_chat(None);
    for n in 0..40 {
        match n % 3 {
            0 => drop(add_user_turn(&app, &id, &format!("Turn {n} asks.\n\nAt length."))),
            1 => drop(add_model_turn(&app, &id, &format!("Turn {n} answers."), "")),
            _ => drop(add_model_turn(&app, &id, &format!("Turn {n} thinks it over."), &format!("Turn {n} reasons."))),
        }
    }
    open_chat(&mut app, &id);
    to_transcript(&mut app);
    draw(&mut app, 80, 24);
    let spot = |app: &App, said: &str| {
        let turn = turn_id(app, said);
        app.runtime.with_chat(&id, |chat| chat.spot(turn).unwrap()).unwrap()
    };
    let leaf = Some(spot(&app, "Turn 39 "));
    let step = |app: &mut App, why: &str, change: &dyn Fn(&mut App)| {
        let laid = chat::LAID_BLOCKS.with(Cell::get);
        change(app);
        settle(app);
        draw(app, 80, 24);
        let laid = chat::LAID_BLOCKS.with(Cell::get) - laid;
        let shown = |blocks: &chat::Blocks| -> Vec<_> {
            (0..blocks.len()).map(|at| (blocks.list()[at].clone(), blocks.height(at))).collect()
        };
        let whole = shown_chat(app).blocks(&app.look());
        assert_eq!(shown(&shown_transcript(app).blocks), shown(&whole), "{why}: as a whole layout leaves it");
        laid
    };
    let third = turn_id(&app, "Turn 3 ");
    assert_eq!(step(&mut app, "a delete near the top", &|app| app.perform(Action::DeleteTurns(vec![third]))), 0);
    let moved = turn_id(&app, "Turn 10 ");
    let laid = step(&mut app, "a move down by one", &|app| app.perform(Action::MoveTurns(vec![moved], 10)));
    assert_eq!(laid, 2, "the two turns that traded places");
    let failure = Report::Failure("It failed.".to_owned());
    assert_eq!(step(&mut app, "a failure note", &|app| app.report(failure.clone())), 1, "the note alone");
    let back = step(&mut app, "a switch back to the first branch", &|app| app.perform(Action::SwitchLeaf(leaf)));
    assert_eq!(back, 10, "the nine turns between the shared ends, and the note now before the last turn");
    let middle = spot(&app, "Turn 20 ");
    step(&mut app, "a switch into the middle", &|app| app.perform(Action::SwitchLeaf(Some(middle))));
    let reasoned = shown_chat(&app)
        .turns
        .iter()
        .filter(|turn| turn.active().and_then(Message::model).is_some_and(|model| !model.reasoning.is_empty()))
        .count();
    assert_eq!(step(&mut app, "Ctrl+O", &|app| ctrl(app, 'o')), reasoned, "the blocks with reasoning alone");
    let fold = |app: &mut App| {
        mark(app, shown_chat(app).place(turn_id(app, "Turn 17 ")).unwrap());
        act(app, "Fold reasoning");
    };
    assert_eq!(step(&mut app, "one block's fold", &fold), 1, "that block alone");
    step(&mut app, "a switch back to the leaf", &|app| app.perform(Action::SwitchLeaf(leaf)));
    let newest = shown_chat(&app).turns.back().unwrap().id;
    let laid = step(&mut app, "deleting the newest", &|app| app.perform(Action::DeleteTurns(vec![newest])));
    assert_eq!(laid, 1, "the turn that became the newest");
    let (top, low) = (turn_id(&app, "Turn 1 "), turn_id(&app, "Turn 30 "));
    let laid = step(&mut app, "a delete and a move with no frame between", &|app| {
        app.perform(Action::DeleteTurns(vec![top]));
        settle(app);
        app.perform(Action::MoveTurns(vec![low], 25));
    });
    assert_eq!(laid, 30, "both changes and the turns between them, laid as one range");
}

#[test]
fn a_scheme_change_restyles_the_window_and_keeps_every_height() {
    let (mut app, _events) = start("virtual-scheme");
    long_chat(&mut app, 200);
    costs(&mut app, 80, 24);
    let shown = |app: &mut App| (rows(&draw(app, 80, 24)), shown_transcript(app).blocks.total());
    let before = shown(&mut app);
    app.ui.color_scheme = ColorScheme::RoseGraphite;
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "the window's bodies alone");
    assert_eq!(shown(&mut app), before, "no height moves");
    open_settings(&mut app, Category::Appearance);
    select_row(&mut app, "Theme colors", 0);
    press(&mut app, &[KeyCode::Enter, KeyCode::Down]);
    assert!(board(&mut app).previewed_scheme().is_some_and(|scheme| scheme != ColorScheme::RoseGraphite));
    let total = before.1;
    assert_eq!(costs(&mut app, 80, 24), (9, 3), "the preview renders the window's bodies alone");
    assert_eq!(shown_transcript(&app).blocks.total(), total);
}

#[test]
fn a_delta_rewraps_only_the_live_block_at_any_length() {
    let (mut app, _events) = start("virtual-stream");
    let id = long_chat(&mut app, 200);
    costs(&mut app, 80, 24);
    set_live(&mut app, Generate::Send(String::new()));
    let mut reply = add_model_turn(&app, &id, "", "");
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    for content in ["Once", " upon", " a time."] {
        app.handle_event(delta(&id, reply.id, content));
        assert_eq!(costs(&mut app, 80, 24).1, 1, "the live card's body alone after {content:?}");
    }
    reword(&mut reply, "Once upon a time.");
    app.handle_event(turn_event!(Finished, &id, reply.clone()));
    costs(&mut app, 80, 24);
    set_live(&mut app, Generate::Continue(reply.id));
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    for content in [" The end", " came."] {
        app.handle_event(delta(&id, reply.id, content));
        assert_eq!(costs(&mut app, 80, 24).1, 1, "the continued turn's body alone after {content:?}");
    }
    assert_shows(&mut app, "  Once upon a time. The end came.");
}

#[test]
fn a_delta_rewraps_only_the_rows_it_changed_into_the_rows_a_full_wrap_gives() {
    let (mut app, _events) = start("stream-rows");
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    let words = |text: &str| text.split_inclusive(' ').map(str::to_owned).collect::<Vec<_>>();
    let mut prose = Vec::new();
    for n in 0..6 {
        prose.extend(words(&format!("\n\nParagraph {n} says \"it goes on\" while *it* wraps.")));
    }
    prose.extend(words(&format!("\n\nOne paragraph that runs{}", " on and".repeat(40))));
    prose.extend(["\n\n\u{200B} ", " hello"].map(str::to_owned));
    for length in 36..48 {
        prose.extend([format!("\n\n{}", "x".repeat(length)), " &amp".to_owned(), ";".to_owned(), " y".to_owned()]);
    }
    let code = format!("\n{}", "a wide line of code ".repeat(4));
    let fence = ["\n\n```", "\nshort", "\nlonger line", &code, "\nback", "\n```", "\n\nAfter."].map(str::to_owned);
    for markdown in [true, false] {
        app.ui.render_markdown = markdown;
        let id = app.runtime.create_chat(None);
        let turn = add_model_turn(&app, &id, "It began.", "");
        open_chat(&mut app, &id);
        set_live(&mut app, Generate::Continue(turn.id));
        app.handle_event(turn_event!(Start, &id, turn.clone()));
        let mut most = 0;
        for (n, piece) in prose.iter().chain(&fence).enumerate() {
            app.handle_event(delta(&id, turn.id, piece));
            let (rows, built) = (chat::WRAPPED_ROWS.with(Cell::get), chat::BUILT_BLOCKS.with(Cell::get));
            let (session, look, visible) = app.session().expect("a chat is shown");
            session.lay_out(&look, visible);
            assert_eq!(chat::BUILT_BLOCKS.with(Cell::get), built, "the streamed block measured from its body");
            draw(&mut app, 60, 30);
            if (1..prose.len()).contains(&n) {
                most = most.max(chat::WRAPPED_ROWS.with(Cell::get) - rows);
            }
            let streamed = all_rows(&app);
            draw(&mut app, 61, 30);
            draw(&mut app, 60, 30);
            assert_eq!(all_rows(&app), streamed, "a full wrap after {piece:?}, Markdown {markdown}");
        }
        assert_eq!((all_rows(&app).len() > 60, most), (true, 3), "the rows a delta wraps, Markdown {markdown}");
        shown_chat_mut(&mut app).live = None;
    }
}

#[test]
fn a_send_that_streamed_reasoning_and_then_failed_expands_the_last_reasoning_kept() {
    let (mut app, _events) = start("reasoning-failed");
    app.ui.reasoning_display = ashyo::config::ReasoningDisplay::LastExpanded;
    let id = app.runtime.create_chat(None);
    add_user_turn(&app, &id, "First.");
    add_model_turn(&app, &id, "Answered.", "Kept thought.");
    add_user_turn(&app, &id, "Second.");
    open_chat(&mut app, &id);
    let elsewhere = app.runtime.create_chat(None);
    let reply = add_model_turn(&app, &elsewhere, "", "");
    set_live(&mut app, Generate::Send(String::new()));
    app.handle_event(turn_event!(Start, &id, reply.clone()));
    let mut thought = delta(&id, reply.id, "");
    if let StreamEvent::Delta { reasoning, .. } = &mut thought {
        *reasoning = "Live thought.".to_owned();
    }
    app.handle_event(thought);
    assert_shows(&mut app, "Live thought.");
    assert_hides(&mut app, "Kept thought.");
    app.handle_event(StreamEvent::Failed { chat_id: id.clone(), error: Error::ApiKeyRequired });
    assert_shows(&mut app, "Kept thought.");
}

#[test]
fn a_frame_lays_out_the_transcript_only_when_it_changes() {
    let costs = |(mut app, _events): (App, _), count: usize| {
        let id = app.runtime.create_chat(None);
        add_long_turns(&app, &id, 0..count);
        let tail = add_turn(&app, &id, |chat| {
            let mut message = ModelMessage::new(chat, &Config::default());
            message.content = Arc::new("Swiped.".into());
            Message::Model(Box::new(message))
        });
        app.runtime
            .with_chat(&id, |chat| {
                let message = Message::Model(Box::new(ModelMessage::new(chat, &Config::default())));
                let turns = Arc::make_mut(&mut chat.turns);
                let turn = turns.iter_mut().find(|turn| turn.id == tail.id).unwrap();
                Arc::make_mut(turn).append_item(message);
            })
            .unwrap();
        let mut spent = Vec::new();
        let mut step = |app: &mut App, why: &'static str, change: &dyn Fn(&mut App)| {
            let counters = [&chat::RENUMBERED_TURNS, &chat::LAID_BLOCKS];
            let before = counters.map(|counter| counter.with(Cell::get));
            change(app);
            draw(app, 80, 24);
            let after = counters.map(|counter| counter.with(Cell::get));
            spent.push((why, [0, 1].map(|n| after[n] - before[n])));
        };
        step(&mut app, "opened", &|app| open_chat(app, &id));
        step(&mut app, "idle", &|_| {});
        step(&mut app, "typing, a click and a scroll", &|app| {
            type_text(app, "typed");
            click(app, 10, 3);
            press(app, &[KeyCode::PageUp]);
            app.composer.take();
        });
        step(&mut app, "a disable", &|app| app.perform(Action::SetTurnsEnabled(vec![tail.id], false)));
        step(&mut app, "an enable", &|app| app.perform(Action::SetTurnsEnabled(vec![tail.id], true)));
        step(&mut app, "a swipe", &|app| app.perform(Action::CycleTurn(tail.id, ashyo::runtime::Direction::Left)));
        step(&mut app, "an edit opened", &|app| act(app, "Edit"));
        step(&mut app, "a key in it", &|app| press(app, &[KeyCode::Char('!')]));
        step(&mut app, "the edit saved", &|app| press(app, &[KeyCode::Enter]));
        let continued = app.runtime.turn_view(&id, tail.id).unwrap();
        step(&mut app, "a continue starts", &|app| {
            set_live(app, Generate::Continue(continued.id));
            app.handle_event(turn_event!(Start, &id, continued.clone()));
        });
        step(&mut app, "a chunk grows the newest turn", &|app| app.handle_event(delta(&id, continued.id, " More.")));
        step(&mut app, "the continue finishes", &|app| {
            app.handle_event(turn_event!(Finished, &id, continued.clone()));
        });
        let sent = add_user_turn(&app, &id, "Go on.");
        let reply = add_model_turn(&app, &id, "", "");
        step(&mut app, "a send", &|app| {
            set_live(app, Generate::Send(String::new()));
            app.handle_event(turn_event!(Append, &id, sent.clone()));
        });
        step(&mut app, "its live card", &|app| app.handle_event(turn_event!(Start, &id, reply.clone())));
        let total = shown_transcript(&app).blocks.total();
        step(&mut app, "a chunk grows the live card", &|app| app.handle_event(delta(&id, reply.id, "Once\n\nupon.")));
        assert!(shown_transcript(&app).blocks.total() > total, "the live card is measured again, off the window");
        step(&mut app, "the reply appended", &|app| app.handle_event(turn_event!(Finished, &id, reply.clone())));
        step(&mut app, "idle after", &|_| {});
        spent
    };
    let (short, long) = (costs(start("virtual-idle-20"), 20), costs(start("virtual-idle-200"), 200));
    assert_eq!(short, long, "a one-turn change costs the same in a short chat and a long one");
    assert_eq!(
        long,
        [
            ("opened", [0, 0]),
            ("idle", [0, 0]),
            ("typing, a click and a scroll", [0, 0]),
            ("a disable", [0, 1]),
            ("an enable", [0, 1]),
            ("a swipe", [0, 1]),
            ("an edit opened", [0, 1]),
            ("a key in it", [0, 0]),
            ("the edit saved", [0, 1]),
            ("a continue starts", [0, 1]),
            ("a chunk grows the newest turn", [0, 0]),
            ("the continue finishes", [0, 1]),
            ("a send", [0, 3]),
            ("its live card", [0, 1]),
            ("a chunk grows the live card", [0, 0]),
            ("the reply appended", [0, 2]),
            ("idle after", [0, 0]),
        ]
    );
}

#[test]
fn only_changes_no_frame_applied_fill_the_log_to_a_whole_relayout() {
    let (mut app, _events) = start("virtual-log");
    long_chat(&mut app, 200);
    draw(&mut app, 80, 24);
    let tail = turn_id(&app, "Turn 199 ");
    let laid = |app: &mut App, toggles: usize| {
        let before = chat::LAID_BLOCKS.with(Cell::get);
        for _ in 0..toggles {
            let enabled = shown_chat(app).turns[199].enabled;
            app.perform(Action::SetTurnsEnabled(vec![tail], !enabled));
        }
        draw(app, 80, 24);
        chat::LAID_BLOCKS.with(Cell::get) - before
    };
    for n in 0..70 {
        assert_eq!(laid(&mut app, 1), 1, "toggle {n} with a frame after it");
    }
    assert_eq!(laid(&mut app, 65), 200, "a burst past the cap with no frame between lays the whole transcript out");
}

#[test]
fn the_window_holds_its_rows_through_height_changes_above_it() {
    let (mut app, _events) = start("virtual-anchor");
    let id = app.runtime.create_chat(None);
    add_figured_turn(&app, &id, Figures { completion_tokens: 20, content_duration: 2.0, ..Figures::default() });
    add_long_turns(&app, &id, 0..200);
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 101);
    let top = |app: &mut App, width: u16| {
        let buffer = draw(app, width, 24);
        (row_of(&buffer, "Assistant"), row(&buffer, row_of(&buffer, "opens")).contains("Turn 100 opens"))
    };
    assert_eq!(top(&mut app, 80), (0, true), "the card's first row at the top");
    ctrl(&mut app, 'o');
    assert_eq!(top(&mut app, 80), (0, true), "every block above opened");
    ctrl(&mut app, 'o');
    app.ui.render_markdown = false;
    assert_eq!(top(&mut app, 80), (0, true), "a flag changed");
    app.ui.render_markdown = true;
    app.ui.message_timing_display = ashyo::config::MessageTimingDisplay::UnderHeader;
    assert_eq!(top(&mut app, 80), (0, true), "the timing lines under the first header");
    let first = shown_chat(&app).turns[1].clone();
    app.perform(Action::EditMessage(
        first.id,
        first.active().unwrap().id(),
        "One.\n\nTwo.\n\nThree.\n\nFour.\n\nFive.".to_owned(),
    ));
    assert_eq!(top(&mut app, 80), (0, true), "an edit above");
    assert_eq!(top(&mut app, 100), (0, true), "a resize");
    assert_eq!(top(&mut app, 80), (0, true));
}

#[test]
fn the_anchor_rides_moves_and_deletes_and_the_pin_holds() {
    let (mut app, events) = start("virtual-anchor-turn");
    let id = app.runtime.create_chat(None);
    add_long_turns(&app, &id, 0..60);
    let tall = |name: &str| (0..15).map(|n| format!("{name} {n}.")).collect::<Vec<_>>().join("\n\n");
    for name in ["Tall", "Taller"] {
        add_model_turn(&app, &id, &tall(name), "");
    }
    open_chat(&mut app, &id);
    draw(&mut app, 80, 24);
    mark_at_top(&mut app, 30);
    let top = |app: &mut App| {
        let buffer = draw(app, 80, 24);
        assert_eq!(row_of(&buffer, "Assistant"), 0, "a card's first row at the top");
        text_row(&buffer, row_of(&buffer, "opens")).trim_start_matches(['┃', ' ']).to_owned()
    };
    assert_eq!(top(&mut app), "Turn 30 opens.");
    app.perform(Action::MoveTurns(vec![turn_id(&app, "Turn 30 ")], 31));
    settle(&mut app);
    assert_eq!(top(&mut app), "Turn 30 opens.", "the moved turn carries the window");
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Turn 30 ")]));
    settle(&mut app);
    assert_eq!(top(&mut app), "Turn 32 opens.", "deleted, the next surviving card's first row");
    let last = shown_chat(&app).turns.len() - 1;
    mark_at_top(&mut app, last);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Taller 0.")), (0, 1), "the last card on top");
    app.perform(Action::DeleteTurns(vec![turn_id(&app, "Taller 0.")]));
    settle(&mut app);
    let buffer = draw(&mut app, 80, 24);
    assert_eq!((row_of(&buffer, "Assistant"), row_of(&buffer, "Tall 0.")), (0, 1), "the last deleted, the previous");
    chord(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    draw(&mut app, 80, 24);
    let added = add_model_turn(&app, &id, &tall("Newest"), "");
    events.send(turn_event!(Append, &id, added)).unwrap();
    app.drain_events();
    let buffer = draw(&mut app, 80, 24);
    assert!(shown_transcript(&app).pinned && row(&buffer, 17).contains("Newest 14."), "pinned as the tail grows");
}

#[test]
fn the_scrollbar_settles_as_estimates_become_rows_shown() {
    let (mut app, _events) = start("virtual-scrollbar");
    fenced_chat(&mut app, 100);
    to_transcript(&mut app);
    press(&mut app, &[KeyCode::Home]);
    let mut buffer = draw(&mut app, 80, 24);
    assert_eq!(shown_transcript(&app).blocks.total(), 3 * 7 + 97 * 9, "three cards drawn, the rest estimated");
    for _ in 0..20 {
        let total = shown_transcript(&app).blocks.total();
        let (session, look, visible) = app.session().expect("a chat is shown");
        session.scroll(5, &look, visible);
        let next = draw(&mut app, 80, 24);
        assert_eq!(
            (0..15).map(|y| text_row(&next, y)).collect::<Vec<_>>(),
            (5..20).map(|y| text_row(&buffer, y)).collect::<Vec<_>>()
        );
        assert!(shown_transcript(&app).blocks.total() <= total);
        buffer = next;
    }
    assert_eq!(shown_transcript(&app).blocks.total(), 18 * 7 + 82 * 9, "settled where the window went");
}

#[test]
fn a_resize_flag_or_fold_wraps_only_the_window() {
    let resized = |(mut app, events): (App, _), count: usize| {
        long_chat(&mut app, count);
        costs(&mut app, 80, 24);
        let counters = [&chat::ESTIMATED_BODIES, &chat::LAID_BLOCKS];
        let before = counters.map(|counter| counter.with(Cell::get));
        let cost = costs(&mut app, 100, 24);
        let after = counters.map(|counter| counter.with(Cell::get));
        (cost, [0, 1].map(|n| after[n] - before[n]), app, events)
    };
    let ((short, short_read, ..), (long, long_read, mut app, _events)) =
        (resized(start("virtual-rewrap-20"), 20), resized(start("virtual-rewrap-200"), 200));
    assert_eq!((short, short_read), (long, long_read), "a resize costs the same in a short chat and a long one");
    assert_eq!(long, (0, 3), "a resize rewraps the window's bodies");
    assert_eq!(long_read, [0, 0], "and reads no other body's text nor lays a block again");
    app.ui.highlight_dialogue = false;
    assert_eq!(costs(&mut app, 100, 24), (9, 3), "a flag renders them again");
    ctrl(&mut app, 'o');
    assert_eq!(costs(&mut app, 100, 24), (3, 3), "Ctrl-O renders and wraps the reasoning shown, no message body");
    let (mut app, _events) = start("virtual-rewrap-estimate");
    let id = app.runtime.create_chat(None);
    for n in 0..100 {
        add_user_turn(
            &app,
            &id,
            &format!("Turn {n} opens on a line that a narrow terminal has to wrap.\n\nIt closes."),
        );
    }
    open_chat(&mut app, &id);
    let total = |app: &mut App, width: u16| {
        draw(app, width, 24);
        shown_transcript(app).blocks.total()
    };
    let wide = total(&mut app, 80);
    let narrow = total(&mut app, 40);
    assert!(narrow >= wide + 100, "every estimate grows a row as the line wraps: {wide} then {narrow}");
    app.ui.highlight_dialogue = !app.ui.highlight_dialogue;
    assert_eq!(total(&mut app, 40), narrow, "the estimates a resize gives are those every text read again gives");
}

#[test]
fn scrolling_up_steps_the_real_rows_of_estimated_cards() {
    let (mut app, _events) = start("virtual-scroll-up");
    fenced_chat(&mut app, 100);
    let mut buffer = draw(&mut app, 80, 24);
    for _ in 0..20 {
        mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
        let next = draw(&mut app, 80, 24);
        let shifted: Vec<String> = (3..20).map(|y| text_row(&next, y)).collect();
        assert_eq!(shifted, (0..17).map(|y| text_row(&buffer, y)).collect::<Vec<_>>(), "three rows up");
        buffer = next;
    }
}
