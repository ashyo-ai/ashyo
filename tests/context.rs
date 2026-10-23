use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use ashyo::chat::{self, Chat, Patch};
use ashyo::config::{Config, Kind, Protocol, ProviderKey};
use ashyo::context::{
    Budget, Category, Collector, ESTIMATOR_MARGIN, Estimate, EvictionRun, EvictionStrategy, Item, Method, Numbers,
    Origin, Overhead, PromptEstimate, ProviderCounts, RejectionKind, Replan, RequestType, Snapshot,
    build_prompt_budget, build_prompt_estimate, build_prompt_overview, collect_context_item_groups,
    effective_context_size, ensure_chat_context_size, estimate_overhead, estimate_token_weight,
    fetch_chat_connection_context_size, freeze_context_budget, front_slack, measure_context_row_item_weight,
    measure_token_weight, share_prompt_total, update_chat_connection_context_size,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Lore, Placement, Role};
use ashyo::provider::koboldcpp;
use ashyo::provider::openrouter;
use ashyo::settings_patch;
use serde_json::{Value, json};

use crate::chats;
use crate::estimate;
use crate::json;
use crate::staging;
use crate::transcript;

use chats::{chat, config, openrouter_chat, stage_context, stage_instruct};
use estimate::{DenseCounts, NoCounts, candidates, estimate_every_item, estimated, estimator, full_snapshot, placed};
use json::map;
use staging::{rain_trigger, roll_rain};
use transcript::{
    SYSTEM_PROMPT, add_model_turn, add_system_turn, add_user_turn, populate_greeting_first_transcript,
    populate_long_transcript, populate_standard_transcript, tail_turn_id,
};

fn set_character(chat: &mut Chat, config: &Config, key: &str, value: &Value) {
    chat.set_setting(config, Kind::Character, key, value).unwrap();
}

fn snapshot(chat: &Chat, config: &Config, request_type: RequestType) -> Snapshot {
    full_snapshot(chat, config, request_type, None)
}

struct StubCounts {
    item: Option<i64>,
    prompt: Option<i64>,
}

impl ProviderCounts for StubCounts {
    fn count_item(&self, _: &Inputs, _: &[Candidate], _: usize) -> Option<i64> {
        self.item
    }

    fn count_prompt(&self, _: &Snapshot) -> Option<i64> {
        self.prompt
    }
}

fn item(kind: CandidateKind) -> Candidate {
    Candidate::new(kind, Role::System, String::new(), 0, Collector::Transcript)
}

fn item_with(kind: CandidateKind, participant: Option<&str>, parent: Option<&str>) -> Candidate {
    Candidate { participant: participant.map(str::to_owned), parent_id: parent.map(str::to_owned), ..item(kind) }
}

