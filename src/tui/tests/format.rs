use super::*;
use crate::tui::markdown::NESTING;

#[test]
fn a_settings_preview_is_cut_at_a_cluster_start() {
    let emoji = "\u{2665}\u{FE0F}";
    let long = format!("{}{emoji}x", "a".repeat(79));
    assert_eq!(super::super::field::truncate(&long), format!("{}{emoji}…", "a".repeat(79)));
    let whole = format!("{}{emoji}", "a".repeat(79));
    assert_eq!(super::super::field::truncate(&whole), whole);
}

#[test]
fn each_markdown_element_renders_as_recorded() {
    let (mut app, _events) = start();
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
    let link = Style::new().fg(P.accent).add_modifier(Modifier::UNDERLINED);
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

const FILL: Color = Color::Rgb(0x22, 0x25, 0x2a);

fn rust_fence() -> App {
    let (mut app, _events) = start();
    reply_chat(&mut app, "```rust\nfn main() {\n    \"hi\";\n}\n```");
    app
}

#[test]
fn a_fence_is_highlighted_on_the_code_fill_painted_to_the_width() {
    let app = rust_fence();
    let spans = spans_of(&app, "fn main");
    assert_eq!(spans[0], (" ".to_owned(), Style::new().bg(FILL)));
    assert!(
        (spans[1..spans.len() - 1].iter()).all(|(_, style)| style.bg == Some(FILL) && style.fg.is_some()),
        "{spans:?}"
    );
    assert!(spans[1].0 == "fn" && spans[1].1.fg != spans[3].1.fg, "fn and main are told apart");
    let pad = spans.last().unwrap();
    assert!(pad.0.trim().is_empty() && pad.1.bg == Some(FILL), "painted to the width");
}

#[test]
fn dialogue_inside_a_fence_is_left_as_code() {
    let app = rust_fence();
    assert!(spans_of(&app, "\"hi\"").iter().all(|(_, style)| style.fg != Some(P.accent)));
    assert_eq!(rendered(&app)[1], "        \"hi\";".to_owned() + &" ".repeat(app.text_width() - 13));
}

#[test]
fn a_fence_draws_plain_with_highlighting_off_or_an_unknown_language() {
    let mut app = rust_fence();
    app.ui.highlight_code_syntax = false;
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {".to_owned(), Style::new().bg(FILL)));
    app.ui.highlight_code_syntax = true;
    reply_chat(&mut app, "```nosuchlanguage\nfn main() {}\n```");
    assert_eq!(spans_of(&app, "fn main")[1], ("fn main() {}".to_owned(), Style::new().bg(FILL)));
}

#[test]
fn a_fence_takes_its_schemes_code_fill_and_colors() {
    let (mut app, _events) = start();
    app.ui.color_scheme = ColorScheme::BlueMist;
    reply_chat(&mut app, "```rust\nfn main() {\n    let said = 1;\n}\n```");
    let buffer = draw(&mut app, 80, 24);
    let (mist, fill) = (palette(ColorScheme::BlueMist), Color::Rgb(0xc4, 0xc9, 0xd4));
    let cell = |text: &str, word: &str| {
        let y = row_of(&buffer, text);
        let x = column_of(&row(&buffer, y), word);
        (buffer[(x, y)].fg, buffer[(x, y)].bg)
    };
    assert_eq!(cell("fn main", "fn"), (Color::Rgb(0xe4, 0x56, 0x49), fill), "Ashyo Light's keyword");
    assert_eq!(cell("let said", "said"), (mist.text, fill), "a plain identifier in Mist's text");
    assert_eq!(buffer[(0, row_of(&buffer, "let said"))].bg, mist.base, "the gutter");
}

fn too_wide() -> Buffer {
    let (mut app, _events) = start();
    reply_chat(
        &mut app,
        "Prose beside them wraps across rows at forty columns.\n\n\
         ```\nlet said = \"a code line far too wide for its room\";\nnext();\n```\n\n\
         | a | b |\n|---|---|\n| 1 | a cell far too wide to fit in forty |",
    );
    draw(&mut app, 40, 30)
}

#[test]
fn prose_wraps_across_rows() {
    let buffer = too_wide();
    let at = row_of(&buffer, "Prose");
    let rows = (row(&buffer, at), row(&buffer, at + 1));
    assert_eq!(rows, ("     Prose beside them wraps across".to_owned(), "     rows at forty columns.".to_owned()));
}

#[test]
fn a_code_line_wider_than_its_room_is_cut_in_the_fill() {
    let buffer = too_wide();
    let code = row_of(&buffer, "let said");
    assert_eq!(row(&buffer, code), "      let said = \"a code line far too…");
    assert_eq!((buffer[(37, code)].symbol(), buffer[(37, code)].bg), ("…", P.code_fill));
    assert_eq!(row(&buffer, code + 1).trim_end(), "      next();", "the next code line on the next row");
}

#[test]
fn a_table_wider_than_its_room_is_cut_at_its_right_edge_in_the_borders_style() {
    let buffer = too_wide();
    let table = row_of(&buffer, "┌───┬");
    let rows: Vec<String> = (table..table + 2).map(|y| row(&buffer, y)).collect();
    assert_eq!(rows, ["     ┌───┬───────────────────────────…", "     │ a │ b                         …"]);
    assert!((table..table + 5).all(|y| fg_at(&buffer, 37, y) == P.border));
}

#[test]
fn a_quote_and_its_wrapped_rows_draw_a_heavy_bar_repeated_when_nested() {
    let (mut app, _events) = start();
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
fn a_streamed_reply_keeps_its_committed_blocks_as_the_pending_one_grows() {
    let (mut app, events) = start();
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    let streamed = |app: &App| -> Vec<String> {
        (all_rows(app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect()
    };
    let send = |app: &mut App, text: &str| {
        events.send(delta(&chat_id, text)).unwrap();
        app.drain_events();
    };
    send(&mut app, "# Head\n\nFirst paragraph.\n\n```rust\nfn main");
    let before = streamed(&app);
    assert_eq!(&before[..4], ["   # Head", "   ", "   First paragraph.", "   "]);
    assert_eq!(spans_of(&app, "fn main")[1].0, "fn", "the open fence is terminated and highlighted");
    for text in ["() {", "\n    body();", "\n}"] {
        send(&mut app, text);
        assert_eq!(streamed(&app)[..4], before[..4], "the committed blocks unchanged after {text:?}");
    }
    assert_eq!((streamed(&app).iter()).filter(|row| row.contains("fn main() {") || row.contains("body();")).count(), 2);
}

#[test]
fn a_rendering_takes_one_line_as_its_whole_list_holds_it() {
    let text = "# Head\n\n[r]: https://x\n\nFirst\nparagraph.\n\n- one\n- two\n\n```rust\nfn main";
    let flags = Flags { markdown: true, dialogue: true, code: true, scheme: ColorScheme::AshyoDark };
    let mut rendering = Rendering::new(flags, Style::new());
    rendering.update(text, Style::new(), flags, true);
    let lines = rendering.lines();
    assert!(lines.len() > 8);
    for n in 0..lines.len() + 2 {
        assert_eq!(rendering.line(n), lines.get(n).copied(), "line {n}");
    }
}

#[test]
fn markup_nested_past_the_nesting_limit_renders_the_words_it_renders_shallow() {
    let inner =
        r#"[label](http://x.y) ![](http://x.y/i.png) ![alt](http://x.y/i.png) [a \* b \* c](u) ~~"x" \* y \*~~"#;
    let lines = |text: &str, flags: Flags| {
        let mut rendering = Rendering::new(flags, Style::new());
        rendering.update(text, Style::new(), flags, false);
        rendering.lines().iter().map(|line| line.text()).collect::<Vec<_>>()
    };
    let depth = NESTING + 1;
    for dialogue in [false, true] {
        let flags = Flags { markdown: true, dialogue, code: false, scheme: ColorScheme::AshyoDark };
        let [shallow] = &lines(inner, flags)[..] else {
            panic!("the markup renders one line");
        };
        let nested = format!("{}{inner}{}", "*a ".repeat(depth), " a*".repeat(depth));
        let shown = format!("{}{shallow}{}", "a ".repeat(depth), " a".repeat(depth));
        assert_eq!(lines(&nested, flags), [shown], "dialogue {dialogue}");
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
    let (mut app, _events) = start();
    app.ui.render_markdown = false;
    app.ui.highlight_dialogue = false;
    reply_chat(&mut app, "# Not *a* heading\nsecond line\n\n\n\n[x](y)\r\n\r\n  indented");
    assert_eq!(rendered(&app), ["   # Not *a* heading", "   second line", "   ", "   [x](y)", "   ", "     indented"]);
}

#[test]
fn ashyo_dark_draws_headings_and_roleplay_in_doom_one_s_hues() {
    let (mut app, _events) = start();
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
    type Case<'a> = (&'a str, &'a str, Vec<(String, Style)>, &'a str);
    let (mut app, _events) = start();
    let plain = Style::new();
    let quote = Style::new().fg(P.dim);
    let s = |text: &str, style: Style| (text.to_owned(), style);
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
fn an_edit_to_a_message_shows_in_the_transcript() {
    let (mut app, _events) = start();
    chat_of(&mut app, &[Model("One.\n\nTwo.", "")]);
    assert_shows(&mut app, "Two.");
    let turn = shown_chat(&app).turns[0].clone();
    let message = turn.active().unwrap().id;
    app.perform(Action::EditMessage(turn.id, message, "One.\n\nThree.".to_owned()));
    assert_shows(&mut app, "Three.");
}

const SAID: &str = "**Bold** start of a line that wraps across rows at forty columns.\n\n\
                    - An item.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n---\n\nThe end.";

fn dragged() -> (App, Buffer) {
    let (mut app, _events) = start();
    reply_chat(&mut app, SAID);
    let buffer = draw(&mut app, 40, 30);
    (app, buffer)
}

fn said_from(text: &str) -> usize {
    SAID.find(text).unwrap()
}

#[test]
fn bold_and_a_bullet_render_without_their_marks() {
    let (_, buffer) = dragged();
    let at = |text: &str| row(&buffer, row_of(&buffer, text));
    assert_eq!(
        (at("Bold"), at("An item")),
        ("     Bold start of a line that wraps".to_owned(), "     • An item.".to_owned())
    );
}

#[test]
fn a_drag_over_every_row_copies_the_markdown_as_said() {
    let (mut app, buffer) = dragged();
    assert_eq!(drag_copy(&mut app, (2, row_of(&buffer, "Bold")), (39, row_of(&buffer, "The end"))), SAID);
}

#[test]
fn a_drag_inside_a_line_copies_the_markdown_between_its_characters() {
    let (mut app, buffer) = dragged();
    let bold = row_of(&buffer, "Bold");
    assert_eq!(drag_copy(&mut app, (6, bold), (10, bold)), "old** s");
    assert_eq!(drag_copy(&mut app, (5, bold), (8, bold)), "Bold");
}

#[test]
fn a_drag_across_rows_copies_from_the_first_characters_byte_to_the_lasts() {
    let (mut app, buffer) = dragged();
    let across = row(&buffer, row_of(&buffer, "across")).find("across").unwrap() as u16;
    let copied = drag_copy(&mut app, (across, row_of(&buffer, "across")), (7, row_of(&buffer, "An item")));
    assert_eq!(copied, &SAID[said_from("across")..said_from("- An") + 3]);
}

#[test]
fn a_drag_over_a_table_copies_its_markdown_and_its_border_keeps_the_selection_whole() {
    let (mut app, buffer) = dragged();
    let table = row_of(&buffer, "┌───┬");
    assert_eq!(drag_copy(&mut app, (2, table), (39, table + 5)), &SAID[said_from("| a")..said_from("| 3 | 4 |") + 9]);
    let inside = drag_copy(&mut app, (7, row_of(&buffer, "a │ b")), (7, row_of(&buffer, "1 │ 2")));
    assert_eq!(inside, &SAID[said_from("a |")..=said_from("1 |")]);
}

#[test]
fn a_drag_over_a_tables_border_or_a_gap_before_a_bullet_copies_nothing() {
    let (mut app, buffer) = dragged();
    let table = row_of(&buffer, "┌───┬");
    let drags = [(5, table), (5, table + 2), (5, table + 5)].map(|(x, y)| ((x, y), (13, y)));
    for (from, to) in [&drags[..], &[((39, row_of(&buffer, "columns.")), (5, row_of(&buffer, "An item")))]].concat() {
        drag(&mut app, from, to);
        assert!(app.output.is_empty() && app.notice.is_none(), "{from:?} to {to:?}");
    }
}

#[test]
fn a_drag_over_a_cut_code_row_copies_its_whole_line_or_the_cells_covered() {
    let (mut app, _events) = start();
    let cut = "let a = \"a code line far too wide for its room\";";
    reply_chat(&mut app, &format!("```rust\n{cut}\nlet b = 2;\n```"));
    let buffer = draw(&mut app, 40, 30);
    let at = row_of(&buffer, "let a");
    assert_eq!(drag_copy(&mut app, (2, at), (39, at)), cut);
    assert_eq!(drag_copy(&mut app, (6, at), (36, at)), &cut[..31], "short of the …");
}

#[test]
fn the_selection_band_covers_only_the_text_a_copy_takes() {
    let (mut app, _events) = start();
    app.ui.color_scheme = ColorScheme::AshyoDark;
    let selection = palette(ColorScheme::AshyoDark).selection;
    reply_chat(&mut app, "A paragraph that wraps across rows at forty columns.\n\n- An item.\n\nThe end.");
    let buffer = draw(&mut app, 40, 30);
    let (first, last) = (row_of(&buffer, "A paragraph"), row_of(&buffer, "The end"));
    hold(&mut app, (2, first), (39, last));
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

const CRLF: &str =
    "# Café ☕\r\n\r\nNaïve **bôld** téxt\r\nsécond line\r\n\r\n- ítem\r\n\r\n```\r\ncödé\r\n```\r\n\r\nÉnd.";

fn crlf() -> App {
    let (mut app, _events) = start();
    reply_chat(&mut app, CRLF);
    app
}

#[test]
fn crlf_and_non_ascii_text_renders_as_said() {
    let app = crlf();
    let fence = format!("    cödé{}", " ".repeat(app.text_width() - 8));
    let shown = [
        "   # Café ☕",
        "   ",
        "   Naïve bôld téxt",
        "   sécond line",
        "   ",
        "   • ítem",
        "   ",
        &fence,
        "   ",
        "   Énd.",
    ];
    assert_eq!(rendered(&app), shown);
}

#[test]
fn crlf_and_non_ascii_text_copies_as_said() {
    let mut app = crlf();
    let buffer = draw(&mut app, 40, 30);
    let at = |text: &str| row_of(&buffer, text);
    let from = |text: &str| CRLF.find(text).unwrap();
    assert_eq!(drag_copy(&mut app, (2, at("Café")), (39, at("Énd"))), CRLF);
    assert_eq!(drag_copy(&mut app, (7, at("Naïve")), (12, at("Naïve"))), &CRLF[from("ïve")..from("bôld") + "bô".len()]);
    assert_eq!(
        drag_copy(&mut app, (9, at("Naïve")), (7, at("sécond"))),
        &CRLF[from("e **")..from("sécond") + "séc".len()]
    );
    assert_eq!(drag_copy(&mut app, (7, at("cödé")), (8, at("cödé"))), "öd");
}

#[test]
fn a_streamed_crlf_reply_renders_its_lines() {
    let (mut app, events) = start();
    let chat_id = new_chat(&mut app);
    set_live(&mut app, Generate::Send(String::new()));
    for text in ["Ünï **cödé** one\r", "\ntwo é\r", "\r", "\nthree"] {
        events.send(delta(&chat_id, text)).unwrap();
        app.drain_events();
        all_rows(&app);
    }
    let rows: Vec<String> =
        (all_rows(&app).iter().skip(1)).map(|row| super::format::spans_text(&row.line.spans)).collect();
    assert_eq!(rows, ["   Ünï cödé one", "   two é", "   ", "   three"]);
}

const FENCED: &str = "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.";

fn copied(said: &str, from: (&str, bool), to: (&str, bool)) -> String {
    let (mut app, _events) = start();
    reply_chat(&mut app, said);
    let buffer = draw(&mut app, 40, 30);
    drag_copy(&mut app, reach(&buffer, from.0, from.1), reach(&buffer, to.0, to.1))
}

#[test]
fn copying_a_whole_code_block_keeps_its_fences_and_short_of_it_drops_them() {
    let code = "let a = 1;\nlet b = 2;\nlet c = 3;";
    assert_eq!(copied(FENCED, ("let a", false), ("let c = 3;", true)), format!("```rust\n{code}\n```"));
    assert_eq!(copied(FENCED, ("let a", false), ("let b = 2;", true)), code[..21]);
}

#[test]
fn copying_through_into_or_out_of_a_code_block_closes_its_fences() {
    assert_eq!(copied(FENCED, ("Before", false), ("After the code.", true)), FENCED);
    let into = "Before the code.\n\n```rust\nlet a = 1;\nlet b = 2;\n```";
    assert_eq!(copied(FENCED, ("Before", false), ("let b = 2;", true)), into);
    let out = "```rust\nlet b = 2;\nlet c = 3;\n```\n\nAfter the code.";
    assert_eq!(copied(FENCED, ("let b", false), ("After the code.", true)), out);
}

#[test]
fn a_copied_tilde_block_keeps_its_fence_and_an_unclosed_one_is_closed() {
    let tilde = "~~~python\nx = 1\ny = 2\n~~~";
    assert_eq!(copied(tilde, ("x = 1", false), ("y = 2", true)), tilde);
    let unclosed = "Cut off.\n\n````rust extra\nlet a = 1;\nlet b = 2;";
    assert_eq!(
        copied(unclosed, ("let a", false), ("let b = 2;", true)),
        "````rust extra\nlet a = 1;\nlet b = 2;\n````"
    );
}

#[test]
fn a_copy_from_a_quoted_blocks_bar_keeps_the_quote() {
    let (mut app, _events) = start();
    reply_chat(&mut app, "> ```rust\n> let q = 1;\n> let r = 2;\n> ```");
    let buffer = draw(&mut app, 40, 30);
    let start = reach(&buffer, "let q", false).1;
    let bar = (column_of(&row(&buffer, start), "┃"), start);
    assert_eq!(
        drag_copy(&mut app, bar, reach(&buffer, "let r = 2;", true)),
        "> ```rust\n> let q = 1;\n> let r = 2;\n> ```"
    );
}

#[test]
fn the_prose_centers_at_the_reading_format_s_measure() {
    let (mut app, _events) = start();
    measured_chat(&mut app);
    app.ui.reading_format = ashyo::config::ReadingFormat::Classic;
    let buffer = draw(&mut app, 160, 40);
    let x = (160 - 66) / 2;
    let header = row_of(&buffer, "#2 User");
    let mut expected = vec![format!("{}┃ #2 User", " ".repeat(x - 5))];
    expected.extend(measured_rows(x, 66));
    let shown: Vec<String> = (header..header + expected.len() as u16).map(|y| row(&buffer, y)).collect();
    assert_eq!(shown, expected, "the index right-aligned left of x, the bar two cells left of it");
    let first = row_of(&buffer, "Reading");
    assert_eq!(drag_copy(&mut app, (47 + 8, first), (47 + 14, first)), "formats", "a drag selects centered text");
    mark(&mut app, 0);
    press(&mut app, &[KeyCode::Delete]);
    let buffer = draw(&mut app, 160, 40);
    let header = row_of(&buffer, "#1 User");
    assert_eq!(cells(&buffer, header + 1, 44, 46), "╭─", "the question at the header's first cell");
}

#[test]
fn a_reading_format_yields_to_the_outdent_and_lays_out_full_width_on_a_narrow_screen() {
    use ashyo::config::ReadingFormat::{FullWidth, Narrow};
    let (mut app, _events) = start();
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

const NEEDLE_CELL: &str = "a cell sixty cells wide, whose needle sits well past measure";

fn wide_line() -> String {
    format!("let wide = \"{}\";", "w".repeat(110))
}

fn figures() -> (App, Buffer) {
    let (mut app, _events) = start();
    app.ui.show_message_timestamps = false;
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    let wide = wide_line();
    reply_chat(
        &mut app,
        &format!(
            "Some prose.\n\n| a | b |\n|---|---|\n| 1 | {NEEDLE_CELL} |\n\n```\nshort();\n```\n\n```\n{wide}\n```"
        ),
    );
    to_transcript(&mut app);
    let buffer = draw(&mut app, 100, 40);
    (app, buffer)
}

fn margin(width: usize) -> String {
    " ".repeat(width)
}

#[test]
fn a_table_wider_than_the_measure_is_one_block_centered_across_the_screen() {
    let (_, buffer) = figures();
    assert_eq!(row(&buffer, row_of(&buffer, "Some prose.")), format!("{}┃    Some prose.", margin(22)));
    let table = row_of(&buffer, "┌───┬");
    let rows: Vec<String> = (table..table + 5).map(|y| row(&buffer, y)).collect();
    let block = [
        format!("{}┌───┬{}┐", margin(16), "─".repeat(62)),
        format!("{}│ a │ b{}│", margin(16), margin(60)),
        format!("{}├───┼{}┤", margin(16), "─".repeat(62)),
        format!("{}│ 1 │ {NEEDLE_CELL} │", margin(16)),
        format!("{}└───┴{}┘", margin(16), "─".repeat(62)),
    ];
    assert_eq!(rows, block, "at max(2, ⌊(W − 68) / 2⌋)");
    assert_ne!(fg_at(&buffer, 22, table + 3), P.accent, "no bar on a row whose figure covers its column");
}

#[test]
fn a_fitting_code_block_stays_at_the_measure_beside_its_bar() {
    let (_, buffer) = figures();
    let y = row_of(&buffer, "short();");
    let short = row(&buffer, y);
    assert_eq!((column_of(&short, "short();"), &short[..22], buffer[(22, y)].symbol()), (28, margin(22).as_str(), "┃"));
}

#[test]
fn a_code_line_wider_than_the_screen_starts_at_the_gutter_cut_at_its_right() {
    let (_, buffer) = figures();
    let code = row_of(&buffer, "let wide");
    assert_eq!(cells(&buffer, code, 0, 99), format!("   {}… ", &wide_line()[..94]));
}

#[test]
fn a_figures_rows_copy_and_find_from_its_edge() {
    let (mut app, buffer) = figures();
    let table = row_of(&buffer, "┌───┬");
    assert_eq!(drag_copy(&mut app, (22, table + 3), (27, table + 3)), "a cell");
    find(&mut app, "needle");
    let buffer = draw(&mut app, 100, 40);
    let (y, at) = (row_of(&buffer, "1 │ a cell"), 22 + column_of(NEEDLE_CELL, "needle"));
    assert_eq!((buffer[(at - 1, y)].bg == P.accent, buffer[(at, y)].bg), (false, P.accent));
}

#[test]
fn the_empty_line_and_the_spinner_start_at_the_measure() {
    let (mut app, _events) = start();
    app.ui.reading_format = ashyo::config::ReadingFormat::Narrow;
    new_chat(&mut app);
    let buffer = draw(&mut app, 100, 30);
    assert_eq!(row(&buffer, row_of(&buffer, "No messages")), format!("{}No messages yet.", " ".repeat(27)));
    set_live(&mut app, Generate::Send(String::new()));
    let buffer = draw(&mut app, 100, 30);
    assert_eq!(row(&buffer, app.layout.transcript + 1), format!("{}⠋ Generating… 0s", " ".repeat(27)));
}
