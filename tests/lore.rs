use std::sync::Arc;

use ashyo::chat::{Chat, HumanMessage, Message, Turn};
use ashyo::config::{Config, Kind};
use ashyo::context::{
    Budget, GroupWin, LoreBudget, LoreRolls, Numbers, ParityDeltas, RequestType, Roll, SkipReason, Snapshot,
    TimedEffect, TimedEffects, Transcript, Trigger, estimate_token_weight, measure_token_weight,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Macros, OutletFeed, Placement, Role};
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::rules::Rules;
use serde_json::{Value, json};

use crate::chats;
use crate::estimate;
use crate::json;
use crate::transcript;

use ashyo::settings_patch;
use chats::{chat, stage_context};
use estimate::{NoCounts, estimator, full_snapshot};
use json::map;
use transcript::{add_model_turn, add_user_turn, tail_turn_id};
use uuid::Uuid;

fn book_config(entries: Value) -> Config {
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "lore_early", "prefix": "Lore: "},
        {"section": "character"},
        {"section": "lore_late", "prefix": "Late: "}
    ]);
    let mut config = chats::config(rows);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    config
}

fn lore(snapshot: &Snapshot) -> Vec<(String, String)> {
    let items = snapshot.plan.candidates.iter().filter(|item| item.kind.is_lore());
    items.map(|item| (item.content.clone(), item.provenance.trigger_label())).collect()
}

fn fired(chat: &Chat, config: &Config, request_type: RequestType, skipped_turn: Option<Uuid>) -> Vec<String> {
    lore(&full_snapshot(chat, config, request_type, skipped_turn)).into_iter().map(|(content, _)| content).collect()
}

fn keyed(content: &str, keys: &[&str]) -> Value {
    json!({"keys": keys, "content": content})
}

fn set_lore(chat: &mut Chat, config: &mut Config, values: Value) {
    chat.update_settings(config, &settings_patch!(lore_settings: map(values))).unwrap();
}