#[test]
fn an_item_s_header_names_its_turn_participant_label_or_placement() {
    let mut config = config(&json!([{"section": "system_prompt"}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Hello.");
    let turn = tail_turn_id(&chat).to_string();
    let message = item_with(CandidateKind::ChatMessage, Some("Alice"), Some(&turn));
    assert_eq!(message.presentation(Numbers::Live(Some(&chat), None)).header, "Turn 1 · Alice");
    let lore = |label: &str| Some(Lore { entry: 0, label: label.to_owned(), merge_position: 0 });
    let named = Candidate { lore: lore("Dragons"), ..item(CandidateKind::LoreLate) };
    let cases = [
        (message, "Turn · Alice"),
        (item_with(CandidateKind::CharacterExampleMessages, Some("User"), None), "Character · Example Messages · User"),
        (item(CandidateKind::CharacterExampleMessages), "Character · Example Messages"),
        (named.clone(), "Lore (late) · Dragons"),
        (Candidate { lore: lore(""), ..item(CandidateKind::LoreEarly) }, "Lore (early)"),
        (Candidate { placement: Placement::Depth(4), ..named.clone() }, "Lore (late) · Depth 4 · System · Dragons"),
        (
            Candidate { placement: Placement::AfterHistory, role: Role::User, ..item(CandidateKind::LoreLate) },
            "Lore (late) · After history",
        ),
    ];
    for (candidate, header) in &cases {
        assert_eq!(candidate.header(Numbers::Live(None, None)), *header);
    }
    assert_eq!(Origin::LoreBook.label(), "Lore book");
    let item =
        |candidate: Candidate| Item { presentation: candidate.presentation(Numbers::Live(None, None)), candidate };
    let booked = Candidate { source_id: Some("World".to_owned()), ..named };
    assert_eq!(item(booked).origin(), "Lore book “World”", "the detail line names the book");
    assert_eq!(item(self::item(CandidateKind::SystemPrompt)).origin(), "Context Template");
}

#[test]
fn groups_partition_items_by_category_and_declaration_order() {
    let items = [
        item(CandidateKind::ChatMessage),
        item(CandidateKind::SystemPrompt),
        item(CandidateKind::Scenario),
        item(CandidateKind::Persona),
        item(CandidateKind::ChatMessage),
        item(CandidateKind::CharacterDescription),
        item(CandidateKind::UserFillerMessage),
    ];
    let groups = collect_context_item_groups(&items);
    let categories: Vec<Category> = groups.iter().map(|group| group.category).collect();
    assert_eq!(categories, [Category::SystemPrompt, Category::Injections, Category::ChatHistory]);
    assert_eq!(groups.iter().map(|group| group.count).collect::<Vec<_>>(), [None, Some(4), Some(2)]);
    let total: usize = groups.iter().map(|group| group.items.len()).sum();
    assert_eq!(total, items.len());
    let kinds: Vec<CandidateKind> = groups[1].children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            CandidateKind::CharacterDescription,
            CandidateKind::Scenario,
            CandidateKind::Persona,
            CandidateKind::UserFillerMessage
        ],
        "declared kinds in their order, the undeclared last"
    );
    assert!(groups[0].children.is_empty());
    assert!(groups[2].children.is_empty());
}

#[test]
fn a_character_preferring_its_card_s_texts_sends_them_for_the_chat_s_system_prompt_and_after_the_history() {
    use CandidateKind::{PostHistoryInstructions, SystemPrompt};
    use Placement::{AfterHistory, Top};
    let mut config = config(&json!([{"section": "system_prompt"}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Be kind."));
    add_user_turn(&mut chat, "Hello.");
    set_character(&mut chat, &config, "system_prompt", &json!("Card. {{original}}"));
    set_character(&mut chat, &config, "post_history_instructions", &json!("Stay {{char}}.{{original}}"));
    let sent = |chat: &Chat, config: &Config| {
        let items = candidates(chat, config).into_iter().filter(|item| item.kind != CandidateKind::ChatMessage);
        let origin = |item: &Candidate| item.presentation(Numbers::Live(None, None)).origin;
        let sent = items.map(|item| (item.kind, item.content.clone(), item.placement, item.role, origin(&item)));
        sent.collect::<Vec<_>>()
    };
    let own = vec![(SystemPrompt, "Be kind.".to_owned(), Top, Role::System, Origin::ContextTemplate)];
    assert_eq!(sent(&chat, &config), own, "the card's texts wait for the character to prefer them");
    set_character(&mut chat, &config, "prefer_system_prompt", &json!(true));
    set_character(&mut chat, &config, "prefer_post_history_instructions", &json!(true));
    let card = [
        (SystemPrompt, "Card. Be kind.".to_owned(), Top, Role::System, Origin::CharacterCard),
        (PostHistoryInstructions, "Stay Assistant.".to_owned(), AfterHistory, Role::System, Origin::CharacterCard),
    ];
    assert_eq!(sent(&chat, &config), card, "the card's texts in its place and after the history");
    set_character(&mut chat, &config, "system_prompt", &json!(" \n"));
    set_character(&mut chat, &config, "post_history_instructions", &json!(""));
    assert_eq!(sent(&chat, &config), own, "a blank card text replaces nothing");
}

fn examples_chat(blocks: &Value) -> (Config, Chat) {
    let mut config = character_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", blocks);
    (config, chat)
}

fn kinds(candidates: &[Candidate]) -> Vec<CandidateKind> {
    candidates.iter().map(|candidate| candidate.kind).collect()
}

fn examples(candidates: &[Candidate]) -> Vec<&Candidate> {
    candidates.iter().filter(|candidate| candidate.kind == CandidateKind::CharacterExampleMessages).collect()
}

#[test]
fn example_blocks_become_role_messages() {
    let blocks = json!(["{{user}}: Hi there\nand another line\n{{char}}: Hello back", "{{user}}: Second block?"]);
    let (config, mut chat) = examples_chat(&blocks);
    add_user_turn(&mut chat, "Hello.");
    let candidates = candidates(&chat, &config);
    let items = examples(&candidates);
    assert_eq!(items.iter().map(|item| item.role).collect::<Vec<_>>(), [Role::User, Role::Assistant, Role::User]);
    let contents: Vec<&str> = items.iter().map(|item| item.content.as_str()).collect();
    assert_eq!(contents, ["Hi there\nand another line", "Hello back", "Second block?"]);
    let participants: Vec<Option<&str>> = items.iter().map(|item| item.participant.as_deref()).collect();
    assert_eq!(participants, [Some("User"), Some("Assistant"), Some("User")]);
    let parents: Vec<Option<&str>> = items.iter().map(|item| item.parent_id.as_deref()).collect();
    assert_eq!(parents, [Some("example-block-0"), Some("example-block-0"), Some("example-block-1")]);
    assert!(items.iter().all(|item| item.priority == -100));
    assert!(items.iter().all(|item| item.provenance.collector == Collector::CharacterExampleMessages));
}

#[test]
fn example_lines_before_the_first_marker_drop() {
    let (config, chat) = examples_chat(&json!(["narration first\n{{user}}: A question"]));
    let candidates = candidates(&chat, &config);
    assert_eq!(examples(&candidates).iter().map(|item| item.content.as_str()).collect::<Vec<_>>(), ["A question"]);
}

#[test]
fn an_unattributed_example_block_is_a_system_item() {
    let (config, chat) = examples_chat(&json!(["Pure narration with no speakers.", "  \n "]));
    let candidates = candidates(&chat, &config);
    let items = examples(&candidates);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].role, Role::System);
    assert_eq!(items[0].content, "Pure narration with no speakers.");
    assert_eq!(items[0].participant, None);
}

#[test]
fn candidates_are_collected_in_prompt_order_with_their_contents_and_each_message_s_turn_and_speaker() {
    let mut config = config(&json!([
        {"section": "scenario"},
        {"section": "system_prompt"},
        {"section": "lore_early"},
        {"section": "persona"},
        {"section": "character"},
        {"section": "persona"}
    ]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "personality", &json!("Warm and wry."));
    set_character(&mut chat, &config, "scenario", &json!("A rainy border town."));
    set_character(&mut chat, &config, "example_messages", &json!(["{{user}}: Hi?"]));
    add_user_turn(&mut chat, "Hello.");
    let user = tail_turn_id(&chat);
    add_model_turn(&mut chat, "A reply.");
    let candidates = candidates(&chat, &config);
    assert_eq!(
        kinds(&candidates),
        [
            CandidateKind::SystemPrompt,
            CandidateKind::Scenario,
            CandidateKind::Persona,
            CandidateKind::CharacterDescription,
            CandidateKind::CharacterPersonality,
            CandidateKind::CharacterExampleMessages,
            CandidateKind::ChatMessage,
            CandidateKind::ChatMessage
        ]
    );
    assert_eq!(candidates[0].content, SYSTEM_PROMPT);
    assert_eq!(candidates[1].content, "A rainy border town.");
    assert_eq!(candidates[2].content, "A curious human.");
    let message = &candidates[6];
    assert_eq!(message.role, Role::User);
    assert_eq!(message.participant.as_deref(), Some("User"));
    assert_eq!(message.parent_id, Some(user.to_string()));
    assert_eq!(message.content, "Hello.");
    assert_eq!(candidates[7].role, Role::Assistant);
    assert_eq!(candidates[7].participant.as_deref(), Some("Assistant"));
}

#[test]
fn empty_disabled_hidden_and_skipped_items_are_left_out() {
    let mut config = config(&json!([
        {"section": "system_prompt"},
        {"section": "persona", "enabled": false},
        {"section": "scenario"}
    ]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(""));
    add_user_turn(&mut chat, "Hello.");
    let first = tail_turn_id(&chat);
    add_model_turn(&mut chat, "A reply.");
    let second = tail_turn_id(&chat);
    add_user_turn(&mut chat, "More.");
    chat.toggle_turn(first).unwrap();
    let candidates = full_snapshot(&chat, &config, RequestType::Completion, Some(second)).plan.candidates;
    assert_eq!(kinds(&candidates), [CandidateKind::ChatMessage]);
    assert_eq!(candidates[0].content, "More.");
}

#[test]
fn collected_content_is_formatted_as_the_context_template_sets() {
    let mut config = config(&json!([{"section": "system_prompt"}, {"section": "character"}]));
    config
        .update_item(Kind::ContextTemplate, "Default", &map(json!({"trim_spaces": true, "normalize_whitespace": true})))
        .unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("  Be\n\n\n\nbrief.  "));
    set_character(&mut chat, &config, "example_messages", &json!(["  Narration.\n\n\n\nEnd.  "]));
    let candidates = candidates(&chat, &config);
    assert_eq!(candidates[0].content, "Be\n\nbrief.");
    assert_eq!(examples(&candidates)[0].content, "Narration.\n\nEnd.");
}

#[test]
fn token_weight_prices_each_byte_by_its_class() {
    let weight = measure_token_weight("a1! é€😀");
    let estimate = estimate_token_weight(weight);
    assert_eq!(estimate.value, Some(5));
    assert_eq!(estimate.method, Method::ByteClasses);
    assert_eq!(measure_token_weight("aaaa") + measure_token_weight("aaaa"), measure_token_weight("aaaaaaaa"));
    assert_eq!(estimate_token_weight(measure_token_weight("aaaa")).value, Some(1));
    assert_eq!(estimate_token_weight(measure_token_weight("")).value, Some(0));
    let negative = measure_token_weight("a") - measure_token_weight("aaaaa");
    assert_eq!(estimate_token_weight(negative).value, Some(-1));
}

fn measure_drift(snapshot: &Snapshot) -> (i64, i64) {
    let rendered =
        snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type).unwrap();
    let estimate = build_prompt_estimate(snapshot);
    let drift = (estimate.total - estimate_token_weight(measure_token_weight(&rendered)).value.unwrap()).abs();
    let nodes = (snapshot.plan.selected.len() + estimate.overhead.len()) as i64;
    (drift, nodes)
}

fn reconcile(chat: &Chat, config: &Config, request_type: RequestType) -> (Snapshot, i64, i64) {
    let estimator = estimator(&NoCounts);
    let mut snapshot = snapshot(chat, config, request_type);
    estimate_every_item(&estimator, &mut snapshot);
    let (drift, nodes) = measure_drift(&snapshot);
    (snapshot, drift, nodes)
}

fn check_drift(chat: &Chat, config: &Config, label: &str) {
    let (_, drift, nodes) = reconcile(chat, config, RequestType::Completion);
    assert!(drift <= nodes, "{label}: drift {drift} over {nodes} entries");
}

fn standard(chat: &mut Chat, _: &Config) {
    populate_standard_transcript(chat);
}

fn greeting_first(chat: &mut Chat, _: &Config) {
    populate_greeting_first_transcript(chat);
}

fn empty(_: &mut Chat, _: &Config) {}

fn injected(chat: &mut Chat, config: &Config) {
    set_character(chat, config, "personality", &json!("Warm, wry, unhurried."));
    set_character(chat, config, "scenario", &json!("A rain-soaked border town at dusk."));
    let examples = json!(["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]);
    set_character(chat, config, "example_messages", &examples);
    populate_standard_transcript(chat);
}

#[test]
fn the_estimate_stays_within_a_token_per_entry_of_the_rendered_prompt_under_each_template_option() {
    type Case<'a> = (&'a str, Value, Value, &'a str, fn(&mut Chat, &Config));
    let baseline = || json!([{"section": "system_prompt"}]);
    let filler = || json!({"user_filler_message": "Continue the story."});
    let injections = json!([
        {"section": "scenario", "prefix": "Scenario: "},
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}:\n"},
        {"section": "character", "prefix": "About {{char}}:\n"}
    ]);
    let disabled = json!([
        {"section": "system_prompt", "enabled": false},
        {"section": "persona", "prefix": "Persona: ", "enabled": false},
        {"section": "character"}
    ]);
    let cases: [Case; 11] = [
        ("the baseline", baseline(), json!({}), SYSTEM_PROMPT, standard),
        ("wrapped sequences", baseline(), json!({"wrap_sequences_with_newlines": true}), SYSTEM_PROMPT, standard),
        ("names always included", baseline(), json!({"include_names": "always"}), SYSTEM_PROMPT, standard),
        ("a triggered filler message", baseline(), filler(), SYSTEM_PROMPT, greeting_first),
        ("an untriggered filler message", baseline(), filler(), SYSTEM_PROMPT, standard),
        ("a filler message in an empty chat", baseline(), filler(), SYSTEM_PROMPT, empty),
        ("injection rows", injections, json!({}), SYSTEM_PROMPT, injected),
        ("disabled rows", disabled, json!({}), SYSTEM_PROMPT, standard),
        ("an empty system prompt", baseline(), json!({}), "", standard),
        (
            "a turn-end prefix",
            baseline(),
            json!({"turn_end_assistant_prefix": "Assistant (final):\n"}),
            SYSTEM_PROMPT,
            standard,
        ),
        ("a system in the user format", baseline(), json!({"system_uses_user_format": true}), SYSTEM_PROMPT, standard),
    ];
    for (label, rows, instruct, system_prompt, populate) in cases {
        let mut config = config(&rows);
        stage_instruct(&mut config, instruct);
        let mut chat = chat(&mut config, koboldcpp::KEY, Some(system_prompt));
        populate(&mut chat, &config);
        check_drift(&chat, &config, label);
    }
}

#[test]
fn an_inserted_item_is_priced_as_a_message_of_its_role() {
    let (config, chat) = standard_chat();
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let inserted = |content| placed(Role::System, Placement::Depth(1), content);
    snapshot.plan.candidates.splice(1..1, [inserted("Assistant hears rain."), inserted("Night comes.")]);
    snapshot.plan.selected = (0..snapshot.plan.candidates.len()).collect();
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let message = estimate_token_weight(measure_token_weight("System:\nAssistant hears rain.\n\n"));
    assert_eq!(snapshot.plan.candidates[1].estimate, message);
    let (drift, nodes) = measure_drift(&snapshot);
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
}

fn standard_chat() -> (Config, Chat) {
    let mut config = baseline_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&mut chat);
    (config, chat)
}

fn baseline_config() -> Config {
    config(&json!([{"section": "system_prompt"}]))
}

#[test]
fn continuing_drops_the_generation_prefix() {
    let (config, chat) = standard_chat();
    let (snapshot, drift, nodes) = reconcile(&chat, &config, RequestType::CompletionContinue);
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
    let overhead: Vec<Overhead> = estimate_overhead(&snapshot).iter().map(|&(name, _)| name).collect();
    assert_eq!(overhead, [Overhead::StoryString, Overhead::FillerMessage]);
}

#[test]
fn a_row_item_is_priced_as_its_row_renders_it_and_costs_nothing_without_a_row() {
    let mut config = config(&json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}: "}
    ]));
    let chat = chat(&mut config, koboldcpp::KEY, Some("Be brief."));
    let snapshot = estimated(&chat, &config, &NoCounts);
    let candidates = &snapshot.plan.candidates;
    let weight = |text| estimate_token_weight(measure_token_weight(text));
    assert_eq!(candidates[0].estimate, weight("Be brief.\n"));
    assert_eq!(candidates[1].estimate, weight("About User: A curious human."));
    let mut config = chats::config(&json!([{"section": "persona"}]));
    let chat = chats::chat(&mut config, koboldcpp::KEY, Some("Be brief."));
    let system = &estimated(&chat, &config, &NoCounts).plan.candidates[0];
    assert_eq!(system.kind, CandidateKind::SystemPrompt);
    assert_eq!(system.estimate, Estimate::measured(0, Method::ByteClasses));
}

#[test]
fn the_provider_count_is_the_first_rung() {
    let (config, chat) = standard_chat();
    let snapshot = estimated(&chat, &config, &StubCounts { item: Some(7), prompt: None });
    assert!(snapshot.plan.candidates.iter().all(|item| item.estimate == Estimate::measured(7, Method::TokenCount)));
}

#[derive(Default)]
struct StoringCounts(RefCell<Vec<(String, i64)>>);

impl ProviderCounts for StoringCounts {
    fn store_count(&self, item: &Candidate, count: i64) {
        self.0.borrow_mut().push((item.content.clone(), count));
    }
}

fn message(chat: &mut Chat, index: usize) -> &mut chat::Message {
    &mut Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[index]).alternates[0]
}

fn byte_class_count(text: &str) -> i64 {
    estimate_token_weight(measure_token_weight(text)).value.unwrap()
}

#[test]
fn a_single_user_item_is_priced_with_its_speaker_label_and_stores_its_content_s_byte_class_count() {
    let mut config = config(&json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "single_user"}));
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    let counts = StoringCounts::default();
    let snapshot = estimated(&chat, &config, &counts);
    let weight = measure_token_weight;
    assert_eq!(snapshot.plan.candidates[1].estimate, estimate_token_weight(weight("User: ") + weight("Hello there.")));
    assert_eq!(*counts.0.borrow(), [("Hello there.".to_owned(), byte_class_count("Hello there."))]);
}

#[test]
fn an_estimate_is_stored_only_on_a_message_without_a_current_figure_of_its_own() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    let turns = [('u', "Counted."), ('a', "Answered."), ('u', "Edited."), ('a', "Unreported."), ('a', "Reworded.")];
    for (role, content) in turns.into_iter().chain([('u', "Fresh.")]) {
        if role == 'u' {
            add_user_turn(&mut chat, content)
        } else {
            add_model_turn(&mut chat, content)
        };
    }
    message(&mut chat, 0).stamp_content_tokens(5, chat::hash("Counted."));
    let answered = message(&mut chat, 1);
    answered.reply_mut().completion_tokens = 9;
    answered.content_hash = Some(chat::hash("Answered."));
    message(&mut chat, 2).stamp_content_tokens(3, chat::hash("Before the edit."));
    let reworded = message(&mut chat, 4);
    reworded.reply_mut().completion_tokens = 7;
    reworded.content_hash = Some(chat::hash("Before the rewording."));
    let counts = StoringCounts::default();
    estimated(&chat, &config, &counts);
    let stored =
        ["Edited.", "Unreported.", "Reworded.", "Fresh."].map(|text| (text.to_owned(), byte_class_count(text)));
    assert_eq!(*counts.0.borrow(), stored);
}