#[test]
fn keys_match_as_sillytavern_s_defaults_do() {
    let entries = json!([
        keyed("Part of a word.", &["cat"]),
        keyed("A word of its own.", &["keeper"]),
        keyed("Several words anywhere.", &["old mill"]),
        {"keys": ["river"], "case_sensitive": true, "content": "Case-sensitive."},
        keyed("A regular expression.", &["/riv(er)?\\b/i"]),
        keyed("A name and its message.", &["{{user}}: The"]),
        {"keys": ["mill"], "selective": true, "secondary_keys": ["dragon", "river"], "content": "Both keys."},
        {"keys": ["mill"], "selective": true, "secondary_keys": ["dragon"], "content": "No secondary."},
        {"keys": ["mill"], "selective": true, "secondary_keys": [], "content": "Not selective."},
        {"constant": true, "content": "Always."},
        {"constant": true, "enabled": false, "content": "Disabled."},
        keyed("A slash left unescaped.", &["/a/b/"])
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The Old Mill stands by the RIVER, where a catalog-keeper waits.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    assert_eq!(
        lore(&snapshot),
        [
            fired("A word of its own.", "Matched “keeper”"),
            fired("Several words anywhere.", "Matched “old mill”"),
            fired("A regular expression.", "Matched “/riv(er)?\\b/i”"),
            fired("A name and its message.", "Matched “{{user}}: The”"),
            fired("Both keys.", "Matched “mill” and “river”"),
            fired("Not selective.", "Matched “mill”"),
            fired("Always.", "Constant"),
        ]
    );
    set_lore(&mut chat, &mut config, json!({"lore_include_names": false, "lore_match_whole_words": false}));
    let contents: Vec<String> = lore(&full_snapshot(&chat, &config, RequestType::Completion, None))
        .into_iter()
        .map(|(content, _)| content)
        .collect();
    assert!(contents.contains(&"Part of a word.".to_owned()), "one-word keys match inside words");
    assert!(!contents.contains(&"A name and its message.".to_owned()), "messages are scanned without names");
}

#[test]
fn the_scan_window_is_the_last_messages_the_prompt_is_built_from() {
    let mut config = book_config(json!([keyed("Dragons.", &["dragon"]), {"constant": true, "content": "Always."}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "A dragon circles the tower.");
    add_model_turn(&mut chat, "It lands on the wall.");
    add_user_turn(&mut chat, "Then?");
    let completion = RequestType::Completion;
    assert_eq!(fired(&chat, &config, completion, None), ["Always."], "the oldest message is past the window");
    set_lore(&mut chat, &mut config, json!({"lore_scan_depth": 3}));
    assert_eq!(fired(&chat, &config, completion, None), ["Dragons.", "Always."], "the chat's depth sets the window");
    set_lore(&mut chat, &mut config, json!({"lore_scan_depth": 0}));
    assert_eq!(fired(&chat, &config, completion, None), ["Always."], "a depth of 0 fires only constants");
    set_lore(&mut chat, &mut config, json!({"lore_scan_depth": 2}));
    Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[1]).enabled = false;
    assert_eq!(fired(&chat, &config, completion, None), ["Dragons.", "Always."], "a disabled turn is skipped");
    Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[1]).enabled = true;
    add_model_turn(&mut chat, "The dragon roars.");
    let tail = tail_turn_id(&chat);
    assert_eq!(fired(&chat, &config, RequestType::CompletionContinue, None), ["Dragons.", "Always."]);
    let swipe = RequestType::CompletionSwipe;
    assert_eq!(fired(&chat, &config, swipe, Some(tail)), ["Always."], "the message swiped is not scanned");
    let draft = Turn {
        parent: chat.leaf(),
        ..Turn::new(Message::Human(HumanMessage::new(&chat, &config, "Is the dragon gone?".to_owned())))
    };
    Arc::make_mut(&mut chat.turns).pop();
    let planned = estimator(&NoCounts)
        .freeze_prompt_snapshot(
            (&chat, Some(&draft), None),
            &config,
            &ParityDeltas::default(),
            (completion, None),
            None,
            None,
        )
        .unwrap();
    assert_eq!(lore(&planned).len(), 2, "the new user message is scanned");
}

fn rendered_book() -> Value {
    json!([
        {"constant": true, "insertion_order": 200, "content": "Second, about {{char}}."},
        {"constant": true, "insertion_order": 100, "content": "First."},
        {"constant": true, "insertion_order": 200, "content": "Third."},
        {"constant": true, "insertion_order": 50, "position": "after_char", "content": "Late."},
        {"constant": true, "insertion_order": 10, "content": ""}
    ])
}

#[test]
fn entries_render_under_their_row_in_order_with_the_prefix_once() {
    let mut config = book_config(rendered_book());
    let rows = json!([
        {"section": "lore_early", "prefix": "Lore: ", "enabled": false},
        {"section": "lore_late", "prefix": "Late: ", "enabled": false}
    ]);
    stage_context(&mut config, json!({"rows": rows}));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let prompt = snapshot.inputs.render_text_completions_prompt(&snapshot.plan.candidates, RequestType::Completion);
    let expected = "Lore: First.\nSecond, about Assistant.\nThird.\nLate: Late.User:\nHello.\n\nAssistant:\n";
    assert_eq!(prompt.as_deref(), Some(expected), "the Lore rows render although the template turns them off");
}

fn messages(config: &Config, chat: &Chat) -> Vec<(Role, String)> {
    let candidates: Vec<Candidate> = full_snapshot(chat, config, RequestType::Completion, None).plan.candidates;
    let messages = Inputs::freeze(chat, config).unwrap().build_chat_completions_messages(&candidates);
    messages.into_iter().map(|message| (message.role, message.content)).collect()
}

#[test]
fn chat_completions_sends_each_entry_as_a_system_message() {
    let mut config = book_config(rendered_book());
    stage_context(&mut config, json!({"rows": [{"section": "lore_early", "prefix": "Lore: "}]}));
    let mut chat = chat(&mut config, openrouter::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let system = |content: &str| (Role::System, content.to_owned());
    let user = (Role::User, "Hello.".to_owned());
    let squashed = [system("Lore: First.\n\nSecond, about Assistant.\n\nThird."), user.clone()];
    assert_eq!(messages(&config, &chat), squashed);
    stage_context(&mut config, json!({"squash_system_messages": false}));
    let apart = [system("Lore: First."), system("Second, about Assistant."), system("Third."), user];
    assert_eq!(messages(&config, &chat), apart);
}

#[test]
fn the_persona_s_the_character_s_and_the_chat_s_books_merge_with_each_book_once() {
    let mut config = chats::config(json!([{"section": "lore_early", "prefix": "Lore: "}]));
    let constant = |order: i64, content: &str| json!({"constant": true, "insertion_order": order, "content": content});
    for (book, entries) in [
        ("Persona's", json!([constant(100, "Persona.")])),
        ("World", json!([constant(50, "Earliest."), constant(100, "World.")])),
        ("Chat's", json!([constant(100, "Chat.")])),
    ] {
        config.create_item(Kind::LoreBook, None, book, &map(json!({"entries": entries}))).unwrap();
    }
    config.update_item(Kind::Persona, "User", &map(json!({"lore_books": ["Persona's"]}))).unwrap();
    let character = json!({"lore_books": ["World", "Persona's", "World"]});
    config.update_item(Kind::Character, "Assistant", &map(character)).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    let books = Some(vec!["Chat's".to_owned(), "World".to_owned()]);
    chat.update_settings(&mut config, &settings_patch!(lore_books: books)).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let items = snapshot.plan.candidates.iter().filter(|item| item.kind.is_lore());
    let placed: Vec<(&str, &str)> =
        items.map(|item| (item.content.as_str(), item.source_id.as_deref().unwrap_or_default())).collect();
    assert_eq!(
        placed,
        [("Earliest.", "World"), ("Persona.", "Persona's"), ("World.", "World"), ("Chat.", "Chat's")],
        "lowest insertion order first, ties in merge order, each book once"
    );
}

#[test]
fn the_insertion_strategy_merges_the_chat_s_list_after_before_or_among_the_character_s_books() {
    let mut config = chats::config(json!([{"section": "lore_early"}]));
    let constant = |order: i64, content: &str| json!({"constant": true, "insertion_order": order, "content": content});
    for (book, entries) in [
        ("Persona's", json!([constant(100, "Persona.")])),
        ("Character's", json!([constant(100, "Character."), constant(300, "Character high.")])),
        ("Chat's", json!([constant(100, "Chat."), constant(200, "Chat high.")])),
    ] {
        config.create_item(Kind::LoreBook, None, book, &map(json!({"entries": entries}))).unwrap();
    }
    config.update_item(Kind::Persona, "User", &map(json!({"lore_books": ["Persona's"]}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["Character's"]}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    chat.update_settings(&mut config, &settings_patch!(lore_books: Some(vec!["Chat's".to_owned()]))).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let mut merged = |strategy: &str| {
        set_lore(&mut chat, &mut config, json!({"lore_insertion_strategy": strategy}));
        let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
        let mut items: Vec<(usize, String)> = (snapshot.plan.candidates.into_iter())
            .filter_map(|item| Some((item.lore?.merge_position, item.content)))
            .collect();
        items.sort();
        items.into_iter().map(|(_, content)| content).collect::<Vec<_>>()
    };
    let character_first = ["Persona.", "Character high.", "Character.", "Chat high.", "Chat."];
    assert_eq!(merged("character_first"), character_first);
    assert_eq!(merged("chat_first"), ["Persona.", "Chat high.", "Chat.", "Character high.", "Character."]);
    let evenly = ["Persona.", "Character high.", "Chat high.", "Chat.", "Character."];
    assert_eq!(merged("evenly"), evenly, "one order, ties keeping the chat's list first as SillyTavern does");
}

#[test]
fn secondary_keys_combine_by_the_entry_s_logic() {
    let selective = |logic: &str, secondary: &[&str], content: &str| {
        json!({"keys": ["mill"], "selective": true, "selective_logic": logic, "secondary_keys": secondary,
               "content": content})
    };
    let entries = json!([
        selective("and_all", &["river", "road"], "All."),
        selective("and_all", &["river", "dragon"], "All missed."),
        selective("not_any", &["dragon", "wolf"], "None."),
        selective("not_any", &["dragon", "river"], "None missed."),
        selective("not_all", &["river", "dragon", "wolf"], "Not all."),
        selective("not_all", &["river", "road"], "Not all missed."),
        {"keys": ["mill"], "selective_logic": "not_any", "secondary_keys": ["river"], "content": "Not selective."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The old mill stands by the river road.");
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    assert_eq!(
        lore(&full_snapshot(&chat, &config, RequestType::Completion, None)),
        [
            fired("All.", "Matched “mill” and every secondary key"),
            fired("None.", "Matched “mill” and no secondary key"),
            fired("Not all.", "Matched “mill” without “dragon”"),
            fired("Not selective.", "Matched “mill”"),
        ],
        "not all names the first secondary key that failed"
    );
}

#[test]
fn an_entry_s_depth_case_and_whole_word_switches_override_the_chat_s() {
    let entries = json!([
        keyed("Chat's depth.", &["dragon"]),
        {"keys": ["dragon"], "scan_depth": 3, "content": "Own depth."},
        {"keys": ["tower"], "scan_depth": 0, "content": "No messages."},
        keyed("Chat's case.", &["tower"]),
        {"keys": ["tower"], "case_sensitive": false, "content": "Never case-sensitive."},
        keyed("Chat's words.", &["tow"]),
        {"keys": ["tow"], "match_whole_words": true, "content": "Always whole words."},
        {"keys": ["/Tow/"], "match_whole_words": true, "content": "A pattern inside a word."},
        {"keys": ["/tower/"], "case_sensitive": false, "content": "A pattern's own case."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "A dragon circles.");
    add_model_turn(&mut chat, "It lands.");
    add_user_turn(&mut chat, "Then the Tower?");
    let completion = RequestType::Completion;
    let both = ["Own depth.", "Never case-sensitive.", "A pattern inside a word."];
    let defaults = ["Own depth.", "Chat's case.", "Never case-sensitive.", "A pattern inside a word."];
    assert_eq!(fired(&chat, &config, completion, None), defaults, "Default reads the chat's settings");
    set_lore(&mut chat, &mut config, json!({"lore_case_sensitive": true}));
    assert_eq!(fired(&chat, &config, completion, None), both);
    set_lore(&mut chat, &mut config, json!({"lore_case_sensitive": false, "lore_match_whole_words": false}));
    let parts = ["Own depth.", "Chat's case.", "Never case-sensitive.", "Chat's words.", "A pattern inside a word."];
    assert_eq!(fired(&chat, &config, completion, None), parts);
}

#[test]
fn an_entry_fires_only_for_its_characters_and_generation_types() {
    let filtered = |names: &[&str], exclude: bool, content: &str| json!({"constant": true, "character_filter": {"names": names, "exclude": exclude}, "content": content});
    let entries = json!([
        filtered(&["Bram", "Assistant"], false, "Listed."),
        filtered(&["Assistant"], true, "Excluded."),
        filtered(&["Bram"], false, "Someone else's."),
        filtered(&["Bram"], true, "Not someone else's."),
        filtered(&[], true, "Every character."),
        {"constant": true, "triggers": ["swipe", "sysgen"], "content": "Swipes and /sysgen."},
        {"constant": true, "triggers": ["continue"], "content": "Continues."},
        {"constant": true, "triggers": ["send"], "content": "Sends."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let shared = ["Listed.", "Not someone else's.", "Every character."];
    let kinds = [
        (RequestType::Completion, "Sends."),
        (RequestType::CompletionSwipe, "Swipes and /sysgen."),
        (RequestType::CompletionContinue, "Continues."),
        (RequestType::Sysgen, "Swipes and /sysgen."),
    ];
    for (request_type, own) in kinds {
        assert_eq!(fired(&chat, &config, request_type, None), [&shared[..], &[own]].concat(), "{request_type:?}");
    }
}

#[test]
fn an_entry_matches_the_fields_it_names_as_the_prompt_carries_them() {
    let entries = json!([
        {"keys": ["User keeps"], "match_scenario": true, "content": "Scenario."},
        keyed("Messages only.", &["User keeps"]),
        {"keys": ["gull"], "match_character_personality": true, "content": "Personality."},
        {"keys": ["keeper"], "match_persona_description": true, "content": "Persona."},
        {"keys": ["beacon"], "match_character_description": true, "content": "Description."},
        {"keys": ["/turns[\\s\\S]*beacon/"], "match_character_description": true, "content": "Across."},
        {"keys": ["/^The beacon/m"], "match_character_description": true, "content": "Not at a field's start."},
        {"keys": ["tide"], "match_scenario": true, "content": "Both."},
        {"keys": ["tide"], "selective": true, "secondary_keys": ["gull"], "match_character_personality": true,
         "content": "Secondary."},
        {"keys": ["User keeps"], "match_scenario": true, "scan_depth": 0, "content": "Depth 0."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    let character = map(json!({"scenario": "{{user}} keeps the light at high tide.", "personality": "A gull.",
                                "description": "The beacon."}));
    let persona = map(json!({"description": "A keeper."}));
    let patch = settings_patch!(character_overrides: character, persona_overrides: persona);
    chat.update_settings(&mut config, &patch).unwrap();
    add_user_turn(&mut chat, "The tide turns.");
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    assert_eq!(
        lore(&full_snapshot(&chat, &config, RequestType::Completion, None)),
        [
            fired("Scenario.", "Matched “User keeps” in the scenario"),
            fired("Personality.", "Matched “gull” in the character personality"),
            fired("Persona.", "Matched “keeper” in the persona description"),
            fired("Description.", "Matched “beacon” in the character description"),
            fired("Across.", "Matched “/turns[\\s\\S]*beacon/”"),
            fired("Both.", "Matched “tide”"),
            fired("Secondary.", "Matched “tide” and “gull” in the character personality"),
        ],
        "the chat's overrides with macros expanded, joined after the messages as SillyTavern joins them; a match \
         starting in the messages names no field; depth 0 scans none"
    );
}

#[test]
fn leading_decorators_activate_or_suppress_an_entry_and_never_render() {
    let entries = json!([
        keyed("@@activate\nActivated.", &["absent"]),
        {"constant": true, "content": "@@dont_activate\nNever constant."},
        keyed("@@dont_activate\nNot by keys.", &["mill"]),
        keyed("@@activate\n@@dont_activate\nActivate first.", &["absent"]),
        keyed("@@unknown\n@@@activate\nA stand-in.", &["absent"]),
        keyed("@@@activate\nNo stand-in without an unknown line.", &["absent"]),
        {"constant": true, "content": "@@@activate\n@@note\nStripped."},
        {"constant": true, "content": " @@dont_activate\nNot leading."},
        {"enabled": false, "content": "@@activate\nDisabled."},
        {"triggers": ["swipe"], "content": "@@activate\nFiltered."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The mill.");
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    assert_eq!(
        lore(&full_snapshot(&chat, &config, RequestType::Completion, None)),
        [
            fired("Activated.", "Decorator @@activate"),
            fired("Activate first.", "Decorator @@activate"),
            fired("A stand-in.", "Decorator @@activate"),
            fired("Stripped.", "Constant"),
            fired(" @@dont_activate\nNot leading.", "Constant"),
        ]
    );
    let stored = &config.lore_book("World").unwrap().entries[0].content;
    assert_eq!(stored, "@@activate\nActivated.", "the decorators stay in the stored content");
}

fn rolled(chat: &Chat, config: &Config, budget: Option<Budget>, rolls: LoreRolls) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let transcript = Transcript::new(chat, None, None);
    let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
    let rules = Rules::of(&chat.state, config).unwrap();
    let transcript = transcript.with_rules(&rules, &macros, false);
    let framed = (chat, &transcript, &macros);
    Snapshot::frame(framed, config, inputs, budget, (RequestType::Completion, None), rolls, None).unwrap().0
}

fn framed(chat: &Chat, config: &Config, budget: Option<Budget>) -> Snapshot {
    rolled(chat, config, budget, LoreRolls::default())
}

#[test]
fn entries_past_the_lore_budget_are_skipped_in_merge_order_and_only_those_ignoring_it_follow() {
    let tokens = |text: &str| estimate_token_weight(measure_token_weight(text)).value.unwrap();
    let entry = |comment: &str, order: i64, content: &str| json!({"comment": comment, "constant": true, "insertion_order": order, "content": content});
    let (mill, road, tower) = ("The mill.", "The road.", "The tower fell in the long storm.");
    let mut wall = entry("Wall", 100, "The {{char}} wall.");
    wall["ignore_budget"] = json!(true);
    let entries = json!([
        wall,
        entry("Gate", 150, "Gate."),
        entry("Tower", 200, tower),
        entry("Road", 300, road),
        entry("Mill", 400, mill),
        {"keys": ["mill"], "ignore_budget": true, "content": "Recursed."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let cap = tokens(mill) + tokens(road) + tokens(tower);
    set_lore(&mut chat, &mut config, json!({"lore_budget_cap": cap}));
    let snapshot = framed(&chat, &config, Some(Budget::new(8192, 512, 0)));
    let contents: Vec<String> = lore(&snapshot).into_iter().map(|(content, _)| content).collect();
    let placed = ["The Assistant wall.", "The road.", "The mill."];
    assert_eq!(contents, placed, "placed lowest insertion order first, and no recursion pass after the overflow");
    let used = tokens(mill) + tokens(road) + tokens("The Assistant wall.");
    assert_eq!(snapshot.lore.budget, Some(LoreBudget { used, budget: cap }), "counted as rendered");
    let skipped: Vec<(String, &str, usize, SkipReason)> = (snapshot.lore.skipped.iter())
        .map(|skipped| (skipped.header(), skipped.book.as_str(), skipped.entry, skipped.reason.clone()))
        .collect();
    let over = SkipReason::OverBudget { budget: cap };
    assert_eq!(
        skipped,
        [
            ("Lore (early) · Tower".to_owned(), "World", 2, over.clone()),
            ("Lore (early) · Gate".to_owned(), "World", 1, over)
        ],
        "the entry reaching the budget exactly is skipped, and so is a later one that would fit"
    );
}

#[test]
fn the_lore_budget_is_a_share_of_the_context_less_the_reply_rounded_and_capped() {
    let mut config = book_config(json!([{"constant": true, "content": "Always."}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let mut budget_of = |values: Value, budget: Budget| {
        set_lore(&mut chat, &mut config, values);
        framed(&chat, &config, Some(budget)).lore.budget.map(|lore| lore.budget)
    };
    let percent = |percent: i64| json!({"lore_budget_percent": percent, "lore_budget_cap": 0});
    assert_eq!(budget_of(percent(25), Budget::new(8192, 512, 300)), Some(1920), "the margin stays in");
    assert_eq!(budget_of(percent(25), Budget::new(606, 600, 0)), Some(2), "1.5 rounds up");
    assert_eq!(budget_of(percent(1), Budget::new(1000, 990, 0)), Some(1), "at least one token");
    let capped = json!({"lore_budget_percent": 25, "lore_budget_cap": 1000});
    assert_eq!(budget_of(capped, Budget::new(8192, 512, 0)), Some(1000));
    let unbudgeted = framed(&chat, &config, None);
    assert_eq!((unbudgeted.lore.budget, lore(&unbudgeted).len()), (None, 1), "no context size, no lore budget");
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": []}))).unwrap();
    assert_eq!(framed(&chat, &config, Some(Budget::new(8192, 512, 0))).lore.budget, None, "no book scanned");
}

#[test]
fn an_activated_entry_s_content_brings_in_others_until_a_pass_activates_nothing_that_may_recurse() {
    let entries = json!([
        {"comment": "Mara", "keys": ["Mara"], "content": "Mara grew up in Rivertown."},
        {"comment": "Harbor", "keys": ["Mara"], "selective": true, "secondary_keys": ["harbor"],
         "content": "The harbor freezes."},
        {"comment": "Rivertown", "keys": ["rivertown"], "content": "Rivertown sits on the harbor."},
        {"comment": "Boats", "keys": ["rivertown"], "prevent_recursion": true, "content": "Boats leave at dawn."},
        keyed("Dawn is cold.", &["dawn"]),
        {"keys": ["harbor"], "exclude_recursion": true, "content": "Docks."},
        {"keys": ["rivertown"], "scan_depth": 0, "content": "Depth 0."},
        keyed("Across.", &["/Mara\\?[\\s\\S]*Rivertown sits/"])
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Where is Mara?");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    assert_eq!(
        lore(&snapshot),
        [
            item("Mara grew up in Rivertown.", "Matched “Mara”"),
            item("The harbor freezes.", "Matched “Mara” and “harbor” in “Rivertown”"),
            item("Rivertown sits on the harbor.", "Matched “rivertown” in “Mara”"),
            item("Boats leave at dawn.", "Matched “rivertown” in “Mara”"),
            item("Across.", "Matched “/Mara\\?[\\s\\S]*Rivertown sits/”"),
        ],
        "keys are looked for in the messages first, the content joined after them; prevented content, a \
         non-recursable entry and depth 0 stay out"
    );
    let harbor = snapshot.plan.candidates.iter().find(|item| item.content == "The harbor freezes.").unwrap();
    let stored = json!({"kind": "matched_with", "key": "Mara", "secondary": "harbor",
                        "secondary_found_in": {"entry": "Rivertown"}});
    let trigger = &harbor.provenance.trigger;
    assert_eq!(serde_json::to_value(trigger).unwrap(), stored);
    assert_eq!(&serde_json::from_value::<Trigger>(stored).unwrap(), trigger, "read back from a record");
    set_lore(&mut chat, &mut config, json!({"lore_max_recursion_steps": 2}));
    let two = ["Mara grew up in Rivertown.", "Rivertown sits on the harbor.", "Boats leave at dawn."];
    assert_eq!(fired(&chat, &config, RequestType::Completion, None), two, "the first pass and one recursion pass");
}

#[test]
fn delay_levels_open_in_ascending_order_and_held_entries_that_never_fire_are_listed() {
    let entries = json!([
        {"constant": true, "content": "The bell rings."},
        {"comment": "Bell", "keys": ["bell"], "delay_until_recursion": 1, "content": "Bells mean ships."},
        {"comment": "Ships", "keys": ["ships"], "delay_until_recursion": 2, "content": "Ships bring news."},
        {"comment": "Late", "constant": true, "delay_until_recursion": 3, "content": "Late."},
        {"comment": "Quiet", "keys": ["absent"], "delay_until_recursion": 1, "content": "Quiet."},
        {"comment": "Probe", "keys": ["ships"], "selective": true, "selective_logic": "not_any",
         "secondary_keys": ["bell"], "delay_until_recursion": 1, "content": "Probe."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Any ships?");
    let mut scan = |values: Value| {
        set_lore(&mut chat, &mut config, values);
        let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
        (lore(&snapshot), skips(&snapshot))
    };
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let (bell, bells) =
        (fired("The bell rings.", "Constant"), fired("Bells mean ships.", "Matched “bell” in “Entry 1”"));
    let ships = fired("Ships bring news.", "Matched “ships”");
    let all = vec![bell.clone(), bells.clone(), ships.clone(), fired("Late.", "Constant")];
    let delayed = |label: &str, level: i64| (label.to_owned(), SkipReason::DelayedUntilRecursion { level });
    let unlisted = "neither an entry named nowhere nor one its keys fail once its level opens is listed";
    assert_eq!(scan(json!({})), (all, vec![]), "{unlisted}");
    let four = scan(json!({"lore_max_recursion_steps": 4}));
    assert_eq!(four, (vec![bell.clone(), bells, ships], vec![delayed("Late", 3)]));
    let off = scan(json!({"lore_max_recursion_steps": 0, "lore_recursive": false}));
    let held = vec![delayed("Ships", 2), delayed("Late", 3), delayed("Probe", 1)];
    assert_eq!(off, (vec![bell], held), "no recursion pass, no delayed entry");
}

fn preset(rolls: &[(usize, i64)]) -> LoreRolls {
    let rolls = rolls.iter().map(|&(entry, roll)| (("World".to_owned(), entry), roll)).collect();
    LoreRolls { rolls, ..LoreRolls::default() }
}

fn skips(snapshot: &Snapshot) -> Vec<(String, SkipReason)> {
    snapshot.lore.skipped.iter().map(|skipped| (skipped.label.clone(), skipped.reason.clone())).collect()
}

fn failed(label: &str, roll: i64, probability: i64) -> (String, SkipReason) {
    (label.to_owned(), SkipReason::FailedRoll(Roll { roll, probability }))
}

#[test]
fn an_entry_fires_when_its_roll_lands_at_or_under_its_trigger_percentage() {
    let entries = json!([
        {"comment": "Rain", "keys": ["rain"], "probability": 30, "content": "Rain falls."},
        {"comment": "Fog", "keys": ["rain"], "probability": 30, "content": "Fog."},
        {"comment": "Sun", "constant": true, "probability": 30, "content": "Sun."},
        {"comment": "Never", "constant": true, "probability": 0, "content": "Never."},
        {"constant": true, "content": "Always."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Will the rain stop?");
    let rolls = preset(&[(0, 23), (1, 71), (2, 30), (3, 1)]);
    let snapshot = rolled(&chat, &config, None, rolls.clone());
    let fired = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let placed = [
        fired("Rain falls.", "Matched “rain”, rolled 23 of 30%"),
        fired("Sun.", "Constant, rolled 30 of 30%"),
        fired("Always.", "Constant"),
    ];
    assert_eq!(lore(&snapshot), placed);
    let once = "listed once, though the recursion pass scans its key again";
    assert_eq!(skips(&snapshot), [failed("Fog", 71, 30), failed("Never", 1, 0)], "{once}");
    assert_eq!(snapshot.lore.rolls, rolls, "no roll at 100%");
}

#[test]
fn an_entry_rolls_before_the_lore_budget_and_not_once_the_budget_has_overflowed() {
    let tokens = |text: &str| estimate_token_weight(measure_token_weight(text)).value.unwrap();
    let (small, huge) = ("Small.", "A tower of stone stood over the long road for a thousand years.");
    let entry = |comment: &str, probability: i64, content: &str| json!({"comment": comment, "constant": true, "probability": probability, "content": content});
    let entries =
        json!([entry("Big", 50, huge), entry("Small", 100, small), entry("Huge", 100, huge), entry("Late", 50, small)]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let cap = tokens(small) + 1;
    set_lore(&mut chat, &mut config, json!({"lore_budget_cap": cap}));
    let rolls = preset(&[(0, 90)]);
    let snapshot = rolled(&chat, &config, Some(Budget::new(8192, 512, 0)), rolls.clone());
    assert_eq!(lore(&snapshot), [(small.to_owned(), "Constant".to_owned())], "the failed roll spent none of it");
    let over = |label: &str| (label.to_owned(), SkipReason::OverBudget { budget: cap });
    assert_eq!(skips(&snapshot), [failed("Big", 90, 50), over("Huge"), over("Late")]);
    assert_eq!(snapshot.lore.rolls, rolls, "no roll once the budget overflowed");
}

fn member(comment: &str, key: &str, group: &str, extra: Value) -> Value {
    let mut entry = json!({"comment": comment, "keys": [key], "group": group, "content": format!("{comment}.")});
    entry.as_object_mut().unwrap().extend(map(extra));
    entry
}

fn picked(picks: &[(&str, i64, usize)]) -> LoreRolls {
    let picks = picks.iter().map(|&(group, pass, entry)| ((group.to_owned(), pass), ("World".to_owned(), entry)));
    LoreRolls { picks: picks.collect(), ..LoreRolls::default() }
}

fn lost(label: &str, group: &str, winner: &str) -> (String, SkipReason) {
    (label.to_owned(), SkipReason::LostGroup { group: group.to_owned(), winner: winner.to_owned() })
}

#[test]
fn one_member_of_a_group_fires_as_prioritized_or_by_weighted_pick_and_wins_its_other_groups() {
    let prioritized = |order: i64| json!({"group_override": true, "insertion_order": order});
    let entries = json!([
        member("Inn", "tavern", "Tavern", json!({})),
        member("Brawl", "tavern", "Tavern,Noise", json!({})),
        member("Bard", "tavern", " Noise , Noise ", json!({})),
        member("Lone", "tavern", "Lone", json!({})),
        member("Hall", "tavern", "Hall", prioritized(50)),
        member("Great hall", "tavern", "Hall", prioritized(200)),
        member("Hall too", "tavern", "Hall", prioritized(200)),
        member("Plain hall", "tavern", "Hall", json!({}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The tavern.");
    let brawl = rolled(&chat, &config, None, picked(&[("Tavern", 1, 1)]));
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let won = "Matched “tavern”, won group “Tavern” by weighted pick";
    let placed = [
        item("Brawl.", &format!("{won}, won group “Noise” as kept by group “Tavern”")),
        item("Lone.", "Matched “tavern”"),
        item("Great hall.", "Matched “tavern”, won group “Hall” as prioritized"),
    ];
    assert_eq!(lore(&brawl), placed, "the highest insertion order prioritized, first in merge order on ties");
    let hall = |label: &str| lost(label, "Hall", "Great hall");
    let losers = [
        hall("Hall too"),
        lost("Inn", "Tavern", "Brawl"),
        lost("Bard", "Noise", "Brawl"),
        hall("Plain hall"),
        hall("Hall"),
    ];
    assert_eq!(skips(&brawl), losers);
    let groups = &brawl.plan.candidates.iter().find(|item| item.content == "Brawl.").unwrap().provenance.groups;
    let stored = json!([{"weighted_pick": "Tavern"}, {"kept": {"group": "Noise", "by": "Tavern"}}]);
    assert_eq!(serde_json::to_value(groups).unwrap(), stored);
    assert_eq!(&serde_json::from_value::<Vec<GroupWin>>(stored).unwrap(), groups, "read back from a record");
    let inn = rolled(&chat, &config, None, picked(&[("Tavern", 1, 0)]));
    let dropped = [item("Inn.", won), item("Bard.", "Matched “tavern”")];
    assert_eq!(lore(&inn)[..2], dropped, "a member the Tavern group dropped no longer competes for Noise");
    let drawn = rolled(&chat, &config, None, LoreRolls::default());
    let (_, entry) = &drawn.lore.rolls.picks[&("Tavern".to_owned(), 1)];
    assert_eq!(lore(&drawn)[0].0, ["Inn.", "Brawl."][*entry], "the build keeps the pick it drew");
}

#[test]
fn with_group_scoring_a_member_drops_when_another_matched_more_keys() {
    let entries = json!([
        member("Two keys", "mill", "Mill", json!({"keys": ["mill", "river"]})),
        member("Any", "mill", "Mill", json!({"selective": true, "secondary_keys": ["river", "road"]})),
        member(
            "Not all",
            "mill",
            "Mill",
            json!({"keys": ["mill", "river"], "selective": true,
               "selective_logic": "not_all", "secondary_keys": ["road", "wolf"]})
        ),
        member(
            "Partial",
            "mill",
            "Mill",
            json!({"selective_logic": "and_all", "secondary_keys": ["river", "road", "wolf"]})
        ),
        member(
            "All",
            "road",
            "Road",
            json!({"selective": true, "selective_logic": "and_all",
               "secondary_keys": ["river", "mill"]})
        ),
        member("Pair", "road", "Road", json!({"keys": ["road", "river"], "use_group_scoring": true})),
        member("Unscored", "road", "Road", json!({"use_group_scoring": false}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The old mill by the river road.");
    set_lore(&mut chat, &mut config, json!({"lore_group_scoring": true}));
    let scored = rolled(&chat, &config, None, picked(&[("Road", 1, 6)]));
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let placed = [
        item("Any.", "Matched “mill” and “river”, won group “Mill” by most keys"),
        item("Unscored.", "Matched “road”, won group “Road” by weighted pick"),
    ];
    assert_eq!(lore(&scored), placed, "secondary keys count only under any, or all when every one matched");
    let (mill, road) = (|label: &str| lost(label, "Mill", "Any"), |label: &str| lost(label, "Road", "Unscored"));
    let losers = [mill("Two keys"), mill("Not all"), mill("Partial"), road("All"), road("Pair")];
    assert_eq!(skips(&scored), losers, "a member with scoring off never drops");
    set_lore(&mut chat, &mut config, json!({"lore_group_scoring": false}));
    let unscored = lore(&rolled(&chat, &config, None, picked(&[("Mill", 1, 0), ("Road", 1, 5)])));
    assert_eq!(unscored[0], item("Two keys.", "Matched “mill”, won group “Mill” by weighted pick"));
    assert!(!unscored.iter().any(|(content, _)| content == "Pair."), "Pair's own Yes drops it: {unscored:?}");
}

#[test]
fn a_group_with_a_member_activated_in_an_earlier_pass_drops_its_new_members_first() {
    let entries = json!([
        {"comment": "Mara", "keys": ["Mara"], "content": "Mara walks to the harbor."},
        member("Rain", "Mara", "Weather", json!({})),
        member("Docks", "Mara", "Place", json!({})),
        member("Pier", "Mara", "Place", json!({"probability": 50})),
        member("Harbor", "harbor", "Place", json!({})),
        member("Gale", "harbor", "Sea, Weather", json!({})),
        member("Tide", "harbor", "Sea", json!({}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Mara arrives.");
    let rolls = LoreRolls { picks: picked(&[("Place", 1, 3)]).picks, ..preset(&[(3, 90)]) };
    let snapshot = rolled(&chat, &config, None, rolls);
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let placed = [
        item("Mara walks to the harbor.", "Matched “Mara”"),
        item("Rain.", "Matched “Mara”"),
        item("Harbor.", "Matched “harbor” in “Mara”"),
        item("Tide.", "Matched “harbor” in “Mara”"),
    ];
    let open = "a winner that failed its roll leaves the group to a later pass, its loser staying out";
    assert_eq!(lore(&snapshot), placed, "{open}; Gale drops out of Sea before Sea competes");
    assert_eq!(
        skips(&snapshot),
        [lost("Docks", "Place", "Pier"), failed("Pier", 90, 50), lost("Gale", "Weather", "Rain")]
    );
}

#[test]
fn when_two_kept_members_meet_the_later_group_chooses_and_leaves_the_loser_s_group_empty() {
    let entries = json!([
        member("Vane", "bell", "Sky", json!({})),
        member("Xeno", "bell", "Sea, Coast", json!({})),
        member("Wren", "bell", "Sky, Coast", json!({}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The bell.");
    let snapshot = rolled(&chat, &config, None, picked(&[("Sky", 1, 2), ("Coast", 1, 1)]));
    let trigger = "Matched “bell”, won group “Coast” by weighted pick".to_owned();
    assert_eq!(lore(&snapshot), [("Xeno.".to_owned(), trigger)]);
    assert_eq!(skips(&snapshot), [lost("Vane", "Sky", "Wren"), lost("Wren", "Coast", "Xeno")]);
}

fn scan(chat: &mut Chat, config: &mut Config, values: Value) -> Vec<(String, String)> {
    set_lore(chat, config, values);
    lore(&full_snapshot(chat, config, RequestType::Completion, None))
}

#[test]
fn too_few_activations_widen_the_scan_a_message_at_a_time_up_to_a_limit() {
    let entries = json!([
        {"constant": true, "content": "Always."},
        keyed("Mara.", &["Mara"]),
        keyed("Bell.", &["/bel+/"]),
        keyed("Harbor.", &["harbor"]),
        {"keys": ["gulls"], "scan_depth": 2, "content": "Gulls."},
        {"keys": ["beacon"], "match_character_description": true, "content": "Beacon."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for line in ["The harbor sleeps.", "A bell rings.", "Gulls cry.", "Mara waves.", "Hello.", "Hi."] {
        add_user_turn(&mut chat, line);
    }
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let always = item("Always.", "Constant");
    let mara = item("Mara.", "Matched “Mara” at depth 3 (minimum activations)");
    let bell = item("Bell.", "Matched “/bel+/” at depth 5 (minimum activations)");
    let harbor = item("Harbor.", "Matched “harbor” at depth 6 (minimum activations)");
    let three = vec![always.clone(), mara.clone(), bell.clone()];
    assert_eq!(
        scan(&mut chat, &mut config, json!({"lore_min_activations": 3})),
        three,
        "the constant counts, and Harbor is not needed"
    );
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let found = snapshot.plan.candidates.iter().find(|item| item.content == "Bell.").unwrap();
    let stored = json!({"kind": "matched", "key": "/bel+/", "found_in": {"depth": 5}});
    let trigger = &found.provenance.trigger;
    assert_eq!(serde_json::to_value(trigger).unwrap(), stored);
    assert_eq!(&serde_json::from_value::<Trigger>(stored).unwrap(), trigger, "read back from a record");
    let capped = scan(&mut chat, &mut config, json!({"lore_min_activations_depth": 4}));
    assert_eq!(capped, [always.clone(), mara.clone()], "the window stops at the minimum activations depth");
    let whole = json!({"lore_min_activations": 10, "lore_min_activations_depth": 0, "lore_recursive": false});
    let all = vec![always.clone(), mara, bell, harbor];
    assert_eq!(
        scan(&mut chat, &mut config, whole),
        all,
        "the whole chat, recursion off, and Gulls keeping its own depth"
    );
    let tokens = |text: &str| estimate_token_weight(measure_token_weight(text)).value.unwrap();
    let cap = tokens("Always.") + 1;
    set_lore(&mut chat, &mut config, json!({"lore_budget_cap": cap}));
    let over = framed(&chat, &config, Some(Budget::new(8192, 512, 0)));
    let skipped = [("Mara".to_owned(), SkipReason::OverBudget { budget: cap })];
    assert_eq!(skips(&over), skipped, "no wider pass after the budget overflowed");
    set_lore(&mut chat, &mut config, json!({"lore_budget_cap": 0}));
    for _ in 0..995 {
        add_model_turn(&mut chat, "Waves.");
    }
    let deepest = fired(&chat, &config, RequestType::Completion, None);
    assert_eq!(deepest, ["Always.", "Mara.", "Bell."], "the bell at depth 1,000 is reached and the harbor past it not");
    let character = map(json!({"description": "The beacon."}));
    chat.update_settings(&mut config, &settings_patch!(character_overrides: character)).unwrap();
    let beacon = item("Beacon.", "Matched “beacon” in the character description");
    let from_zero = scan(&mut chat, &mut config, json!({"lore_min_activations": 2, "lore_scan_depth": 0}));
    assert_eq!(from_zero, [always, beacon], "a depth of 0 widens to one message and the fields it scans with them");
}

#[test]
fn a_widened_pass_scans_messages_alone_and_a_recursion_pass_follows_it() {
    let entries = json!([
        {"comment": "Keeper", "constant": true, "content": "Mara keeps the harbor lights."},
        {"comment": "Gulls", "keys": ["Mara"], "selective": true, "secondary_keys": ["gulls"],
         "content": "Gulls cry over the quay."},
        {"comment": "Calm", "keys": ["bell"], "selective": true, "selective_logic": "not_any",
         "secondary_keys": ["lights"], "content": "Calm."},
        keyed("Quay.", &["quay"])
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for line in ["The harbor bell tolls.", "Gulls circle.", "Hello.", "Hi."] {
        add_user_turn(&mut chat, line);
    }
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let keeper = item("Mara keeps the harbor lights.", "Constant");
    let gulls =
        item("Gulls cry over the quay.", "Matched “Mara” in “Keeper” and “gulls” at depth 3 (minimum activations)");
    let quay = item("Quay.", "Matched “quay” in “Gulls”");
    let two = scan(&mut chat, &mut config, json!({"lore_min_activations": 2}));
    let found = [keeper.clone(), gulls.clone(), quay.clone()];
    assert_eq!(two, found, "Gulls needs Keeper and the third message, so a recursion pass, and brings in Quay");
    let calm = item("Calm.", "Matched “bell” at depth 4 (minimum activations) and no secondary key");
    let four = scan(&mut chat, &mut config, json!({"lore_min_activations": 4}));
    assert_eq!(four, [keeper, gulls, calm, quay], "the widened pass leaves out the “lights” in Keeper's content");
}

#[test]
fn a_widened_pass_with_no_activated_content_to_rescan_runs_no_recursion_pass() {
    let entries = json!([
        {"comment": "Docks", "keys": ["harbor"], "delay_until_recursion": 1, "content": "Docks."},
        keyed("Mara sails.", &["Mara"])
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for line in ["Mara waves.", "The harbor.", "Hello.", "Hi."] {
        add_user_turn(&mut chat, line);
    }
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let placed = [
        item("Docks.", "Matched “harbor” at depth 3 (minimum activations)"),
        item("Mara sails.", "Matched “Mara” at depth 4 (minimum activations)"),
    ];
    let scanned = scan(&mut chat, &mut config, json!({"lore_min_activations": 1}));
    assert_eq!(scanned, placed, "Docks waits at depth 3 until Mara's content starts a recursion pass, as SillyTavern");
}

fn effect(uid: i64, (start, end): (i64, i64), protected: bool) -> TimedEffect {
    TimedEffect { book: "World".to_owned(), uid, start, end, protected }
}

fn running(sticky: Vec<TimedEffect>, cooldown: Vec<TimedEffect>) -> LoreRolls {
    LoreRolls { effects: TimedEffects { sticky, cooldown }, ..LoreRolls::default() }
}

#[test]
fn a_sticky_entry_fires_without_its_keys_skips_its_roll_and_delay_and_wins_its_group() {
    let entries = json!([
        {"comment": "Dragon", "keys": ["dragon"], "sticky": 3, "probability": 30, "delay_until_recursion": 1,
         "group": "Beast", "content": "Dragon."},
        member("Wyrm", "roar", "Beast", json!({})),
        {"comment": "Asleep", "keys": ["dragon"], "sticky": 3, "enabled": false, "content": "Asleep."},
        {"comment": "Quiet", "keys": ["dragon"], "sticky": 3, "content": "@@dont_activate\nQuiet."},
        {"comment": "Steady", "constant": true, "sticky": 3, "probability": 30, "content": "Steady."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "The wyrm lets out a roar.");
    let periods: Vec<TimedEffect> = [0, 2, 3, 4].map(|uid| effect(uid, (0, 3), false)).to_vec();
    let rolls = LoreRolls { rolls: preset(&[(0, 99), (4, 99)]).rolls, ..running(periods.clone(), Vec::new()) };
    let snapshot = rolled(&chat, &config, None, rolls);
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let sticky = "Sticky, 2 more messages, won group “Beast” as sticky";
    let placed = [item("Dragon.", sticky), item("Steady.", "Constant")];
    assert_eq!(lore(&snapshot), placed, "a disabled entry and @@dont_activate stay off, a constant reads Constant");
    assert_eq!(skips(&snapshot), [lost("Wyrm", "Beast", "Dragon")]);
    assert_eq!(snapshot.lore.timed, TimedEffects { sticky: periods, cooldown: Vec::new() }, "running, not restarted");
}

#[test]
fn two_sticky_members_of_a_group_compete_and_the_members_they_drop_lose_to_the_winner() {
    let entries = json!([
        member("Ash", "smoke", "Fire", json!({"sticky": 3})),
        member("Blaze", "smoke", "Fire", json!({"sticky": 3})),
        member("Cinder", "smoke", "Fire", json!({}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Smoke rises.");
    let periods = vec![effect(0, (0, 3), false), effect(1, (0, 3), false)];
    let rolls = LoreRolls { picks: picked(&[("Fire", 1, 1)]).picks, ..running(periods, Vec::new()) };
    let snapshot = rolled(&chat, &config, None, rolls);
    let won = "Sticky, 2 more messages, won group “Fire” by weighted pick";
    assert_eq!(lore(&snapshot), [("Blaze.".to_owned(), won.to_owned())]);
    assert_eq!(skips(&snapshot), [lost("Ash", "Fire", "Blaze"), lost("Cinder", "Fire", "Blaze")]);
}

#[test]
fn a_sticky_member_that_loses_its_group_leaves_its_other_groups_to_their_other_members() {
    let entries = json!([
        member("Soot", "smoke", "Fire, Hearth", json!({"sticky": 3})),
        member("Torch", "smoke", "Fire", json!({"sticky": 3, "group_override": true})),
        member("Kettle", "smoke", "Hearth", json!({}))
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Smoke rises.");
    let periods = vec![effect(0, (0, 3), false), effect(1, (0, 3), false)];
    let snapshot = rolled(&chat, &config, None, running(periods, Vec::new()));
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let torch = item("Torch.", "Sticky, 2 more messages, won group “Fire” as prioritized");
    assert_eq!(lore(&snapshot), [torch, item("Kettle.", "Matched “smoke”")]);
    assert_eq!(skips(&snapshot), [lost("Soot", "Fire", "Torch")]);
}

#[test]
fn sticky_entries_are_counted_against_the_lore_budget_first() {
    let tokens = |text: &str| estimate_token_weight(measure_token_weight(text)).value.unwrap();
    let entries = json!([
        {"comment": "Wall", "constant": true, "content": "The wall stands."},
        {"comment": "Gate", "keys": ["gate"], "sticky": 2, "content": "The gate holds."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "Hello.");
    let cap = tokens("The gate holds.") + 1;
    set_lore(&mut chat, &mut config, json!({"lore_budget_cap": cap}));
    let snapshot =
        rolled(&chat, &config, Some(Budget::new(8192, 512, 0)), running(vec![effect(1, (0, 2), false)], vec![]));
    assert_eq!(lore(&snapshot), [("The gate holds.".to_owned(), "Sticky, 1 more message".to_owned())]);
    assert_eq!(skips(&snapshot), [("Wall".to_owned(), SkipReason::OverBudget { budget: cap })]);
}

#[test]
fn cooldown_and_delay_hold_an_entry_back_and_its_firing_starts_its_periods() {
    let entries = json!([
        {"comment": "Ember", "keys": ["ember"], "sticky": 2, "cooldown": 3, "content": "Ember."},
        {"comment": "Frost", "keys": ["frost"], "cooldown": 4, "content": "Frost."},
        {"comment": "Gale", "constant": true, "delay": 5, "content": "Gale."},
        {"comment": "Haze", "keys": ["haze"], "delay": 5, "content": "Haze."},
        {"comment": "Mist", "keys": ["mist"], "cooldown": 2, "content": "Mist."},
        {"comment": "Fog", "keys": ["frost"], "cooldown": 2, "probability": 50, "content": "Fog."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for line in ["One.", "Two.", "Ember and frost."] {
        add_user_turn(&mut chat, line);
    }
    let cooling = vec![effect(0, (1, 4), false), effect(1, (1, 4), false), effect(4, (2, 4), false)];
    let rolls = LoreRolls { rolls: preset(&[(5, 90)]).rolls, ..running(vec![effect(0, (1, 3), false)], cooling) };
    let held = rolled(&chat, &config, None, rolls);
    assert!(lore(&held).is_empty(), "{:?}", lore(&held));
    let skipped = [
        failed("Fog", 90, 50),
        ("Ember".to_owned(), SkipReason::OnCooldown { remaining: 3 }),
        ("Frost".to_owned(), SkipReason::OnCooldown { remaining: 1 }),
        ("Gale".to_owned(), SkipReason::Delayed { messages: 5 }),
    ];
    assert_eq!(skips(&held), skipped, "its sticky period over, Ember cools down again; no key, no row");
    let cooled = TimedEffects {
        sticky: vec![],
        cooldown: vec![effect(0, (3, 6), true), effect(1, (1, 4), false), effect(4, (2, 4), false)],
    };
    assert_eq!(held.lore.timed, cooled);
    for line in ["Three.", "Four.", "Ember and frost."] {
        add_user_turn(&mut chat, line);
    }
    let rolls = LoreRolls { rolls: preset(&[(5, 90)]).rolls, effects: cooled, ..LoreRolls::default() };
    let fired = rolled(&chat, &config, None, rolls);
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let placed = [item("Ember.", "Matched “ember”"), item("Frost.", "Matched “frost”"), item("Gale.", "Constant")];
    assert_eq!(lore(&fired), placed);
    let started = TimedEffects {
        sticky: vec![effect(0, (6, 8), false)],
        cooldown: vec![effect(0, (6, 9), false), effect(1, (6, 10), false)],
    };
    assert_eq!(fired.lore.timed, started, "only the entries that fired start periods, Fog having failed its roll");
}

#[test]
fn a_period_ends_at_its_count_unless_the_chat_has_not_reached_its_start_or_its_entry_changed() {
    let entries = json!([
        {"comment": "Ember", "keys": ["ember"], "sticky": 2, "content": "Ember."},
        {"comment": "Frost", "keys": ["frost"], "content": "Frost."},
        {"comment": "Gale", "keys": ["gale"], "cooldown": 3, "content": "Gale."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for line in ["One.", "Two.", "Three."] {
        add_user_turn(&mut chat, line);
    }
    let elsewhere = |uid: i64, end: i64| TimedEffect { book: "Elsewhere".to_owned(), ..effect(uid, (0, end), false) };
    let sticky = vec![effect(0, (3, 6), false), effect(1, (0, 5), false), elsewhere(0, 4), elsewhere(1, 3)];
    let cooldown = vec![effect(2, (3, 6), true)];
    let snapshot = rolled(&chat, &config, None, running(sticky, cooldown.clone()));
    assert!(lore(&snapshot).is_empty(), "{:?}", lore(&snapshot));
    let kept = TimedEffects { sticky: vec![elsewhere(0, 4)], cooldown };
    let why = "a period set at this count or later goes unless protected, one whose entry is no longer sticky goes, \
               and one whose entry is not scanned lasts until its end";
    assert_eq!(snapshot.lore.timed, kept, "{why}");
}

fn plan(chat: &Chat, config: &Config, generation: (RequestType, Option<Uuid>)) -> Snapshot {
    let parity = ParityDeltas::default();
    estimator(&NoCounts).freeze_prompt_snapshot((chat, None, None), config, &parity, generation, None, None).unwrap()
}

#[test]
fn prompt_rules_rewrite_the_messages_in_their_depths_the_scan_and_every_activated_entry_whatever_its_depth() {
    let entries = json!([
        {"constant": true, "content": "A secret [mood]."},
        {"constant": true, "position": "at_depth", "depth": 0, "content": "Deep [mood]."},
        keyed("Unseen.", &["two [mood]"]),
        keyed("Seen.", &["three [mood]"])
    ]);
    let mut config = book_config(entries);
    let everywhere = json!(["your_messages", "replies", "lore_content"]);
    for (name, rule) in [
        ("Old", json!({"pattern": "/ \\[mood\\]/g", "mode": "prompt_only", "min_depth": 1, "applies_to": everywhere})),
        ("Lore", json!({"pattern": "secret", "replacement": "hidden", "applies_to": ["lore_content"]})),
    ] {
        let mut values = map(rule);
        values.insert("global".to_owned(), json!(true));
        config.create_item(Kind::RegexScript, None, name, &values).unwrap();
    }
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    add_user_turn(&mut chat, "One [mood].");
    add_model_turn(&mut chat, "Two [mood].");
    add_user_turn(&mut chat, "Three [mood].");
    let snapshot = plan(&chat, &config, (RequestType::Completion, None));
    let said = |snapshot: &Snapshot| -> Vec<String> {
        let messages = snapshot.plan.candidates.iter().filter(|item| item.kind == CandidateKind::ChatMessage);
        messages.map(|item| item.content.clone()).collect()
    };
    assert_eq!(said(&snapshot), ["One.", "Two.", "Three [mood]."]);
    let fired: Vec<String> = lore(&snapshot).into_iter().map(|(content, _)| content).collect();
    assert_eq!(fired, ["A hidden.", "Seen.", "Deep."]);
    let budgeted = framed(&chat, &config, Some(Budget::new(8192, 512, 0))).lore.budget.unwrap();
    let tokens = |text: &str| estimate_token_weight(measure_token_weight(text)).value.unwrap();
    assert_eq!(
        budgeted.used,
        fired.iter().map(|content| tokens(content)).sum::<i64>(),
        "the budget counts what is sent"
    );
    let continued = plan(&chat, &config, (RequestType::CompletionContinue, None));
    assert_eq!(said(&continued), ["One.", "Two [mood].", "Three [mood]."], "the message continued is depth -1");
}

#[test]
fn a_build_reads_the_state_recorded_by_the_nearest_reply_up_its_path() {
    let entries = json!([
        {"comment": "Dragon", "keys": ["dragon"], "sticky": 4, "content": "Dragon."},
        {"comment": "Bell", "keys": ["bell"], "cooldown": 9, "content": "Bell."}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    let reply = |chat: &mut Chat, said: &str| {
        add_user_turn(chat, said);
        let snapshot = plan(chat, &config, (RequestType::Completion, None));
        let id = add_model_turn(chat, "Go on.");
        chat.keep_snapshot(id, snapshot);
        tail_turn_id(chat)
    };
    reply(&mut chat, "A dragon lands.");
    let rung = reply(&mut chat, "The bell rings.");
    let item = |content: &str, trigger: &str| (content.to_owned(), trigger.to_owned());
    let swiped = plan(&chat, &config, (RequestType::CompletionSwipe, Some(rung)));
    let fresh = [item("Dragon.", "Sticky, 2 more messages"), item("Bell.", "Matched “bell”")];
    assert_eq!(lore(&swiped), fresh, "a swipe drops what the swiped reply started");
    let continuing = (RequestType::CompletionContinue, None);
    let continued = plan(&chat, &config, continuing);
    let sticky = [item("Dragon.", "Sticky, 1 more message")];
    assert_eq!(lore(&continued), sticky, "a continue reads the reply it continues, and counts it");
    assert_eq!(skips(&continued), [("Bell".to_owned(), SkipReason::OnCooldown { remaining: 8 })]);
}

#[test]
fn an_entry_at_depth_goes_into_the_history_as_its_role() {
    let entries = json!([
        {"comment": "Rain", "constant": true, "position": "at_depth", "insertion_order": 200, "content": "Rain falls."},
        {"comment": "Fog", "constant": true, "position": "at_depth", "content": "Fog rolls in."},
        {"comment": "Wave", "constant": true, "position": "at_depth", "depth": 0, "role": "user", "content": "{{user}} waves."},
        {"comment": "Empty", "constant": true, "position": "at_depth", "content": ""}
    ]);
    let mut config = book_config(entries);
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    for turn in ["One.", "Two.", "Three.", "Four.", "Five."] {
        add_user_turn(&mut chat, turn);
    }
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let placed: Vec<(String, Placement, Role, String)> = (snapshot.plan.candidates.iter())
        .filter(|item| item.kind == CandidateKind::LoreAtDepth)
        .map(|item| (item.header(Numbers::Live(None, None)), item.placement, item.role, item.content.clone()))
        .collect();
    let at = |header: &str, depth, role, content: &str| {
        (header.to_owned(), Placement::Depth(depth), role, content.to_owned())
    };
    assert_eq!(
        placed,
        [
            at("Lore at depth 4 (system) · Fog", 4, Role::System, "Fog rolls in."),
            at("Lore at depth 0 (user) · Wave", 0, Role::User, "User waves."),
            at("Lore at depth 4 (system) · Rain", 4, Role::System, "Rain falls."),
        ],
        "lowest insertion order first, at depth 4 as system by default, and an empty entry emits nothing"
    );
}

#[test]
fn entries_beside_the_examples_split_into_blocks_around_the_character_s_own_in_sillytavern_s_order() {
    let beside = |comment: &str, position: &str, order: i64, content: &str| json!({"comment": comment, "constant": true, "position": position, "insertion_order": order, "content": content});
    let entries = json!([
        beside("Early", "before_examples", 100, "{{user}}: Hi\n{{char}}: Hello"),
        beside("Earliest", "before_examples", 200, "<START>\n{{user}}: First?<start>Narration only."),
        beside("Last", "after_examples", 300, "{{char}}: Last."),
        beside("Late", "after_examples", 100, "{{char}}: Late.")
    ]);
    let mut config = book_config(entries);
    stage_context(&mut config, json!({"example_separator": "***"}));
    let mut chat = chat(&mut config, koboldcpp::KEY, None);
    chat.set_setting(&config, Kind::Character, "example_messages", &json!(["{{user}}: Own?\n{{char}}: Own."])).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let examples: Vec<(String, Role, String, i32)> = (snapshot.plan.candidates.iter())
        .filter(|item| item.kind.is_example())
        .map(|item| (item.header(Numbers::Live(None, None)), item.role, item.content.clone(), item.priority))
        .collect();
    let example = |header: &str, role, content: &str| (header.to_owned(), role, content.to_owned(), -100);
    assert_eq!(
        examples,
        [
            example("Lore before examples · Earliest · User", Role::User, "First?"),
            example("Lore before examples · Earliest", Role::System, "Narration only."),
            example("Lore before examples · Early · User", Role::User, "Hi"),
            example("Lore before examples · Early · Assistant", Role::Assistant, "Hello"),
            example("Character · Example Messages · User", Role::User, "Own?"),
            example("Character · Example Messages · Assistant", Role::Assistant, "Own."),
            example("Lore after examples · Late · Assistant", Role::Assistant, "Late."),
            example("Lore after examples · Last · Assistant", Role::Assistant, "Last."),
        ],
        "before them highest insertion order first, after them lowest first, at the examples' priority"
    );
    let prompt = snapshot.inputs.render_text_completions_prompt(&snapshot.plan.candidates, RequestType::Completion);
    let blocks = "***\nUser:\nFirst?\n\n***\nSystem:\nNarration only.\n\n***\nUser:\nHi\n\nAssistant:\nHello\n\n\
                  ***\nUser:\nOwn?\n\nAssistant:\nOwn.\n\n***\nAssistant:\nLate.\n\n***\nAssistant:\nLast.\n\n\
                  User:\nHello.";
    assert!(prompt.as_deref().unwrap().contains(blocks), "each block under its own separator: {prompt:?}");
    stage_context(&mut config, json!({"rows": [{"section": "system_prompt"}]}));
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    assert!(!snapshot.plan.candidates.iter().any(|item| item.kind.is_example()), "dropped with the Character row");
    let skipped: Vec<(String, SkipReason)> =
        snapshot.lore.skipped.iter().map(|skipped| (skipped.header(), skipped.reason.clone())).collect();
    let unplaced = |header: &str| (header.to_owned(), SkipReason::ExamplesNotInPrompt);
    assert_eq!(
        skipped,
        [
            unplaced("Lore before examples · Early"),
            unplaced("Lore after examples · Late"),
            unplaced("Lore before examples · Earliest"),
            unplaced("Lore after examples · Last"),
        ],
        "but still fired, so they are listed"
    );
}

fn outlet(comment: &str, name: &str, order: i64, content: &str) -> Value {
    json!({"comment": comment, "constant": true, "position": "outlet", "outlet_name": name, "insertion_order": order, "content": content})
}

fn fed(item: &Candidate) -> (String, Vec<String>) {
    (item.content.clone(), item.outlets.iter().map(OutletFeed::header).collect())
}

#[test]
fn an_outlet_fills_each_prompt_text_naming_it_and_lists_the_entries_that_fed_it() {
    let entries = json!([
        outlet("Trophy", "\u{a0}Trophies ", 100, "A silver cup."),
        outlet("Medal", "Trophies", 200, "A bronze medal."),
        outlet("Badge", "Prefix", 100, "A badge."),
        outlet("Lost", "Nowhere", 100, "Lost."),
        outlet("Nameless", "", 100, "Unnamed."),
        {"comment": "Echo", "keys": ["bronze"], "match_persona_description": true, "exclude_recursion": true, "content": "Echoed."},
        {"comment": "Inner", "constant": true, "content": "Inside {{outlet::Trophies}} lore."}
    ]);
    let mut config = book_config(entries);
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "lore_early"},
        {"section": "persona", "prefix": "[{{outlet::Prefix}}] "},
        {"section": "character"},
        {"section": "scenario", "prefix": "{{outlet::Nowhere}}"}
    ]);
    stage_context(&mut config, json!({"rows": rows, "normalize_whitespace": true}));
    config.update_item(Kind::Persona, "User", &map(json!({"description": "Ada keeps {{outlet::Trophies}}"}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Rules. {{outlet::Trophies}}{{outlet::Empty}}"));
    let examples =
        json!(["{{char}}: See {{outlet::Trophies}}\n\n{{outlet::Empty}}\n\nNow.\n{{user}}: {{outlet::Empty}}"]);
    chat.set_setting(&config, Kind::Character, "example_messages", &examples).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let item = |kind| snapshot.plan.candidates.iter().find(|item| item.kind == kind).unwrap();
    let trophies = "A bronze medal.\nA silver cup.";
    let feeds = |labels: &[&str]| labels.iter().map(|label| (*label).to_owned()).collect::<Vec<_>>();
    let (medal, trophy) = ("Outlet “Trophies” · Medal", "Outlet “Trophies” · Trophy");
    assert_eq!(
        fed(item(CandidateKind::SystemPrompt)),
        (format!("Rules. {trophies}"), feeds(&[medal, trophy])),
        "highest insertion order first, the names trimmed"
    );
    assert_eq!(fed(item(CandidateKind::Persona)), (format!("Ada keeps {trophies}"), feeds(&[medal, trophy])));
    assert_eq!(snapshot.inputs.rows[2].prefix, "[A badge.] ");
    let prefixed: Vec<(usize, Vec<String>)> = (snapshot.inputs.prefix_outlets.iter())
        .map(|(row, fed)| (*row, fed.iter().map(OutletFeed::header).collect()))
        .collect();
    assert_eq!(prefixed, [(2, feeds(&["Outlet “Prefix” · Badge"]))], "kept with the row, for the item heading it");
    assert_eq!(snapshot.inputs.rows[4].prefix, "", "a row with no item renders no prefix");
    let examples: Vec<(String, Vec<String>)> =
        snapshot.plan.candidates.iter().filter(|item| item.kind.is_example()).map(fed).collect();
    let example = (format!("See {trophies}\n\nNow."), feeds(&[medal, trophy]));
    assert_eq!(examples, [example], "an outlet nothing fed is empty, and the text formats once it is filled");
    let lore: Vec<String> = lore(&snapshot).into_iter().map(|(content, _)| content).collect();
    assert_eq!(lore, ["Inside  lore."], "lore content and scanned fields see an outlet as nothing");
    let skipped: Vec<(String, SkipReason)> =
        snapshot.lore.skipped.iter().map(|skipped| (skipped.header(), skipped.reason.clone())).collect();
    let unused = SkipReason::OutletUnused { name: "Nowhere".to_owned() };
    assert_eq!(
        skipped,
        [("Lore outlet · Lost".to_owned(), unused), ("Lore outlet · Nameless".to_owned(), SkipReason::NoOutletName)]
    );
    let sysgen = estimator(&NoCounts)
        .freeze_prompt_snapshot(
            (&chat, None, Some("Describe {{outlet::Nowhere}}")),
            &config,
            &ParityDeltas::default(),
            (RequestType::Sysgen, None),
            None,
            None,
        )
        .unwrap();
    let prompt = sysgen.plan.candidates.iter().find(|item| item.kind == CandidateKind::SysgenPrompt).unwrap();
    assert_eq!(fed(prompt), ("Describe Lost.".to_owned(), feeds(&["Outlet “Nowhere” · Lost"])));
    let skipped: Vec<String> = sysgen.lore.skipped.iter().map(|skipped| skipped.header()).collect();
    assert_eq!(skipped, ["Lore outlet · Nameless"], "the /sysgen prompt uses the outlet");
}