#[test]
fn chat_completions_overhead_is_a_fixed_envelope_per_message() {
    let mut config = config(&json!([{"section": "system_prompt"}, {"section": "persona"}]));
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    add_user_turn(&mut chat, "Anyone?");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    estimate_every_item(&estimator(&NoCounts), &mut snapshot);
    let estimate = build_prompt_estimate(&snapshot);
    assert_eq!(estimate.overhead, [(Overhead::MessageEnvelope, Estimate::measured(12, Method::FixedOverhead))]);
}

#[test]
fn a_measured_count_keeps_the_estimated_envelope_and_shares_the_rest_among_the_byte_class_items() {
    let (config, chat) = standard_chat();
    let totals = |snapshot: &Snapshot| -> Vec<i64> {
        let (items, total) = share_prompt_total(snapshot, &build_prompt_estimate(snapshot));
        build_prompt_overview(&items, total).categories.iter().map(|category| category.total).collect()
    };
    let mut snapshot = estimated(&chat, &config, &NoCounts);
    let estimate = build_prompt_estimate(&snapshot);
    let scaffolding: i64 = estimate.overhead.iter().map(|(_, overhead)| overhead.value.unwrap()).sum();
    let (before, items) = (totals(&snapshot), estimate.total - scaffolding);
    for (count, why) in [(scaffolding + 2 * items, "running low"), (scaffolding + items / 2, "running high")] {
        snapshot.measured_count = Some(Estimate::measured(count, Method::TokenCount));
        let shared = totals(&snapshot);
        assert_eq!((shared[0], shared.iter().sum::<i64>()), (scaffolding, count), "estimates {why}");
        assert!(shared.iter().all(|&total| total >= 0), "estimates {why}: {shared:?}");
    }
    snapshot.measured_count = Some(Estimate::measured(scaffolding + 2 * items, Method::TokenCount));
    let doubled: Vec<i64> = before[1..].iter().map(|total| 2 * total).collect();
    assert_eq!(totals(&snapshot)[1..], doubled, "each category in proportion to its estimate");
    let mut counted = estimated(&chat, &config, &StubCounts { item: Some(7), prompt: None });
    counted.measured_count = Some(Estimate::measured(1234, Method::TokenCount));
    let (exact, sent) = (totals(&counted), 7 * counted.plan.candidates.len() as i64);
    let split = (exact[0], exact[1..].iter().sum::<i64>());
    assert_eq!(split, (1234 - sent, sent), "backend counts keep theirs and the envelope takes the gap");
}

#[test]
fn the_overview_s_categories_sum_to_the_estimate_and_the_injections_to_their_kinds() {
    let (config, mut chat) = examples_chat(&json!(["{{user}}: An example?"]));
    add_user_turn(&mut chat, "Hello.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    estimate_every_item(&estimator(&NoCounts), &mut snapshot);
    let estimate = build_prompt_estimate(&snapshot);
    let overview = build_prompt_overview(&snapshot.plan.selected_items(), estimate.total);
    let injections = &overview.categories[2];
    let children: i64 = injections.children.iter().map(|c| c.total).sum();
    assert_eq!(injections.total, children);
    assert_eq!(overview.total, estimate.total);
    let sum: i64 = overview.categories.iter().map(|c| c.total).sum();
    assert_eq!(sum, estimate.total);
    let scaffolding: i64 = estimate.overhead.iter().map(|(_, overhead)| overhead.value.unwrap()).sum();
    assert_eq!(overview.categories[0].total, scaffolding);
}

fn set_context_size(chat: &mut Chat, config: &Config, size: i64) {
    chat.set_setting(config, Kind::Connection, "context_size", &json!(size)).unwrap();
}

fn set_max_tokens(chat: &mut Chat, config: &Config, kind: Kind, tokens: i64) {
    chat.set_setting(config, kind, "max_tokens", &json!(tokens)).unwrap();
}

fn set_budget(chat: &mut Chat, config: &Config, context_size: i64, kind: Kind, max_tokens: i64) {
    set_context_size(chat, config, context_size);
    set_max_tokens(chat, config, kind, max_tokens);
}

fn capture_budget(chat: &Chat, config: &Config) -> Option<Budget> {
    let inputs = Inputs::freeze(chat, config).unwrap();
    freeze_context_budget(chat, config, &inputs).unwrap()
}

fn measure_budget(budget: Option<Budget>) -> Option<(i64, i64, i64, i64)> {
    budget.map(|budget| (budget.context_size, budget.generation_reserve, budget.margin, budget.effective))
}

fn greeting_chat() -> (Config, Chat) {
    let mut config = baseline_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Hello there.");
    (config, chat)
}

#[test]
fn the_margin_is_zero_on_the_exact_path() {
    let (config, mut chat) = greeting_chat();
    assert_eq!(capture_budget(&chat, &config), None);
    set_context_size(&mut chat, &config, 4096);
    assert_eq!(measure_budget(capture_budget(&chat, &config)), Some((4096, 1024, 0, 3072)));
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    assert_eq!(measure_budget(capture_budget(&chat, &config)), Some((4096, 256, 0, 3840)));
}

#[test]
fn the_margin_is_fixed_on_the_estimate_path() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "What is the tallest mountain?");
    set_budget(&mut chat, &config, 32768, Kind::ChatCompletions, 2048);
    assert_eq!(openrouter::KEY.adapter().estimator_margin(Protocol::ChatCompletions), ESTIMATOR_MARGIN);
    assert_eq!(measure_budget(capture_budget(&chat, &config)), Some((32768, 2048, 500, 32768 - 2048 - 500)));
}

#[test]
fn a_real_count_is_held_against_the_window_less_the_reserve_and_an_estimate_against_the_effective_budget() {
    let (config, chat) = greeting_chat();
    let budget = Some(Budget::new(4096, 256, 500));
    let mut snapshot = Snapshot { budget, ..snapshot(&chat, &config, RequestType::Completion) };
    let estimate = PromptEstimate { total: 3500, overhead: Vec::new() };
    let figures =
        |snapshot: &Snapshot| build_prompt_budget(snapshot, &estimate).map(|budget| (budget.remaining, budget.over));
    assert_eq!(figures(&snapshot), Some((-160, true)), "an estimate within the margin is over");
    snapshot.measured_count = Some(Estimate::measured(3500, Method::TokenCount));
    assert_eq!(figures(&snapshot), Some((340, false)), "a real count within the margin fits");
    snapshot.measured_count = Some(Estimate::measured(3900, Method::TokenCount));
    assert_eq!(figures(&snapshot), Some((-60, true)), "a real count past the window less the reserve is over");
}

#[test]
fn an_impossible_window_is_reported_as_negative() {
    let (config, mut chat) = greeting_chat();
    set_budget(&mut chat, &config, 100, Kind::TextCompletions, 256);
    assert_eq!(measure_budget(capture_budget(&chat, &config)), Some((100, 256, 0, -156)));
    let snapshot = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, None).unwrap();
    let estimate = build_prompt_estimate(&snapshot);
    let budget = build_prompt_budget(&snapshot, &estimate).unwrap();
    assert!(budget.over);
    assert_eq!(budget.budget.effective, -156);
    assert!(budget.remaining < 0);
    assert_eq!(budget.used, share_prompt_total(&snapshot, &estimate).1);
}

#[test]
fn a_measured_count_is_what_the_prompt_uses() {
    let (config, mut chat) = greeting_chat();
    let counts = prompt_count(1234);
    let unbudgeted = plan_snapshot(&chat, &config, &counts, RequestType::Completion, None).unwrap();
    let estimate = build_prompt_estimate(&unbudgeted);
    assert_eq!(build_prompt_budget(&unbudgeted, &estimate), None);
    set_budget(&mut chat, &config, 4096, Kind::TextCompletions, 256);
    let snapshot = plan_snapshot(&chat, &config, &counts, RequestType::Completion, None).unwrap();
    let budget = build_prompt_budget(&snapshot, &estimate).unwrap();
    assert_eq!((budget.used, budget.remaining, budget.over), (1234, 2606, false));
}

struct ReportedSize(Option<i64>);

impl ProviderCounts for ReportedSize {
    fn max_context_size(&self) -> Option<i64> {
        self.0
    }
}

#[test]
fn a_missing_context_size_is_fetched_from_the_provider() {
    let (config, mut chat) = greeting_chat();
    let size = |chat: &Chat| effective_context_size(chat, &config).unwrap();
    let error = ensure_chat_context_size(&mut chat, &config, &ReportedSize(None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The provider's context window is unknown and could not be retrieved. Test the \
         connection or set a context size."
    );
    assert!(ensure_chat_context_size(&mut chat, &config, &ReportedSize(Some(0))).is_err());
    assert_eq!(size(&chat), None);
    ensure_chat_context_size(&mut chat, &config, &ReportedSize(Some(8192))).unwrap();
    assert_eq!(size(&chat), Some(8192));
    ensure_chat_context_size(&mut chat, &config, &ReportedSize(Some(4096))).unwrap();
    assert_eq!(size(&chat), Some(8192));
}

#[test]
fn a_set_context_size_refetches_only_on_auto_update() {
    let (config, mut chat) = greeting_chat();
    set_context_size(&mut chat, &config, 2048);
    let reported = ReportedSize(Some(8192));
    assert_eq!(fetch_chat_connection_context_size(&chat, &config, &reported), None);
    update_chat_connection_context_size(&mut chat, &config, &reported).unwrap();
    assert_eq!(effective_context_size(&chat, &config).unwrap(), Some(2048));
    chat.set_setting(&config, Kind::Connection, "context_size_auto_update", &json!(true)).unwrap();
    update_chat_connection_context_size(&mut chat, &config, &reported).unwrap();
    assert_eq!(effective_context_size(&chat, &config).unwrap(), Some(8192));
}

fn plan_snapshot(
    chat: &Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
    request_type: RequestType,
    replan: Option<Replan>,
) -> ashyo::chat::Result<Snapshot> {
    estimator(provider).freeze_prompt_snapshot((chat, None, None), config, (request_type, None), replan, None)
}

fn plan(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> Snapshot {
    plan_snapshot(chat, config, provider, RequestType::Completion, None).unwrap()
}

fn plan_failure_message(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> String {
    match plan_snapshot(chat, config, provider, RequestType::Completion, None) {
        Ok(_) => "<no error>".to_owned(),
        Err(error) => error.to_string(),
    }
}

fn prompt_count(count: i64) -> StubCounts {
    StubCounts { item: None, prompt: Some(count) }
}

const LAST_QUESTION: &str = "And what lies beyond the village?";

const DESCRIPTION: &str = "The assistant gives helpful, detailed, and polite answers to the human's questions.";

fn long_chat(mut config: Config, pairs: usize, context_size: Option<i64>) -> (Config, Chat) {
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, pairs);
    if let Some(size) = context_size {
        set_context_size(&mut chat, &config, size);
    }
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    (config, chat)
}

fn selected_contents(snapshot: &Snapshot) -> Vec<String> {
    snapshot.plan.selected_items().into_iter().map(|item| item.content).collect()
}

fn selected_kinds(snapshot: &Snapshot) -> Vec<CandidateKind> {
    snapshot.plan.selected_items().into_iter().map(|item| item.kind).collect()
}

fn snapshot_count(snapshot: &Snapshot) -> Option<i64> {
    snapshot.measured_count.and_then(|count| count.value)
}

fn estimate_total(chat: &Chat, config: &Config) -> i64 {
    build_prompt_estimate(&plan(chat, config, &NoCounts)).total
}

fn row_item_estimates_current(snapshot: &Snapshot) -> bool {
    let selected = snapshot.plan.selected_items();
    (0..selected.len()).filter(|&index| selected[index].is_context_row()).all(|index| {
        let weight = measure_context_row_item_weight(&snapshot.inputs, &selected, index);
        selected[index].estimate.value == estimate_token_weight(weight).value
    })
}

#[test]
fn an_absent_budget_plans_nothing() {
    let (config, chat) = long_chat(baseline_config(), 6, None);
    let snapshot = plan(&chat, &config, &prompt_count(1234));
    assert_eq!(snapshot.budget, None);
    assert_eq!(selected_kinds(&snapshot).len(), 14);
    assert!(snapshot.plan.rejected.is_empty());
    assert_eq!(snapshot_count(&snapshot), Some(1234));
    assert_eq!(snapshot.preflight_passes, 0);
}

#[test]
fn eviction_pins_the_system_prompt_and_the_last_user_message() {
    let (mut config, mut chat) = long_chat(baseline_config(), 6, Some(1030));
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(selected_kinds(&snapshot), [CandidateKind::SystemPrompt, CandidateKind::ChatMessage]);
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION]);
    add_system_turn(&mut chat, "Night falls.");
    let contents = selected_contents(&plan(&chat, &config, &NoCounts));
    assert_eq!(contents, [SYSTEM_PROMPT, LAST_QUESTION], "a system message is evicted, even the newest");
    stage_context(&mut config, json!({"normalize_whitespace": true, "trim_spaces": true}));
    let planned = (&chat, None, Some("Describe {{char}}'s night.\n\n\n\nBriefly.  "));
    let snapshot =
        estimator(&NoCounts).freeze_prompt_snapshot(planned, &config, (RequestType::Sysgen, None), None, None).unwrap();
    let sysgen = "Describe Assistant's night.\n\nBriefly.";
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION, sysgen], "the /sysgen prompt, last");
}

#[test]
fn an_evicted_run_totals_each_message_s_saved_count_or_else_its_server_s_completion_count() {
    let (config, mut chat) = long_chat(baseline_config(), 6, Some(1030));
    message(&mut chat, 0).stamp_content_tokens(5, chat::hash("Question 1 about the road past the old mill."));
    message(&mut chat, 1).reply_mut().completion_tokens = 9;
    let both = message(&mut chat, 3);
    both.stamp_content_tokens(4, chat::hash("Answer 2: it climbs toward the quiet village."));
    both.reply_mut().completion_tokens = 20;
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(snapshot.plan.rejected, [budget_run(12, 5 + 9 + 4, EvictionStrategy::OldestFirst)]);
}

#[test]
fn eviction_pins_the_continued_message() {
    let (config, mut chat) = long_chat(baseline_config(), 6, Some(1030));
    add_model_turn(&mut chat, "The road runs on beyond the village.");
    let snapshot = plan_snapshot(&chat, &config, &NoCounts, RequestType::CompletionContinue, None).unwrap();
    assert_eq!(
        selected_kinds(&snapshot),
        [CandidateKind::SystemPrompt, CandidateKind::ChatMessage, CandidateKind::ChatMessage]
    );
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION, "The road runs on beyond the village."]);
}

#[test]
fn the_floor_refuses_when_the_pinned_set_cannot_fit_but_not_on_the_estimate_path() {
    let (config, chat) = long_chat(baseline_config(), 6, Some(1100));
    assert_eq!(plan_failure_message(&chat, &config, &NoCounts), "<no error>");
    let message = plan_failure_message(&chat, &config, &prompt_count(900));
    assert_eq!(
        message,
        "The prompt does not fit the context budget: 900 tokens against the 76 that fit. The \
         system prompt and the last user message are never evicted, so raise the context size, \
         lower the generation reserve, or shorten them."
    );
}

#[test]
fn an_overflow_retry_evicts_one_margin_deeper_keeping_the_refused_prompts_lore_rolls() {
    let rain = json!([{"constant": true, "probability": 30, "content": "Rain falls."}]);
    let mut config = lore_config("lore_early", &rain);
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 6);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 1024);
    let total = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, total + 1024 + 500 + 250);
    let mut normal = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, None).unwrap();
    roll_rain(&mut normal, 7);
    let retry =
        plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, Some(Replan::Overflowed(&normal))).unwrap();
    assert!(normal.plan.rejected.is_empty());
    assert!(!retry.plan.rejected.is_empty());
    assert_eq!(rain_trigger(&retry), "Constant, rolled 7 of 30%", "the refused prompt's roll");
}

fn character_config() -> Config {
    config(&json!([{"section": "system_prompt"}, {"section": "character"}]))
}

#[test]
fn example_messages_drop_before_messages() {
    let (config, mut chat) = long_chat(character_config(), 4, None);
    let block = "User: Any rooms left?\nAssistant: One, upstairs, with a window over the pass. It \
                 creaks in the wind, but the stove is good and the blankets are thick. Take it before \
                 the caravan arrives and the common room fills with wet coats and louder voices.";
    set_character(&mut chat, &config, "example_messages", &json!([block]));
    let total = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, total + 1024 - 20);
    let snapshot = plan(&chat, &config, &NoCounts);
    let kinds = selected_kinds(&snapshot);
    assert!(!kinds.contains(&CandidateKind::CharacterExampleMessages));
    assert!(kinds.contains(&CandidateKind::CharacterDescription));
    let messages = kinds.iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count();
    assert_eq!(messages, 9);
    let [run] = snapshot.plan.rejected.as_slice() else {
        panic!("one run expected: {:?}", snapshot.plan.rejected);
    };
    assert_eq!((run.count, run.strategy), (2, EvictionStrategy::Priority));
    assert!(row_item_estimates_current(&snapshot));
}

fn budget_run(count: usize, estimate_sum: i64, strategy: EvictionStrategy) -> EvictionRun {
    EvictionRun { kind: RejectionKind::EvictedRange, count, estimate_sum, strategy, entries: Vec::new() }
}

#[test]
fn a_long_chat_keeps_the_newest_that_fit_and_records_each_run() {
    let (config, mut chat) = long_chat(character_config(), 5_000, Some(2048));
    set_character(&mut chat, &config, "example_messages", &json!(["User: Any rooms left?\nAssistant: One, upstairs."]));
    for index in 1..=100 {
        add_model_turn(&mut chat, &format!("Aside {index}: the mill wheel turns."));
    }
    let snapshot = plan(&chat, &config, &DenseCounts(3));
    let asides = (37..=100).map(|index| format!("Aside {index}: the mill wheel turns."));
    let kept = [SYSTEM_PROMPT, DESCRIPTION, LAST_QUESTION].map(str::to_owned).into_iter().chain(asides);
    assert_eq!(selected_contents(&snapshot), kept.collect::<Vec<_>>());
    let rejected = [
        budget_run(2, 16, EvictionStrategy::Priority),
        budget_run(10_000, 0, EvictionStrategy::OldestFirst),
        budget_run(36, 0, EvictionStrategy::OldestFirst),
    ];
    assert_eq!(snapshot.plan.rejected, rejected);
    assert_eq!((snapshot.preflight_passes, snapshot_count(&snapshot)), (2, Some(1011)));
    assert!(row_item_estimates_current(&snapshot));
}

fn lore_config(section: &str, entries: &Value) -> Config {
    let mut config = config(&json!([{"section": "system_prompt"}, {"section": section}]));
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    config
}

fn shrinking_plans(mut chat: Chat, config: &Config) -> impl Iterator<Item = (i64, Snapshot)> {
    let total = estimate_total(&chat, config);
    (1024..=total + 1024).rev().map(move |size| {
        set_context_size(&mut chat, config, size);
        (size, plan(&chat, config, &NoCounts))
    })
}

#[test]
fn lore_outlives_the_chat_history_and_drops_lowest_priority_first() {
    let entry = |comment: &str, priority: Value| {
        let content = format!("{comment} remembers the old mill and the long road beyond the village.");
        json!({"comment": comment, "constant": true, "priority": priority, "ignore_budget": true, "content": content})
    };
    let mut matched = entry("Tied", Value::Null);
    matched["constant"] = json!(false);
    matched["keys"] = json!(["quiet village"]);
    let entries = json!([entry("Highest", json!(5)), matched, entry("Tied too", json!(0)), entry("Lowest", json!(-1))]);
    let (config, chat) = long_chat(lore_config("lore_early", &entries), 4, None);
    let order = ["Lowest", "Tied too", "Tied", "Highest"].map(|label| format!("Lore (early) · {label}"));
    let (mut history_evicted_alone, mut history_drained, mut most_dropped) = (false, false, 0);
    for (size, snapshot) in shrinking_plans(chat, &config) {
        let kinds = selected_kinds(&snapshot);
        let messages = kinds.iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count();
        let Some(run) = snapshot.plan.rejected.iter().find(|run| run.kind == RejectionKind::EvictedLore) else {
            assert!(most_dropped == 0, "no entry comes back as the budget shrinks, at {size}");
            history_evicted_alone |= messages < 9;
            history_drained |= messages == 1;
            assert_eq!(kinds.iter().filter(|kind| kind.is_lore()).count(), 4, "eviction leaves the window, at {size}");
            continue;
        };
        assert!(history_drained, "every message but the pinned one goes before the first entry, at {size}");
        let headers: Vec<&str> = run.entries.iter().map(|entry| entry.header.as_str()).collect();
        assert_eq!(headers, order[..headers.len()], "a prefix of the drop order at {size}");
        assert_eq!((run.count, run.strategy), (headers.len(), EvictionStrategy::Priority));
        assert_eq!(run.estimate_sum, run.entries.iter().map(|entry| entry.estimate).sum::<i64>());
        most_dropped = most_dropped.max(headers.len());
    }
    assert!(history_evicted_alone, "the oldest messages go while every entry stays");
    assert_eq!(most_dropped, 4, "constant entries drop like the rest");
}

#[test]
fn lore_beside_the_examples_drops_with_them_before_the_history_and_lore_at_depth_after_it() {
    let content = "User: Any news from the pass?\nAssistant: The caravan turned back at the ridge before the snow.";
    let deep = "Snow has closed the pass above the quiet village since the last full moon.";
    let entries = json!([
        {"comment": "Beside", "constant": true, "position": "after_examples", "ignore_budget": true, "content": content},
        {"comment": "Deep", "constant": true, "position": "at_depth", "ignore_budget": true, "content": deep}
    ]);
    let (config, mut chat) = long_chat(lore_config("character", &entries), 4, None);
    set_character(&mut chat, &config, "example_messages", &json!(["User: Any rooms left?\nAssistant: One, upstairs."]));
    let (mut examples_gone_alone, mut history_drained, mut deep_gone) = (false, false, false);
    for (size, snapshot) in shrinking_plans(chat, &config) {
        let kinds = selected_kinds(&snapshot);
        let count = |kind: CandidateKind| kinds.iter().filter(|&&found| found == kind).count();
        let (messages, beside) = (count(CandidateKind::ChatMessage), count(CandidateKind::LoreAfterExamples));
        if messages < 9 {
            assert_eq!(beside + count(CandidateKind::CharacterExampleMessages), 0, "examples first, at {size}");
        }
        examples_gone_alone |= beside < 2 && messages == 9;
        history_drained |= messages == 1;
        if count(CandidateKind::LoreAtDepth) == 0 {
            assert!(history_drained, "every message but the pinned one goes before lore at depth, at {size}");
            deep_gone = true;
        }
    }
    assert!(examples_gone_alone && deep_gone);
}

#[test]
fn lore_ties_drop_in_reverse_merge_order() {
    let mut config = config(&json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    let entry = |comment: &str, order: i64| {
        let content = format!("{comment} remembers the old mill and the long road beyond the village.");
        json!({"comment": comment, "constant": true, "insertion_order": order, "ignore_budget": true, "content": content})
    };
    for (book, entries) in [
        ("Persona's", json!([entry("Persona", 100)])),
        ("First", json!([entry("Low", 100)])),
        ("Second", json!([entry("High", 200)])),
        ("Chat's", json!([entry("Chat", 300), entry("Last", 50)])),
    ] {
        config.create_item(Kind::LoreBook, None, book, &map(json!({"entries": entries}))).unwrap();
    }
    config.update_item(Kind::Persona, "User", &map(json!({"lore_books": ["Persona's"]}))).unwrap();
    let character = json!({"lore_books": ["First", "Second"]});
    config.update_item(Kind::Character, "Assistant", &map(character)).unwrap();
    let (mut config, mut chat) = long_chat(config, 4, None);
    let books = Some(vec!["Chat's".to_owned()]);
    chat.update_settings(&mut config, &settings_patch!(lore_books: books)).unwrap();
    let order = ["Last", "Chat", "Low", "High", "Persona"].map(|label| format!("Lore (early) · {label}"));
    let mut most_dropped = 0;
    for (size, snapshot) in shrinking_plans(chat, &config) {
        let Some(run) = snapshot.plan.rejected.iter().find(|run| run.kind == RejectionKind::EvictedLore) else {
            continue;
        };
        let headers: Vec<&str> = run.entries.iter().map(|entry| entry.header.as_str()).collect();
        assert_eq!(headers, order[..headers.len()], "a prefix of the reverse merge order at {size}");
        most_dropped = most_dropped.max(headers.len());
    }
    assert_eq!(most_dropped, 5, "the persona's books come first, then the character's, then the chat's");
}

#[test]
fn an_entry_too_large_for_the_budget_drops_and_leaves_its_room_to_the_history() {
    let huge = "The old mill turns its wheel through every season of the long valley year. ".repeat(40);
    let entries = json!([
        {"comment": "Huge", "constant": true, "enabled": false, "ignore_budget": true, "content": huge},
        {"comment": "Small", "constant": true, "priority": 1, "ignore_budget": true, "content": "The mill burned."}
    ]);
    let (mut config, mut chat) = long_chat(lore_config("lore_early", &entries), 4, None);
    let fitting = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, fitting + 1024);
    config.update_lore_entry("World", 0, &map(json!({"enabled": true}))).unwrap();
    let snapshot = plan(&chat, &config, &NoCounts);
    let kinds = selected_kinds(&snapshot);
    assert_eq!(kinds.iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count(), 9, "every message kept");
    assert_eq!(kinds.iter().filter(|kind| kind.is_lore()).count(), 1, "the small entry kept");
    let [run] = snapshot.plan.rejected.as_slice() else {
        panic!("one run expected: {:?}", snapshot.plan.rejected);
    };
    assert_eq!(run.entries.iter().map(|entry| entry.header.as_str()).collect::<Vec<_>>(), ["Lore (early) · Huge"]);
}

#[derive(Default)]
struct LongChatCounts {
    items: Cell<usize>,
    widest: Cell<usize>,
    stored: RefCell<HashSet<(String, i64)>>,
}

impl LongChatCounts {
    fn envelope(inputs: &Inputs, item: &Candidate) -> Option<i64> {
        let (prefix, suffix) = inputs.instruct.as_ref()?.render_message_parts(inputs, item);
        Some((prefix.len() + suffix.len()).div_ceil(4) as i64)
    }
}

impl ProviderCounts for LongChatCounts {
    fn count_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.items.set(self.items.get() + 1);
        let message = items[index].source_message.as_ref()?;
        let tokens = match (message.content_tokens, message.content_hash) {
            (Some(tokens), Some(hash)) if hash == chat::hash(&message.content) => i64::from(tokens),
            _ => message.content.len() as i64 / 5,
        };
        Some(Self::envelope(inputs, &items[index]).unwrap_or(0) + tokens)
    }

    fn count_envelope(&self, inputs: &Inputs, item: &Candidate) -> Option<i64> {
        Self::envelope(inputs, item)
    }

    fn store_count(&self, item: &Candidate, count: i64) {
        self.stored.borrow_mut().insert((item.source_id.clone().unwrap(), count));
    }

    fn count_prompt(&self, snapshot: &Snapshot) -> Option<i64> {
        self.widest.set(self.widest.get().max(snapshot.plan.selected.len()));
        DenseCounts(3).count_prompt(snapshot)
    }
}

fn stored_sum(chat: &Chat, config: &Config, turns: Range<usize>) -> i64 {
    let snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    let inputs = &snapshot.inputs;
    let messages = snapshot.plan.candidates.iter().filter(|item| item.kind == CandidateKind::ChatMessage);
    (messages.skip(turns.start).take(turns.len()))
        .filter_map(|item| {
            Some(i64::from(item.source_message.as_ref()?.content_tokens?) + LongChatCounts::envelope(inputs, item)?)
        })
        .sum()
}

#[test]
fn planning_a_long_chat_prices_and_renders_only_what_it_may_send_on_either_protocol() {
    let (text_config, mut text) = long_chat(character_config(), 1_000, Some(2048));
    for turn in Arc::make_mut(&mut text.turns).iter_mut().map(Arc::make_mut) {
        let message = &mut turn.alternates[0];
        let tokens = message.content.len() as u32 / 5;
        message.stamp_content_tokens(tokens, chat::hash(&message.content));
    }
    let stale = Arc::make_mut(&mut Arc::make_mut(&mut text.turns)[5]);
    stale.alternates[0].stamp_content_tokens(3, chat::hash("Stale."));
    let mut config = config(&json!([{"section": "system_prompt"}, {"section": "scenario"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "merge_consecutive"}));
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Before the road.");
    add_user_turn(&mut chat, "Before the mill.");
    populate_long_transcript(&mut chat, 1_000);
    for turn in Arc::make_mut(&mut chat.turns)[..10].iter_mut().map(Arc::make_mut) {
        turn.alternates[0].stamp_content_tokens(7, chat::hash("Priced long ago."));
    }
    set_budget(&mut chat, &config, 4096, Kind::ChatCompletions, 512);
    let stamps = stored_sum(&text, &text_config, 0..1_968);
    let cases = [
        (&text_config, &text, &[SYSTEM_PROMPT, DESCRIPTION][..], 1_968, stamps, (2, Some(681))),
        (&config, &chat, &[SYSTEM_PROMPT], 1_768, 70, (0, None)),
    ];
    for (config, chat, fixed, first_kept, sum, measured) in cases {
        let counts = LongChatCounts::default();
        let snapshot = plan(chat, config, &counts);
        let kept = chat.turns[first_kept..].iter().map(|turn| turn.active().unwrap().content.to_string());
        let contents: Vec<String> = fixed.iter().copied().map(str::to_owned).chain(kept).collect();
        assert_eq!(selected_contents(&snapshot), contents);
        assert_eq!(snapshot.plan.rejected, [budget_run(first_kept, sum, EvictionStrategy::OldestFirst)]);
        assert_eq!((snapshot.preflight_passes, snapshot_count(&snapshot)), measured);
        let (items, widest, sent) = (counts.items.get(), counts.widest.get(), snapshot.plan.selected.len());
        match snapshot.inputs.protocol {
            Protocol::TextCompletions => {
                assert!(items < 1_000, "{items} items counted of 2,003");
                assert!(widest < 1_000, "{widest} items rendered as one prompt of 2,003");
            }
            Protocol::ChatCompletions => {
                assert!(items < 3 * sent, "{items} items counted to send {sent}");
                let stored = counts.stored.borrow();
                let selected = snapshot.plan.selected_items();
                for item in selected.iter().filter(|item| item.kind == CandidateKind::ChatMessage) {
                    let priced = (item.source_id.clone().unwrap(), item.content.len() as i64 / 5);
                    assert!(stored.contains(&priced), "{priced:?} not stored");
                }
            }
        }
    }
}

const FILLER_TEMPLATES: [&str; 4] = ["Llama 2 Chat", "Mistral V1", "Mistral V2/V3", "Mistral V3 Tekken"];

const POST_PROCESSING: [&str; 5] = ["none", "merge_consecutive", "semi_strict", "strict", "single_user"];

const REPLY: &str = "The road climbs past the old mill, where the wheel still turns, and on toward the quiet village.";

fn turns_chat(config: &mut Config, provider: ProviderKey, template: &str, fixed: bool, turns: &[(char, &str)]) -> Chat {
    let mut chat = chat(config, provider, fixed.then_some(SYSTEM_PROMPT));
    let patch = settings_patch!(instruct_template: Patch::Set(template.to_owned()));
    chat.update_settings(config, &patch).unwrap();
    chat.set_setting(config, Kind::Connection, "model", &json!("test/model-1")).unwrap();
    let examples = json!(["User: Any rooms?\nAssistant: One, upstairs.\nUser: Thanks."]);
    set_character(&mut chat, config, "example_messages", &examples);
    if !fixed {
        set_character(&mut chat, config, "description", &json!(""));
    }
    for &(role, content) in turns {
        match role {
            'u' => add_user_turn(&mut chat, content),
            's' => add_system_turn(&mut chat, content),
            _ => add_model_turn(&mut chat, content),
        };
    }
    set_max_tokens(&mut chat, config, Kind::TextCompletions, 512);
    set_max_tokens(&mut chat, config, Kind::ChatCompletions, 512);
    chat
}

fn kept_totals(chat: &Chat, config: &Config) -> (Vec<i64>, i64) {
    let estimator = estimator(&NoCounts);
    let mut snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    estimate_every_item(&estimator, &mut snapshot);
    let candidates = &snapshot.plan.candidates;
    let message = |index: usize| candidates[index].kind == CandidateKind::ChatMessage;
    let pinned = (0..candidates.len()).rfind(|&index| message(index) && candidates[index].role == Role::User);
    let examples =
        (0..candidates.len()).filter(|&index| candidates[index].kind == CandidateKind::CharacterExampleMessages);
    let order: Vec<usize> =
        examples.chain((0..candidates.len()).filter(|&index| message(index) && Some(index) != pinned)).collect();
    let mut kept = vec![true; candidates.len()];
    for &index in &order {
        kept[index] = false;
    }
    let slack = front_slack(&mut snapshot);
    let mut totals = Vec::new();
    for index in [None].into_iter().chain(order.iter().rev().map(Some)) {
        if let Some(&index) = index {
            kept[index] = true;
        }
        snapshot.plan.selected = (0..kept.len()).filter(|&index| kept[index]).collect();
        totals.push(build_prompt_estimate(&snapshot).total);
    }
    (totals, slack)
}

#[test]
fn keeping_more_history_lowers_the_estimate_by_no_more_than_the_front_slack() {
    let turns = [
        ('s', "Night falls over the pass."),
        ('u', "Hi."),
        ('s', "The storm passes."),
        ('a', REPLY),
        ('u', "Ok."),
        ('a', REPLY),
        ('u', "Yes."),
        ('s', "Dawn."),
        ('u', "Go on."),
        ('a', "Then rest."),
        ('u', LAST_QUESTION),
    ];
    let unanswered = [('s', "Night falls over the pass."), ('a', "Then rest."), ('s', "Dawn.")];
    let mut dipped = [false; 2];
    let mut check = |chat: &Chat, config: &Config, label: String, text: bool| {
        let (totals, slack) = kept_totals(chat, config);
        let mut highest = 0;
        for (kept, &total) in totals.iter().enumerate() {
            assert!(total >= highest - slack, "{label}: keeping {kept} costs {total}, over {slack} below {highest}");
            dipped[usize::from(text)] |= total < highest;
            highest = highest.max(total);
        }
    };
    let character = json!({"section": "character"});
    let shapes =
        [(json!([]), false), (json!([character]), false), (json!([{"section": "system_prompt"}, character]), true)];
    for ((rows, fixed), turns) in shapes.iter().flat_map(|shape| [(shape, &turns[..]), (shape, &unanswered[..])]) {
        let label = format!("rows {rows}, {} turns", turns.len());
        for mode in POST_PROCESSING {
            let mut config = config(&rows.clone());
            stage_context(&mut config, json!({"prompt_post_processing": mode}));
            let chat = turns_chat(&mut config, openrouter::KEY, "Raw role labels", *fixed, turns);
            check(&chat, &config, format!("{mode}, {label}"), false);
        }
        for template in ["Raw role labels"].into_iter().chain(FILLER_TEMPLATES) {
            let mut config = config(&rows.clone());
            let chat = turns_chat(&mut config, koboldcpp::KEY, template, *fixed, turns);
            check(&chat, &config, format!("{template}, {label}"), true);
        }
    }
    assert_eq!(dipped, [true, true], "the front merge and the filler both lower the estimate somewhere");
}

fn assert_keeps_the_most_history_that_fits(chat: &mut Chat, config: &Config) {
    set_context_size(chat, config, 4096);
    let (totals, _) = kept_totals(chat, config);
    let budget = plan(chat, config, &NoCounts).budget.unwrap();
    let reserve = budget.context_size - budget.effective;
    for effective in totals.iter().take(40).flat_map(|&total| [total - 1, total]) {
        set_context_size(chat, config, effective + reserve);
        let snapshot = plan(chat, config, &NoCounts);
        let kept = selected_kinds(&snapshot).iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count() - 1;
        let most = totals.iter().rposition(|&total| total <= effective).unwrap_or(0);
        assert_eq!(kept, most, "history kept within {effective}");
    }
}

fn merged(mode: &str) {
    let mut config = config(&json!([]));
    stage_context(&mut config, json!({"prompt_post_processing": mode}));
    let mut turns = [('u', "Hi."), ('s', "Night falls."), ('a', "The fire crackles low.")].repeat(40);
    turns.push(('u', LAST_QUESTION));
    let mut chat = turns_chat(&mut config, openrouter::KEY, "Raw role labels", false, &turns);
    assert_keeps_the_most_history_that_fits(&mut chat, &config);
}

fn filled(template: &str, reply: &str) {
    let mut config = baseline_config();
    let mut turns = [('u', "Ok."), ('a', reply)].repeat(60);
    turns.push(('u', LAST_QUESTION));
    let mut chat = turns_chat(&mut config, koboldcpp::KEY, template, true, &turns);
    assert_keeps_the_most_history_that_fits(&mut chat, &config);
}

scenarios! { the_planner_keeps_exactly_the_most_history_that_fits:
    with_no_post_processing => merged("none");
    merging_consecutive_messages => merged("merge_consecutive");
    under_semi_strict_post_processing => merged("semi_strict");
    under_strict_post_processing => merged("strict");
    under_single_user_post_processing => merged("single_user");
    between_mistral_v1_fillers_and_long_replies => filled("Mistral V1", REPLY);
    between_llama_2_chat_fillers_and_short_replies => filled("Llama 2 Chat", "Go on.");
}
