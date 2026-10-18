use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;

use ashyo::chat::{self, Chat};
use ashyo::config::{Config, Kind, Protocol, ProviderKey};
use ashyo::context::{
    Budget, COLD_START_ESTIMATOR_MARGIN, Calibration, Category, Collector, Estimate, Estimator, Eviction,
    EvictionPolicy, EvictionRun, EvictionStrategy, Item, Method, Numbers, Origin, Overhead, Overview, OverviewKey,
    ParityDeltas, ParityKey, Provenance, ProviderCounts, Ratio, RejectionKind, Replan, RequestType, Snapshot, Trigger,
    Unit, build_prompt_budget, build_prompt_overview, collect_context_item_groups, effective_context_size,
    ensure_chat_context_size, estimate_token_weight, fetch_chat_connection_context_size, freeze_context_budget,
    measure_context_row_item_weight, measure_token_weight, sum_tokenized_context_items,
    update_chat_connection_context_size,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Lore, Placement, Role};
use ashyo::provider::koboldcpp;
use ashyo::provider::openrouter::{self, ModelSlugs};
use ashyo::settings_patch;
use ashyo::tokenizer::find_canonical_vocabulary;
use serde_json::{Value, json};

use crate::chats;
use crate::estimate;
use crate::json;
use crate::scratch;
use crate::staging;
use crate::transcript;

use chats::{chat, config, openrouter_chat, stage_context, stage_instruct};
use estimate::{NoCounts, candidates, estimate_every_item, estimator, full_snapshot, placed};
use json::map;
use scratch::vocabularies;
use staging::{LLAMA, fixture};
use transcript::{
    SYSTEM_PROMPT, add_model_turn, add_system_turn, add_user_turn, populate_greeting_first_transcript,
    populate_long_transcript, populate_standard_transcript, tail_turn_id,
};

fn set_character(chat: &mut Chat, config: &Config, key: &str, value: Value) {
    chat.set_setting(config, Kind::Character, key, &value).unwrap();
}

fn snapshot(chat: &Chat, config: &Config, request_type: RequestType) -> Snapshot {
    full_snapshot(chat, config, request_type, None)
}

struct StubCounts {
    item: Option<i64>,
    prompt: Option<(i64, Method)>,
}

impl ProviderCounts for StubCounts {
    fn count_item(&self, _: &Inputs, _: &[Candidate], _: usize) -> Option<i64> {
        self.item
    }

    fn count_prompt(&self, _: &Snapshot) -> Option<(i64, Method)> {
        self.prompt
    }
}

fn item(kind: CandidateKind) -> Candidate {
    Candidate::new(kind, Role::System, String::new(), 0, Collector::Transcript)
}

fn item_with(kind: CandidateKind, participant: Option<&str>, parent: Option<&str>) -> Candidate {
    Candidate { participant: participant.map(str::to_owned), parent_id: parent.map(str::to_owned), ..item(kind) }
}

fn classify(kind: CandidateKind) -> (Category, Origin, Eviction) {
    let presentation = item(kind).presentation(Numbers::Live(None, None));
    (presentation.category, presentation.origin, presentation.eviction)
}

#[test]
fn each_kind_has_its_category_origin_and_eviction() {
    use Category::*;
    use Eviction::*;
    let template = Origin::ContextTemplate;
    let history = Origin::ChatHistory;
    let cases = [
        (CandidateKind::SystemPrompt, (SystemPrompt, template, Never)),
        (CandidateKind::Persona, (Injections, template, Never)),
        (CandidateKind::CharacterDescription, (Injections, template, Never)),
        (CandidateKind::CharacterPersonality, (Injections, template, Never)),
        (CandidateKind::Scenario, (Injections, template, Never)),
        (CandidateKind::CharacterExampleMessages, (Injections, template, Overflow)),
        (CandidateKind::ChatMessage, (ChatHistory, history, Overflow)),
        (CandidateKind::UserFillerMessage, (Injections, template, Never)),
        (CandidateKind::SysgenPrompt, (Injections, template, Never)),
        (CandidateKind::LoreEarly, (Injections, Origin::LoreBook, Overflow)),
        (CandidateKind::LoreLate, (Injections, Origin::LoreBook, Overflow)),
        (CandidateKind::PostHistoryInstructions, (Injections, template, Never)),
    ];
    for (kind, expected) in cases {
        assert_eq!(classify(kind), expected, "{kind:?}");
        assert_eq!(kind.is_evictable(), expected.2 == Overflow, "{kind:?} evictable as its eviction says");
    }
    assert_eq!(
        item(CandidateKind::UserFillerMessage).presentation(Numbers::Live(None, None)).header,
        "User Filler Message"
    );
    assert_eq!(item(CandidateKind::SysgenPrompt).presentation(Numbers::Live(None, None)).header, "/sysgen prompt");
}

#[test]
fn a_chat_message_header_shows_its_turn_ordinal_and_participant() {
    let mut config = config(json!([{"section": "system_prompt"}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Hello.");
    let turn = tail_turn_id(&chat);
    let item = item_with(CandidateKind::ChatMessage, Some("Alice"), Some(&turn.to_string()));
    assert_eq!(item.presentation(Numbers::Live(Some(&chat), None)).header, "Turn 1 · Alice");
    assert_eq!(item.presentation(Numbers::Live(None, None)).header, "Turn · Alice");
}

#[test]
fn an_example_message_header_shows_its_participant() {
    let named = item_with(CandidateKind::CharacterExampleMessages, Some("User"), None);
    let anonymous = item(CandidateKind::CharacterExampleMessages);
    assert_eq!(named.header(Numbers::Live(None, None)), "Character · Example Messages · User");
    assert_eq!(anonymous.header(Numbers::Live(None, None)), "Character · Example Messages");
}

#[test]
fn a_lore_item_header_shows_its_entry_label() {
    let lore = |label: &str| Lore { entry: 0, label: label.to_owned(), merge_position: 0 };
    let named = Candidate { lore: Some(lore("Dragons")), ..item(CandidateKind::LoreLate) };
    let unlabelled = Candidate { lore: Some(lore("")), ..item(CandidateKind::LoreEarly) };
    assert_eq!(named.header(Numbers::Live(None, None)), "Lore (late) · Dragons");
    assert_eq!(unlabelled.header(Numbers::Live(None, None)), "Lore (early)");
    assert_eq!(Origin::LoreBook.label(), "Lore book");
    let item =
        |candidate: Candidate| Item { presentation: candidate.presentation(Numbers::Live(None, None)), candidate };
    let booked = Candidate { source_id: Some("World".to_owned()), ..named };
    assert_eq!(item(booked).origin(), "Lore book “World”", "the detail line names the book");
    assert_eq!(item(self::item(CandidateKind::SystemPrompt)).origin(), "Context Template");
}

#[test]
fn an_inserted_item_header_names_its_placement() {
    let lore = Some(Lore { entry: 0, label: "Dragons".to_owned(), merge_position: 0 });
    let deep = Candidate { placement: Placement::Depth(4), lore, ..item(CandidateKind::LoreLate) };
    let last = Candidate { placement: Placement::AfterHistory, role: Role::User, ..item(CandidateKind::LoreLate) };
    assert_eq!(deep.header(Numbers::Live(None, None)), "Lore (late) · Depth 4 · System · Dragons");
    assert_eq!(last.header(Numbers::Live(None, None)), "Lore (late) · After history");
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
    let counts: Vec<Option<usize>> = groups.iter().map(|group| group.count).collect();
    assert_eq!(counts, [None, Some(4), Some(2)]);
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
    let mut config = config(json!([{"section": "system_prompt"}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Be kind."));
    add_user_turn(&mut chat, "Hello.");
    set_character(&mut chat, &config, "system_prompt", json!("Card. {{original}}"));
    set_character(&mut chat, &config, "post_history_instructions", json!("Stay {{char}}.{{original}}"));
    let sent = |chat: &Chat, config: &Config| {
        let items = candidates(chat, config).into_iter().filter(|item| item.kind != CandidateKind::ChatMessage);
        let origin = |item: &Candidate| item.presentation(Numbers::Live(None, None)).origin;
        let sent = items.map(|item| (item.kind, item.content.clone(), item.placement, item.role, origin(&item)));
        sent.collect::<Vec<_>>()
    };
    let own = vec![(SystemPrompt, "Be kind.".to_owned(), Top, Role::System, Origin::ContextTemplate)];
    assert_eq!(sent(&chat, &config), own, "the card's texts wait for the character to prefer them");
    set_character(&mut chat, &config, "prefer_system_prompt", json!(true));
    set_character(&mut chat, &config, "prefer_post_history_instructions", json!(true));
    let card = [
        (SystemPrompt, "Card. Be kind.".to_owned(), Top, Role::System, Origin::CharacterCard),
        (PostHistoryInstructions, "Stay Assistant.".to_owned(), AfterHistory, Role::System, Origin::CharacterCard),
    ];
    assert_eq!(sent(&chat, &config), card, "the card's texts in its place and after the history");
    set_character(&mut chat, &config, "system_prompt", json!(" \n"));
    set_character(&mut chat, &config, "post_history_instructions", json!(""));
    assert_eq!(sent(&chat, &config), own, "a blank card text replaces nothing");
}

fn examples_config() -> Config {
    config(json!([{"section": "system_prompt"}, {"section": "character"}]))
}

fn kinds(candidates: &[Candidate]) -> Vec<CandidateKind> {
    candidates.iter().map(|candidate| candidate.kind).collect()
}

fn examples(candidates: &[Candidate]) -> Vec<&Candidate> {
    candidates.iter().filter(|candidate| candidate.kind == CandidateKind::CharacterExampleMessages).collect()
}

#[test]
fn example_blocks_become_role_messages() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    let blocks = json!(["{{user}}: Hi there\nand another line\n{{char}}: Hello back", "{{user}}: Second block?"]);
    set_character(&mut chat, &config, "example_messages", blocks);
    add_user_turn(&mut chat, "Hello.");
    let candidates = candidates(&chat, &config);
    let items = examples(&candidates);
    let roles: Vec<Role> = items.iter().map(|item| item.role).collect();
    assert_eq!(roles, [Role::User, Role::Assistant, Role::User]);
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
    let mut config = examples_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    let blocks = json!(["narration first\n{{user}}: A question"]);
    set_character(&mut chat, &config, "example_messages", blocks);
    let candidates = candidates(&chat, &config);
    let contents: Vec<&str> = examples(&candidates).iter().map(|item| item.content.as_str()).collect();
    assert_eq!(contents, ["A question"]);
}

#[test]
fn an_unattributed_example_block_is_a_system_item() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    let blocks = json!(["Pure narration with no speakers.", "  \n "]);
    set_character(&mut chat, &config, "example_messages", blocks);
    let candidates = candidates(&chat, &config);
    let items = examples(&candidates);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].role, Role::System);
    assert_eq!(items[0].content, "Pure narration with no speakers.");
    assert_eq!(items[0].participant, None);
}

#[test]
fn candidates_are_collected_in_prompt_order_with_priority_and_provenance() {
    let mut config = config(json!([
        {"section": "scenario"},
        {"section": "system_prompt"},
        {"section": "lore_early"},
        {"section": "persona"},
        {"section": "character"},
        {"section": "persona"}
    ]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "personality", json!("Warm and wry."));
    set_character(&mut chat, &config, "scenario", json!("A rainy border town."));
    set_character(&mut chat, &config, "example_messages", json!(["{{user}}: Hi?"]));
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
    let priorities: Vec<i32> = candidates.iter().map(|c| c.priority).collect();
    assert_eq!(priorities, [1000, 900, 900, 900, 900, -100, 0, 0]);
    let collectors: Vec<Collector> = candidates.iter().map(|c| c.provenance.collector).collect();
    assert_eq!(
        collectors,
        [
            Collector::SystemPrompt,
            Collector::Scenario,
            Collector::Persona,
            Collector::CharacterDescription,
            Collector::CharacterPersonality,
            Collector::CharacterExampleMessages,
            Collector::Transcript,
            Collector::Transcript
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
    assert!(candidates.iter().all(|candidate| candidate.estimate == Estimate::default()));
    assert_default_provenance(&candidates);
}

fn assert_default_provenance(candidates: &[Candidate]) {
    for candidate in candidates {
        let provenance = &candidate.provenance;
        assert_eq!(provenance.trigger, Trigger::Always);
        assert_eq!(*provenance, Provenance::new(provenance.collector));
    }
}

#[test]
fn connection_test_candidates_have_the_default_provenance() {
    let runtime = scratch::runtime("connection-test-provenance");
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        system_prompt: Some(Some(SYSTEM_PROMPT.to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let snapshot = runtime.connection(&id).unwrap().connection_test_snapshot().unwrap();
    let candidates = snapshot.plan.selected_items();
    let collectors: Vec<Collector> = candidates.iter().map(|c| c.provenance.collector).collect();
    assert_eq!(collectors, [Collector::SystemPrompt, Collector::ConnectionTest]);
    assert_default_provenance(&candidates);
}

#[test]
fn empty_disabled_and_skipped_items_are_left_out() {
    let mut config = config(json!([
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
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "character"}]));
    config
        .update_item(Kind::ContextTemplate, "Default", &map(json!({"trim_spaces": true, "normalize_whitespace": true})))
        .unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("  Be\n\n\n\nbrief.  "));
    set_character(&mut chat, &config, "example_messages", json!(["  Narration.\n\n\n\nEnd.  "]));
    let candidates = candidates(&chat, &config);
    assert_eq!(candidates[0].content, "Be\n\nbrief.");
    assert_eq!(examples(&candidates)[0].content, "Narration.\n\nEnd.");
}

#[test]
fn collected_items_present_their_eviction_header_and_origin() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", json!(["{{user}}: An example?"]));
    add_user_turn(&mut chat, "Hello.");
    let candidates = candidates(&chat, &config);
    let present = |kind| {
        candidates
            .iter()
            .find(|candidate| candidate.kind == kind)
            .unwrap()
            .presentation(Numbers::Live(Some(&chat), None))
    };
    let example = present(CandidateKind::CharacterExampleMessages);
    let message = present(CandidateKind::ChatMessage);
    assert_eq!(example.eviction, Eviction::Overflow);
    assert_eq!(message.eviction, Eviction::Overflow);
    assert_eq!(present(CandidateKind::SystemPrompt).eviction, Eviction::Never);
    assert_eq!(example.header, "Character · Example Messages · User");
    assert_eq!(example.origin, Origin::ContextTemplate);
    assert_eq!(message.origin, Origin::ChatHistory);
    assert_eq!(message.header, "Turn 1 · User");
}

#[test]
fn an_imported_card_renders_through_the_character_rows() {
    let mut config = config(json!([
        {"section": "system_prompt"},
        {"section": "character", "prefix": "About {{char}}:\n"},
        {"section": "scenario", "prefix": "Scenario: "}
    ]));
    let name = config.import_character_card(fixture("cards/v2.json").as_bytes(), false).unwrap().name;
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Stay in character."));
    let patch = settings_patch!(character: Some(name));
    chat.update_settings(&mut config, &patch).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let prompt = snapshot.inputs.render_text_completions_prompt(&snapshot.plan.candidates, RequestType::Completion);
    let prompt = prompt.unwrap();
    for present in [
        "About Nyx:",
        "A night-courier who knows every mountain pass. Nyx rides at dusk.",
        "Wry and watchful.",
        "User:\nAny rooms left?",
        "Assistant:\nOne, upstairs.",
        "Scenario: A rain-soaked border town at dusk.",
    ] {
        assert!(prompt.contains(present), "{present:?} missing from {prompt:?}");
    }
    for absent in
        ["<START>", "{{user}}", "{{char}}", "Ignore the app system prompt.", "The high pass closes after first snow."]
    {
        assert!(!prompt.contains(absent), "{absent:?} in {prompt:?}");
    }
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

fn measure_prompt_partition(snapshot: &Snapshot) -> ashyo::context::TokenWeight {
    let inputs = &snapshot.inputs;
    let instruct = inputs.instruct.as_ref().unwrap();
    let selected = snapshot.plan.selected_items();
    let items: Vec<&Candidate> = selected.iter().filter(|item| !item.is_context_row()).collect();
    let row_weight = (0..selected.len())
        .filter(|&index| selected[index].is_context_row())
        .map(|index| measure_context_row_item_weight(inputs, &selected, index))
        .sum();
    let item_weight = items.iter().map(|item| measure_token_weight(&instruct.render_message(inputs, item))).sum();
    let story_string = instruct.render_story_string(inputs, &selected);
    let messages = instruct.render_messages(inputs, &items, false);
    let prefix = instruct.render_generation_prefix(inputs, Role::Assistant);
    item_weight
        + row_weight
        + (measure_token_weight(&story_string) - row_weight)
        + (measure_token_weight(&messages) - item_weight)
        + measure_token_weight(&prefix)
}

fn measure_drift(estimator: &Estimator, snapshot: &Snapshot) -> (i64, i64) {
    let rendered =
        snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type).unwrap();
    let estimate = estimator.build_prompt_estimate(snapshot);
    let drift = (estimate.total - estimate_token_weight(measure_token_weight(&rendered)).value.unwrap()).abs();
    let nodes = (snapshot.plan.selected.len() + estimate.overhead.len()) as i64;
    (drift, nodes)
}

fn reconcile(chat: &Chat, config: &Config, request_type: RequestType) -> (Snapshot, i64, i64) {
    let estimator = estimator(&NoCounts);
    let mut snapshot = snapshot(chat, config, request_type);
    estimate_every_item(&estimator, &mut snapshot);
    let (drift, nodes) = measure_drift(&estimator, &snapshot);
    (snapshot, drift, nodes)
}

fn check_partition(chat: &Chat, config: &Config, label: &str) {
    let (snapshot, drift, nodes) = reconcile(chat, config, RequestType::Completion);
    let rendered =
        snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type).unwrap();
    assert_eq!(measure_prompt_partition(&snapshot), measure_token_weight(&rendered), "{label}");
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
    set_character(chat, config, "personality", json!("Warm, wry, unhurried."));
    set_character(chat, config, "scenario", json!("A rain-soaked border town at dusk."));
    let examples = json!(["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]);
    set_character(chat, config, "example_messages", examples);
    populate_standard_transcript(chat);
}

#[test]
fn the_estimate_partitions_the_prompt_under_each_template_option() {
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
    type Case<'a> = (&'a str, Value, Value, &'a str, fn(&mut Chat, &Config));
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
        let mut config = config(rows);
        stage_instruct(&mut config, instruct);
        let mut chat = chat(&mut config, koboldcpp::KEY, Some(system_prompt));
        populate(&mut chat, &config);
        check_partition(&chat, &config, label);
    }
}

#[test]
fn an_inserted_item_is_priced_as_a_message_of_its_role() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let inserted = |content| placed(Role::System, Placement::Depth(1), content);
    snapshot.plan.candidates.splice(1..1, [inserted("Assistant hears rain."), inserted("Night comes.")]);
    snapshot.plan.selected = (0..snapshot.plan.candidates.len()).collect();
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let message = estimate_token_weight(measure_token_weight("System:\nAssistant hears rain.\n\n"));
    assert_eq!(snapshot.plan.candidates[1].estimate, message);
    let (drift, nodes) = measure_drift(&estimator, &snapshot);
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
}

fn standard_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&mut chat);
    chat
}

fn baseline_config() -> Config {
    config(json!([{"section": "system_prompt"}]))
}

#[test]
fn continuing_drops_the_generation_prefix() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let (snapshot, drift, nodes) = reconcile(&chat, &config, RequestType::CompletionContinue);
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
    let estimator = estimator(&NoCounts);
    let overhead: Vec<Overhead> = estimator.estimate_overhead(&snapshot).iter().map(|&(name, _)| name).collect();
    assert_eq!(overhead, [Overhead::StoryString, Overhead::FillerMessage]);
}

#[test]
fn a_row_item_is_priced_as_its_row_renders_it() {
    let mut config = config(json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}: "}
    ]));
    let chat = chat(&mut config, koboldcpp::KEY, Some("Be brief."));
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let candidates = &snapshot.plan.candidates;
    let weight = |text| estimate_token_weight(measure_token_weight(text));
    assert_eq!(candidates[0].estimate, weight("Be brief.\n"));
    assert_eq!(candidates[1].estimate, weight("About User: A curious human."));
}

#[test]
fn a_row_item_no_row_renders_costs_nothing() {
    let mut config = config(json!([{"section": "persona"}]));
    let chat = chat(&mut config, koboldcpp::KEY, Some("Be brief."));
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let system = &snapshot.plan.candidates[0];
    assert_eq!(system.kind, CandidateKind::SystemPrompt);
    assert_eq!(system.estimate, Estimate::estimated(0, Method::ByteClasses));
}

#[test]
fn the_provider_count_is_the_first_rung() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let provider = StubCounts { item: Some(7), prompt: None };
    let estimator = estimator(&provider);
    estimate_every_item(&estimator, &mut snapshot);
    assert!(snapshot.plan.candidates.iter().all(|item| item.estimate == Estimate::measured(7, Method::TokenCount)));
}

fn llama_count(text: &str) -> i64 {
    let model = openrouter::canonicalize_model_name(LLAMA, &ModelSlugs::default()).unwrap();
    let vocabulary = vocabularies().get(find_canonical_vocabulary(model).unwrap()).unwrap();
    vocabulary.count(text).unwrap() as i64
}

#[test]
fn a_shipped_vocabulary_counts_chat_completions_items() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "persona", "prefix": "Persona: "}]));
    let mut chat = openrouter_chat(&mut config, LLAMA, Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let count = llama_count;
    let estimates: Vec<Estimate> = snapshot.plan.candidates.iter().map(|c| c.estimate).collect();
    assert_eq!(
        estimates,
        [
            Estimate::measured(count("Be brief."), Method::Tokenizer),
            Estimate::measured(count("Persona: A curious human."), Method::Tokenizer),
            Estimate::measured(count("Hello there."), Method::Tokenizer),
        ]
    );
    assert_eq!(
        sum_tokenized_context_items(&snapshot),
        count("Be brief.") + count("Persona: A curious human.") + count("Hello there.")
    );
}

#[derive(Default)]
struct StoringCounts(RefCell<Vec<i64>>);

impl ProviderCounts for StoringCounts {
    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        NoCounts.tokenizer_vocabulary(inputs)
    }

    fn store_count(&self, _: &Candidate, count: i64) {
        self.0.borrow_mut().push(count);
    }
}

#[test]
fn a_single_user_item_is_priced_with_its_speaker_label_and_stores_its_content_count() {
    let mut config = config(json!([{"section": "system_prompt"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "single_user"}));
    let priced = [
        (LLAMA, Estimate::measured(llama_count("User: ") + llama_count("Hello there."), Method::Tokenizer)),
        ("test/model-1", estimate_token_weight(measure_token_weight("User: ") + measure_token_weight("Hello there."))),
    ];
    for (model, estimate) in priced {
        let mut chat = openrouter_chat(&mut config, model, Some("Be brief."));
        add_user_turn(&mut chat, "Hello there.");
        let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
        let counts = StoringCounts::default();
        estimate_every_item(&estimator(&counts), &mut snapshot);
        let estimates: Vec<Estimate> = snapshot.plan.candidates.iter().map(|c| c.estimate).collect();
        assert_eq!(estimates[1], estimate, "{model}");
        let stored = if model == LLAMA { vec![llama_count("Hello there.")] } else { vec![] };
        assert_eq!(*counts.0.borrow(), stored, "{model}");
    }
}

#[test]
fn a_model_without_a_vocabulary_falls_back_to_byte_classes() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let weight = |text| estimate_token_weight(measure_token_weight(text));
    let estimates: Vec<Estimate> = snapshot.plan.candidates.iter().map(|c| c.estimate).collect();
    assert_eq!(estimates, [weight("Be brief."), weight("Hello there.")]);
    estimator.measure_prompt_snapshot(&mut snapshot);
    assert_eq!(snapshot.measured_count, None);
}

#[test]
fn chat_completions_overhead_is_a_fixed_envelope_per_message() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "persona"}]));
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    add_user_turn(&mut chat, "Anyone?");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    assert_eq!(estimate.overhead, [(Overhead::MessageEnvelope, Estimate::estimated(12, Method::FixedOverhead))]);
}

#[test]
fn the_provider_count_measures_the_prompt() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let provider = StubCounts { item: None, prompt: Some((1234, Method::TokenCount)) };
    let estimator = estimator(&provider);
    estimator.measure_prompt_snapshot(&mut snapshot);
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate { unit: Unit::Tokens, value: Some(1234), method: Method::TokenCount })
    );
}

#[test]
fn a_measured_count_totals_the_overview() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let provider = StubCounts { item: None, prompt: Some((1234, Method::TokenCount)) };
    let estimator = estimator(&provider);
    estimate_every_item(&estimator, &mut snapshot);
    estimator.measure_prompt_snapshot(&mut snapshot);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let scaffolding: i64 = estimate.overhead.iter().map(|(_, overhead)| overhead.value.unwrap()).sum();
    let overview = build_prompt_overview(&snapshot, &estimate);
    assert_eq!(overview.total, 1234);
    let sum: i64 = overview.categories.iter().map(|c| c.total).sum();
    assert_eq!(sum, 1234);
    assert_eq!(overview.categories[0].total, scaffolding + 1234 - estimate.total);
}

#[test]
fn the_overview_totals_each_category_and_counts_injections() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", json!(["{{user}}: An example?"]));
    add_user_turn(&mut chat, "Hello.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let overview = build_prompt_overview(&snapshot, &estimate);
    let keys: Vec<OverviewKey> = overview.categories.iter().map(|c| c.key).collect();
    assert_eq!(
        keys,
        [
            OverviewKey::TemplateScaffolding,
            OverviewKey::Category(Category::SystemPrompt),
            OverviewKey::Category(Category::Injections),
            OverviewKey::Category(Category::ChatHistory)
        ]
    );
    let labels: Vec<&str> = keys.iter().map(|key| key.label()).collect();
    assert_eq!(labels, ["Envelope overhead", "System prompt", "Injections", "Chat history"]);
    assert_eq!(Overview::LABEL, "Total tokens in prompt");
    let injections = &overview.categories[2];
    assert_eq!(injections.count, Some(2));
    let kinds: Vec<CandidateKind> = injections.children.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [CandidateKind::CharacterDescription, CandidateKind::CharacterExampleMessages]);
    let children: i64 = injections.children.iter().map(|c| c.total).sum();
    assert_eq!(injections.total, children);
    assert_eq!(overview.categories[3].count, Some(1));
    assert_eq!(overview.categories[1].count, None);
    assert_eq!(overview.total, estimate.total);
    let sum: i64 = overview.categories.iter().map(|c| c.total).sum();
    assert_eq!(sum, estimate.total);
    let scaffolding: i64 = estimate.overhead.iter().map(|(_, overhead)| overhead.value.unwrap()).sum();
    assert_eq!(overview.categories[0].total, scaffolding);
}

#[test]
fn a_fit_solves_two_distinct_counts() {
    let mut calibration = Calibration::default();
    calibration.record_envelope_sample("m", "p", 2, 20);
    calibration.record_envelope_sample("m", "p", 5, 35);
    let fit = calibration.select_envelope_fit("m", &[], 10).unwrap();
    assert_eq!(fit.envelope, Ratio::from(5));
    assert_eq!(fit.fixed, Ratio::from(10));
    assert_eq!(fit.residual, Ratio::from(0));
}

#[test]
fn a_fit_requires_two_distinct_counts() {
    let mut calibration = Calibration::default();
    calibration.record_envelope_sample("m", "p", 3, 25);
    calibration.record_envelope_sample("m", "p", 3, 25);
    assert_eq!(calibration.select_envelope_fit("m", &[], 3), None);
}

#[test]
fn the_fit_predicting_the_most_overhead_is_selected() {
    let mut calibration = Calibration::default();
    calibration.record_envelope_sample("m", "cheap", 2, 12);
    calibration.record_envelope_sample("m", "cheap", 4, 20);
    calibration.record_envelope_sample("m", "verbose", 2, 24);
    calibration.record_envelope_sample("m", "verbose", 4, 40);
    let any = calibration.select_envelope_fit("m", &[], 10).unwrap();
    assert_eq!(any.predict(10), Ratio::from(88));
    let cheap = calibration.select_envelope_fit("m", &["cheap".to_owned()], 10).unwrap();
    assert_eq!(cheap.predict(10), Ratio::from(44));
    assert_eq!(calibration.select_envelope_fit("other", &[], 10), None);
}

#[test]
fn the_sample_ring_keeps_the_newest_samples() {
    let mut calibration = Calibration::default();
    for i in 1..=40 {
        calibration.record_envelope_sample("m", "p", i, 10 + 5 * i);
    }
    let envelope = calibration.envelope("m", "p").unwrap();
    assert_eq!(envelope.samples.len(), 32);
    assert_eq!(envelope.samples[0].messages, 40);
    let fit = envelope.fit.unwrap();
    assert_eq!(fit.envelope, Ratio::from(5));
    assert_eq!(fit.fixed, Ratio::from(10));
}

#[test]
fn a_fractional_fit_predicts_exactly_and_keeps_its_residual() {
    let mut calibration = Calibration::default();
    calibration.record_envelope_sample("m", "p", 1, 10);
    calibration.record_envelope_sample("m", "p", 2, 10);
    calibration.record_envelope_sample("m", "p", 3, 11);
    let fit = calibration.select_envelope_fit("m", &[], 3).unwrap();
    let ratio = |numerator: i64, denominator: i64| Ratio::from(numerator) / Ratio::from(denominator);
    assert_eq!(fit.envelope, ratio(1, 2));
    assert_eq!(fit.fixed, ratio(28, 3));
    assert_eq!(fit.residual, ratio(1, 3));
    assert_eq!(fit.predict(8), ratio(40, 3));
    assert_eq!(fit.predict(8).ceil(), 14);
}

fn tokenized_snapshot() -> Snapshot {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, LLAMA, Some("Be brief."));
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let estimator = estimator(&NoCounts);
    estimate_every_item(&estimator, &mut snapshot);
    snapshot
}

#[test]
fn a_reported_count_samples_the_overhead_beyond_the_tokenized_items() {
    let mut snapshot = tokenized_snapshot();
    let content = sum_tokenized_context_items(&snapshot);
    let mut calibration = Calibration::default();
    calibration.record_prompt_envelope_sample(&snapshot);
    assert_eq!(calibration, Calibration::default());
    snapshot.backend_count = Some(content + 18);
    snapshot.served_provider = Some("Alpha".to_owned());
    snapshot.served_model = Some(LLAMA.to_owned());
    calibration.record_prompt_envelope_sample(&snapshot);
    let envelope = calibration.envelope(LLAMA, "Alpha").unwrap();
    assert_eq!(envelope.samples, [ashyo::context::Sample { messages: 2, overhead: 18 }]);
    assert_eq!(calibration.select_prompt_envelope_fit(&snapshot, &[]), None);
    calibration.record_envelope_sample(LLAMA, "Alpha", 4, 26);
    let fit = calibration.select_prompt_envelope_fit(&snapshot, &[]).unwrap();
    assert_eq!(fit.envelope, Ratio::from(4));
    assert_eq!(fit.fixed, Ratio::from(10));
    assert_eq!(calibration.select_prompt_envelope_fit(&snapshot, &["Beta".to_owned()]), None);
}

#[test]
fn a_mismatched_served_model_is_not_sampled() {
    let mut snapshot = tokenized_snapshot();
    snapshot.backend_count = Some(500);
    snapshot.served_provider = Some("Alpha".to_owned());
    snapshot.served_model = Some("other/fallback-model".to_owned());
    let mut calibration = Calibration::default();
    calibration.record_prompt_envelope_sample(&snapshot);
    assert_eq!(calibration, Calibration::default());
    snapshot.served_model = None;
    calibration.record_prompt_envelope_sample(&snapshot);
    assert!(calibration.envelope(LLAMA, "Alpha").is_some());
}

#[test]
fn an_untokenized_prompt_is_neither_sampled_nor_fitted() {
    let mut snapshot = tokenized_snapshot();
    snapshot.backend_count = Some(500);
    snapshot.served_provider = Some("Alpha".to_owned());
    snapshot.plan.candidates[0].estimate = Estimate::estimated(3, Method::ByteClasses);
    let mut calibration = Calibration::default();
    calibration.record_prompt_envelope_sample(&snapshot);
    assert_eq!(calibration, Calibration::default());
    calibration.record_envelope_sample(LLAMA, "Alpha", 2, 20);
    calibration.record_envelope_sample(LLAMA, "Alpha", 4, 30);
    assert_eq!(calibration.select_prompt_envelope_fit(&snapshot, &[]), None);
}

struct CalibratedCounts<'a> {
    calibration: &'a Calibration,
}

impl ProviderCounts for CalibratedCounts<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        let fit = self.calibration.select_prompt_envelope_fit(snapshot, &[])?;
        let messages = Ratio::from(snapshot.plan.selected.len() as i64);
        let envelope = (fit.envelope * messages).ceil();
        Some(vec![(Overhead::MessageEnvelope, Estimate::measured(envelope, Method::Calibrated))])
    }
}

#[test]
fn the_provider_prices_the_overhead_first() {
    let snapshot = tokenized_snapshot();
    let mut calibration = Calibration::default();
    let provider = CalibratedCounts { calibration: &calibration };
    let estimator = estimator(&provider);
    let overhead = estimator.build_prompt_estimate(&snapshot).overhead;
    assert_eq!(overhead[0].1.method, Method::FixedOverhead);
    calibration.record_envelope_sample(LLAMA, "Alpha", 2, 20);
    calibration.record_envelope_sample(LLAMA, "Alpha", 4, 30);
    let provider = CalibratedCounts { calibration: &calibration };
    let estimator = estimate::estimator(&provider);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    assert_eq!(estimate.overhead, [(Overhead::MessageEnvelope, Estimate::measured(10, Method::Calibrated))]);
}

#[test]
fn each_candidate_names_its_source() {
    let mut config = config(json!([{"section": "persona"}, {"section": "character"}]));
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", json!(["{{user}}: Hi.\n{{char}}: Hello."]));
    add_user_turn(&mut chat, "Hello there.");
    let message = chat.turns[0].active().unwrap().id();
    let sources: Vec<(CandidateKind, Option<String>)> =
        candidates(&chat, &config).into_iter().map(|item| (item.kind, item.source_id)).collect();
    let named = |kind, source: &str| (kind, Some(source.to_owned()));
    assert_eq!(
        sources,
        [
            named(CandidateKind::SystemPrompt, &chat.id),
            named(CandidateKind::Persona, "User"),
            named(CandidateKind::CharacterDescription, "Assistant"),
            named(CandidateKind::CharacterExampleMessages, "Assistant"),
            named(CandidateKind::CharacterExampleMessages, "Assistant"),
            named(CandidateKind::ChatMessage, &message.to_string()),
        ]
    );
}

fn set_context_size(chat: &mut Chat, config: &Config, size: i64) {
    chat.set_setting(config, Kind::Connection, "context_size", &json!(size)).unwrap();
}

fn set_max_tokens(chat: &mut Chat, config: &Config, kind: Kind, tokens: i64) {
    chat.set_setting(config, kind, "max_tokens", &json!(tokens)).unwrap();
}

fn capture_budget(chat: &Chat, config: &Config, parity: &ParityDeltas) -> Option<Budget> {
    let inputs = Inputs::freeze(chat, config).unwrap();
    freeze_context_budget(chat, config, &inputs, parity).unwrap()
}

fn measure_budget(budget: Option<Budget>) -> Option<(i64, i64, i64, i64)> {
    budget.map(|budget| (budget.context_size, budget.generation_reserve, budget.margin, budget.effective))
}

fn greeting_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Hello there.");
    chat
}

#[test]
fn the_margin_is_zero_on_the_exact_path() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    let parity = ParityDeltas::default();
    assert_eq!(capture_budget(&chat, &config, &parity), None);
    set_context_size(&mut chat, &config, 4096);
    assert_eq!(measure_budget(capture_budget(&chat, &config, &parity)), Some((4096, 1024, 0, 3072)));
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    assert_eq!(measure_budget(capture_budget(&chat, &config, &parity)), Some((4096, 256, 0, 3840)));
}

#[test]
fn the_margin_starts_cold_on_the_estimate_path() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Be brief."));
    add_user_turn(&mut chat, "What is the tallest mountain?");
    set_context_size(&mut chat, &config, 32768);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 2048);
    assert_eq!(openrouter::KEY.adapter().estimator_margin(Protocol::ChatCompletions), COLD_START_ESTIMATOR_MARGIN);
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &ParityDeltas::default())),
        Some((32768, 2048, 500, 32768 - 2048 - 500))
    );
}

#[test]
fn a_recorded_parity_delta_becomes_the_margin() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    set_context_size(&mut chat, &config, 4096);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    assert_eq!(
        ParityKey::of(&inputs),
        ParityKey {
            provider: koboldcpp::KEY,
            protocol: Protocol::TextCompletions,
            model: None,
            instruct_template: Some("Raw role labels".to_owned()),
        }
    );
    let mut parity = ParityDeltas::default();
    assert_eq!(measure_budget(capture_budget(&chat, &config, &parity)), Some((4096, 256, 0, 3840)));
    parity.record(&inputs, 2);
    assert_eq!(measure_budget(capture_budget(&chat, &config, &parity)), Some((4096, 256, 2, 3838)));
}

#[test]
fn an_over_count_clamps_the_margin_to_zero() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    set_context_size(&mut chat, &config, 4096);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    let mut parity = ParityDeltas::default();
    parity.record(&Inputs::freeze(&chat, &config).unwrap(), -3);
    assert_eq!(measure_budget(capture_budget(&chat, &config, &parity)), Some((4096, 256, 0, 3840)));
}

#[test]
fn renaming_an_instruct_template_rekeys_only_its_deltas() {
    let mut config = baseline_config();
    let chat = greeting_chat(&mut config);
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let renamed = |name: &str| Inputs { instruct_template: Some(name.to_owned()), ..inputs.clone() };
    let mut other = renamed("Other");
    other.model = Some("m".to_owned());
    let mut parity = ParityDeltas::default();
    parity.record(&inputs, 2);
    parity.record(&other, 5);
    parity.rename_instruct_template("Raw role labels", "Mine");
    assert_eq!(parity.delta(&inputs), None);
    assert_eq!(parity.delta(&renamed("Mine")), Some(2));
    assert_eq!(parity.delta(&other), Some(5));
}

#[test]
fn reconciling_parity_learns_the_backend_count_beyond_the_measured_one() {
    let mut config = baseline_config();
    let chat = greeting_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let mut parity = ParityDeltas::default();
    snapshot.backend_count = Some(107);
    parity.reconcile_prompt_parity(&snapshot);
    assert_eq!(parity.delta(&snapshot.inputs), None);
    snapshot.measured_count = Some(Estimate::measured(100, Method::TokenCount));
    parity.reconcile_prompt_parity(&snapshot);
    assert_eq!(parity.delta(&snapshot.inputs), Some(7));
}

#[test]
fn an_impossible_window_is_reported_as_negative() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    set_context_size(&mut chat, &config, 100);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    assert_eq!(measure_budget(capture_budget(&chat, &config, &ParityDeltas::default())), Some((100, 256, 0, -156)));
    let estimator = estimator(&NoCounts);
    let snapshot = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, None).unwrap();
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let budget = build_prompt_budget(&snapshot, &estimate).unwrap();
    assert!(budget.over);
    assert_eq!(budget.budget.effective, -156);
    assert!(budget.remaining < 0);
    assert_eq!(budget.used, build_prompt_overview(&snapshot, &estimate).total);
}

#[test]
fn a_measured_count_is_what_the_prompt_uses() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    let counts = StubCounts { item: None, prompt: Some((1234, Method::TokenCount)) };
    let unbudgeted = plan_snapshot(&chat, &config, &counts, RequestType::Completion, None).unwrap();
    let estimator = estimator(&counts);
    let estimate = estimator.build_prompt_estimate(&unbudgeted);
    assert_eq!(build_prompt_budget(&unbudgeted, &estimate), None);
    set_context_size(&mut chat, &config, 4096);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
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
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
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
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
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
    estimator(provider).freeze_prompt_snapshot(
        (chat, None, None),
        config,
        &ParityDeltas::default(),
        (request_type, None),
        replan,
        None,
    )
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
    StubCounts { item: None, prompt: Some((count, Method::TokenCount)) }
}

fn tokenizer_count(count: i64) -> StubCounts {
    StubCounts { item: None, prompt: Some((count, Method::Tokenizer)) }
}

struct DenseCounts(i64);

impl ProviderCounts for DenseCounts {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt =
            snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type)?;
        let characters = prompt.chars().count() as i64;
        Some((-(-characters).div_euclid(self.0), Method::TokenCount))
    }
}

const LAST_QUESTION: &str = "And what lies beyond the village?";

const DESCRIPTION: &str = "The assistant gives helpful, detailed, and polite answers to the human's questions.";

fn long_chat(config: &mut Config, context_size: Option<i64>) -> Chat {
    let mut chat = chat(config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 6);
    if let Some(size) = context_size {
        set_context_size(&mut chat, config, size);
    }
    set_max_tokens(&mut chat, config, Kind::TextCompletions, 1024);
    chat
}

fn long_openrouter_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, openrouter::KEY, Some(SYSTEM_PROMPT));
    chat.set_setting(config, Kind::Connection, "model", &json!("test/model-1")).unwrap();
    populate_long_transcript(&mut chat, 6);
    chat
}

fn selected_contents(snapshot: &Snapshot) -> Vec<String> {
    snapshot.plan.selected_items().into_iter().map(|item| item.content).collect()
}

fn selected_kinds(snapshot: &Snapshot) -> Vec<CandidateKind> {
    snapshot.plan.selected_items().into_iter().map(|item| item.kind).collect()
}

fn rejection_strategies(snapshot: &Snapshot) -> Vec<EvictionStrategy> {
    snapshot.plan.rejected.iter().map(|run| run.strategy).collect()
}

fn snapshot_count(snapshot: &Snapshot) -> Option<i64> {
    snapshot.measured_count.and_then(|count| count.value)
}

fn estimate_total(chat: &Chat, config: &Config) -> i64 {
    let snapshot = plan(chat, config, &NoCounts);
    let estimator = estimator(&NoCounts);
    estimator.build_prompt_estimate(&snapshot).total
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
    let mut config = baseline_config();
    let chat = long_chat(&mut config, None);
    let snapshot = plan(&chat, &config, &prompt_count(1234));
    assert_eq!(snapshot.budget, None);
    assert_eq!(selected_kinds(&snapshot).len(), 14);
    assert!(snapshot.plan.rejected.is_empty());
    assert_eq!(snapshot_count(&snapshot), Some(1234));
    assert_eq!(snapshot.preflight_passes, 0);
}

#[test]
fn eviction_drops_the_oldest_first() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1200));
    let contents = selected_contents(&plan(&chat, &config, &NoCounts));
    assert!(contents.len() < 14);
    assert_eq!(contents.first().unwrap(), SYSTEM_PROMPT);
    assert_eq!(contents.last().unwrap(), LAST_QUESTION);
    assert!(!contents.contains(&"Question 1 about the road past the old mill.".to_owned()));
}

#[test]
fn eviction_pins_the_system_prompt_and_the_last_user_message() {
    let mut config = baseline_config();
    let mut chat = long_chat(&mut config, Some(1030));
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(selected_kinds(&snapshot), [CandidateKind::SystemPrompt, CandidateKind::ChatMessage]);
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION]);
    add_system_turn(&mut chat, "Night falls.");
    let contents = selected_contents(&plan(&chat, &config, &NoCounts));
    assert_eq!(contents, [SYSTEM_PROMPT, LAST_QUESTION], "a system message is evicted, even the newest");
    stage_context(&mut config, json!({"normalize_whitespace": true, "trim_spaces": true}));
    let planned = (&chat, None, Some("Describe {{char}}'s night.\n\n\n\nBriefly.  "));
    let snapshot = estimator(&NoCounts)
        .freeze_prompt_snapshot(planned, &config, &ParityDeltas::default(), (RequestType::Sysgen, None), None, None)
        .unwrap();
    let sysgen = "Describe Assistant's night.\n\nBriefly.";
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION, sysgen], "the /sysgen prompt, last");
}

#[test]
fn eviction_pins_the_continued_message() {
    let mut config = baseline_config();
    let mut chat = long_chat(&mut config, Some(1030));
    add_model_turn(&mut chat, "The road runs on beyond the village.");
    let snapshot = plan_snapshot(&chat, &config, &NoCounts, RequestType::CompletionContinue, None).unwrap();
    assert_eq!(
        selected_kinds(&snapshot),
        [CandidateKind::SystemPrompt, CandidateKind::ChatMessage, CandidateKind::ChatMessage]
    );
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION, "The road runs on beyond the village."]);
}

#[test]
fn planning_terminates_on_the_measured_count() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1200));
    let snapshot = plan(&chat, &config, &DenseCounts(3));
    assert!(snapshot_count(&snapshot).unwrap() <= snapshot.budget.unwrap().effective);
    assert!(snapshot.preflight_passes >= 2);
    assert!(!snapshot.plan.rejected.is_empty());
}

#[test]
fn a_denser_count_evicts_more_than_the_estimate() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1200));
    let seeded = plan(&chat, &config, &NoCounts);
    let verified = plan(&chat, &config, &DenseCounts(3));
    assert!(selected_contents(&verified).len() < selected_contents(&seeded).len());
}

#[test]
fn passes_are_zero_on_the_estimate_path() {
    let mut config = baseline_config();
    let mut chat = long_openrouter_chat(&mut config);
    set_context_size(&mut chat, &config, 32768);
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(snapshot.preflight_passes, 0);
    assert_eq!(snapshot_count(&snapshot), None);
    assert!(snapshot.plan.rejected.is_empty());
}

#[test]
fn passes_are_zero_when_the_count_fails() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1200));
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(snapshot.preflight_passes, 0);
    assert_eq!(snapshot_count(&snapshot), None);
    assert!(!snapshot.plan.rejected.is_empty());
}

#[test]
fn the_floor_refuses_when_the_pinned_set_cannot_fit() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1100));
    let message = plan_failure_message(&chat, &config, &prompt_count(900));
    assert_eq!(
        message,
        "The prompt does not fit the context budget: 900 tokens against the 76 that fit. The \
         system prompt and the last user message are never evicted, so raise the context size, \
         lower the generation reserve, or shorten them."
    );
}

#[test]
fn a_tokenizer_count_does_not_refuse_inside_the_margin() {
    let mut config = baseline_config();
    let mut chat = long_openrouter_chat(&mut config);
    set_context_size(&mut chat, &config, 1100);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 512);
    assert_eq!(plan_failure_message(&chat, &config, &tokenizer_count(500)), "<no error>");
}

#[test]
fn a_tokenizer_count_refuses_past_the_window() {
    let mut config = baseline_config();
    let mut chat = long_openrouter_chat(&mut config);
    set_context_size(&mut chat, &config, 1100);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 512);
    let message = plan_failure_message(&chat, &config, &tokenizer_count(600));
    assert!(message.contains("does not fit the context budget"));
    assert!(message.contains("600 tokens against the 588 that fit"));
}

#[test]
fn the_floor_does_not_refuse_on_the_estimate_path() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1100));
    assert_eq!(plan_failure_message(&chat, &config, &NoCounts), "<no error>");
}

#[test]
fn an_overflow_retry_evicts_one_margin_deeper() {
    let mut config = baseline_config();
    let mut chat = long_openrouter_chat(&mut config);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 1024);
    let total = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, total + 1024 + 500 + 250);
    let normal = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, None).unwrap();
    let retry =
        plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, Some(Replan::Overflowed(&normal))).unwrap();
    assert!(normal.plan.rejected.is_empty());
    assert!(!retry.plan.rejected.is_empty());
}

fn character_config() -> Config {
    config(json!([{"section": "system_prompt"}, {"section": "character"}]))
}

#[test]
fn example_messages_drop_before_messages() {
    let mut config = character_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    let block = "User: Any rooms left?\nAssistant: One, upstairs, with a window over the pass. It \
                 creaks in the wind, but the stove is good and the blankets are thick. Take it before \
                 the caravan arrives and the common room fills with wet coats and louder voices.";
    set_character(&mut chat, &config, "example_messages", json!([block]));
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let total = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, total + 1024 - 20);
    let snapshot = plan(&chat, &config, &NoCounts);
    let kinds = selected_kinds(&snapshot);
    assert!(!kinds.contains(&CandidateKind::CharacterExampleMessages));
    assert!(kinds.contains(&CandidateKind::CharacterDescription));
    let messages = kinds.iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count();
    assert_eq!(messages, 9);
    assert_eq!(rejection_strategies(&snapshot), [EvictionStrategy::Priority]);
    let [run] = snapshot.plan.rejected.as_slice() else {
        panic!("one run expected: {:?}", snapshot.plan.rejected);
    };
    assert_eq!(run.count, 2);
    assert_eq!(run.first_source_id.as_deref(), Some("Assistant"));
    assert!(row_item_estimates_current(&snapshot));
}

fn message_id(chat: &Chat, turn: usize) -> Option<String> {
    Some(chat.turns[turn].active().unwrap().id().to_string())
}

fn budget_run(
    (first_source_id, last_source_id): (Option<String>, Option<String>),
    count: usize,
    estimate_sum: i64,
    strategy: EvictionStrategy,
) -> EvictionRun {
    let (kind, policy) = (RejectionKind::EvictedRange, EvictionPolicy::Budget);
    EvictionRun { kind, first_source_id, last_source_id, count, estimate_sum, policy, strategy, entries: Vec::new() }
}

#[test]
fn a_long_chat_keeps_the_newest_that_fit_and_records_each_run() {
    let mut config = character_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", json!(["User: Any rooms left?\nAssistant: One, upstairs."]));
    populate_long_transcript(&mut chat, 5_000);
    for index in 1..=100 {
        add_model_turn(&mut chat, &format!("Aside {index}: the mill wheel turns."));
    }
    set_context_size(&mut chat, &config, 2048);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let snapshot = plan(&chat, &config, &DenseCounts(3));
    let asides = (37..=100).map(|index| format!("Aside {index}: the mill wheel turns."));
    let kept = [SYSTEM_PROMPT, DESCRIPTION, LAST_QUESTION].map(str::to_owned).into_iter().chain(asides);
    assert_eq!(selected_contents(&snapshot), kept.collect::<Vec<_>>());
    let examples = (Some("Assistant".to_owned()), Some("Assistant".to_owned()));
    let rejected = [
        budget_run(examples, 2, 16, EvictionStrategy::Priority),
        budget_run((message_id(&chat, 0), message_id(&chat, 9_999)), 10_000, 0, EvictionStrategy::OldestFirst),
        budget_run((message_id(&chat, 10_001), message_id(&chat, 10_036)), 36, 0, EvictionStrategy::OldestFirst),
    ];
    assert_eq!(snapshot.plan.rejected, rejected);
    assert_eq!((snapshot.preflight_passes, snapshot_count(&snapshot)), (2, Some(1011)));
    assert!(row_item_estimates_current(&snapshot));
}

#[test]
fn lore_outlives_the_chat_history_and_drops_lowest_priority_first() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    let entry = |comment: &str, priority: Value| {
        let content = format!("{comment} remembers the old mill and the long road beyond the village.");
        json!({"comment": comment, "constant": true, "priority": priority, "ignore_budget": true, "content": content})
    };
    let mut matched = entry("Tied", Value::Null);
    matched["constant"] = json!(false);
    matched["keys"] = json!(["quiet village"]);
    let entries = json!([entry("Highest", json!(5)), matched, entry("Tied too", json!(0)), entry("Lowest", json!(-1))]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let total = estimate_total(&chat, &config);
    let order = ["Lowest", "Tied too", "Tied", "Highest"].map(|label| format!("Lore (early) · {label}"));
    let (mut history_evicted_alone, mut history_drained, mut most_dropped) = (false, false, 0);
    for size in (1024..=total + 1024).rev() {
        set_context_size(&mut chat, &config, size);
        let snapshot = plan(&chat, &config, &NoCounts);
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
    let mut config = character_config();
    let content = "User: Any news from the pass?\nAssistant: The caravan turned back at the ridge before the snow.";
    let deep = "Snow has closed the pass above the quiet village since the last full moon.";
    let entries = json!([
        {"comment": "Beside", "constant": true, "position": "after_examples", "ignore_budget": true, "content": content},
        {"comment": "Deep", "constant": true, "position": "at_depth", "ignore_budget": true, "content": deep}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    set_character(&mut chat, &config, "example_messages", json!(["User: Any rooms left?\nAssistant: One, upstairs."]));
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let total = estimate_total(&chat, &config);
    let (mut examples_gone_alone, mut history_drained, mut deep_gone) = (false, false, false);
    for size in (1024..=total + 1024).rev() {
        set_context_size(&mut chat, &config, size);
        let kinds = selected_kinds(&plan(&chat, &config, &NoCounts));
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
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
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
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    let books = Some(vec!["Chat's".to_owned()]);
    chat.update_settings(&mut config, &settings_patch!(lore_books: books)).unwrap();
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let total = estimate_total(&chat, &config);
    let order = ["Last", "Chat", "Low", "High", "Persona"].map(|label| format!("Lore (early) · {label}"));
    let mut most_dropped = 0;
    for size in (1024..=total + 1024).rev() {
        set_context_size(&mut chat, &config, size);
        let snapshot = plan(&chat, &config, &NoCounts);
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
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    let huge = "The old mill turns its wheel through every season of the long valley year. ".repeat(40);
    let entries = json!([
        {"comment": "Huge", "constant": true, "enabled": false, "ignore_budget": true, "content": huge},
        {"comment": "Small", "constant": true, "priority": 1, "ignore_budget": true, "content": "The mill burned."}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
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
    let headers: Vec<&str> = run.entries.iter().map(|entry| entry.header.as_str()).collect();
    assert_eq!(headers, ["Lore (early) · Huge"]);
}

#[test]
fn a_long_chat_completions_history_leaves_room_for_lore_that_fits() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    let entry =
        |comment: &str| json!({"comment": comment, "constant": true, "content": format!("{comment} keeps the mill.")});
    let entries = json!([entry("One"), entry("Two"), entry("Three"), entry("Four")]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 300);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 1024);
    set_context_size(&mut chat, &config, 3952);
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(
        selected_kinds(&snapshot).iter().filter(|kind| kind.is_lore()).count(),
        4,
        "{:?}",
        snapshot.plan.rejected
    );
}

struct StampedCounts {
    items: Cell<usize>,
    widest: Cell<usize>,
}

impl StampedCounts {
    fn envelope(inputs: &Inputs, item: &Candidate) -> Option<i64> {
        let (prefix, suffix) = inputs.instruct.as_ref()?.render_message_parts(inputs, item);
        Some((prefix.len() + suffix.len()).div_ceil(4) as i64)
    }

    fn saw(&self, snapshot: &Snapshot) {
        self.widest.set(self.widest.get().max(snapshot.plan.selected.len()));
    }
}

impl ProviderCounts for StampedCounts {
    fn count_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.items.set(self.items.get() + 1);
        let message = items[index].source_message.as_ref()?;
        let tokens = match message.content_tokens() {
            (Some(tokens), Some(hash)) if hash == chat::hash(message.content()) => tokens as i64,
            _ => message.content().len() as i64 / 5,
        };
        Some(Self::envelope(inputs, &items[index])? + tokens)
    }

    fn count_envelope(&self, inputs: &Inputs, item: &Candidate) -> Option<i64> {
        Self::envelope(inputs, item)
    }

    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        self.saw(snapshot);
        DenseCounts(3).count_prompt(snapshot)
    }

    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        self.saw(snapshot);
        None
    }
}

fn stored_sum(chat: &Chat, config: &Config, turns: Range<usize>) -> i64 {
    let snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    let inputs = &snapshot.inputs;
    let messages = snapshot.plan.candidates.iter().filter(|item| item.kind == CandidateKind::ChatMessage);
    (messages.skip(turns.start).take(turns.len()))
        .filter_map(|item| {
            Some(item.source_message.as_ref()?.content_tokens().0? as i64 + StampedCounts::envelope(inputs, item)?)
        })
        .sum()
}

#[test]
fn planning_a_long_chat_counts_and_renders_only_what_it_keeps() {
    let mut config = character_config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some(SYSTEM_PROMPT));
    populate_long_transcript(&mut chat, 20_000);
    set_context_size(&mut chat, &config, 2048);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let pairs = (19_987..=20_000).flat_map(|index| {
        [
            format!("Question {index} about the road past the old mill."),
            format!("Answer {index}: it climbs toward the quiet village."),
        ]
    });
    let kept: Vec<String> = [SYSTEM_PROMPT, DESCRIPTION]
        .map(str::to_owned)
        .into_iter()
        .chain(pairs)
        .chain([LAST_QUESTION.to_owned()])
        .collect();
    let mut stamped = chat.clone();
    for turn in Arc::make_mut(&mut stamped.turns).iter_mut().map(Arc::make_mut) {
        let message = &mut turn.alternates[0];
        let tokens = message.content().len() as u32 / 5;
        message.stamp_content_tokens(tokens, chat::hash(message.content()));
    }
    let stale = Arc::make_mut(&mut Arc::make_mut(&mut stamped.turns)[5]);
    stale.alternates[0].stamp_content_tokens(3, chat::hash("Stale."));
    for (chat, sum) in [(&chat, 0), (&stamped, stored_sum(&stamped, &config, 0..39_972))] {
        let counts = StampedCounts { items: Cell::new(0), widest: Cell::new(0) };
        let snapshot = plan(chat, &config, &counts);
        assert_eq!(selected_contents(&snapshot), kept);
        let evicted = (message_id(chat, 0), message_id(chat, 39_971));
        assert_eq!(snapshot.plan.rejected, [budget_run(evicted, 39_972, sum, EvictionStrategy::OldestFirst)]);
        assert_eq!((snapshot.preflight_passes, snapshot_count(&snapshot)), (2, Some(623)));
        assert!(counts.items.get() < 1_000, "{} items counted of 40,003", counts.items.get());
        assert!(counts.widest.get() < 1_000, "{} items rendered as one prompt of 40,003", counts.widest.get());
    }
}

struct ChatCounts {
    per_message: Option<i64>,
    items: Cell<usize>,
    widest: Cell<usize>,
    stored: RefCell<Vec<(String, i64)>>,
}

impl ChatCounts {
    fn new(per_message: Option<i64>) -> ChatCounts {
        ChatCounts { per_message, items: Cell::new(0), widest: Cell::new(0), stored: RefCell::new(Vec::new()) }
    }
}

impl ProviderCounts for ChatCounts {
    fn count_item(&self, _: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.items.set(self.items.get() + 1);
        let item = &items[index];
        (item.kind == CandidateKind::ChatMessage).then_some(item.content.len() as i64 / 5)
    }

    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        self.widest.set(self.widest.get().max(snapshot.plan.selected.len()));
        let messages = snapshot.plan.selected.len() as i64;
        let overhead =
            |each| vec![(Overhead::MessageEnvelope, Estimate::measured(each * messages, Method::Calibrated))];
        self.per_message.map(overhead)
    }

    fn store_count(&self, item: &Candidate, count: i64) {
        self.stored.borrow_mut().push((item.source_id.clone().unwrap(), count));
    }
}

#[test]
fn planning_a_long_chat_completions_chat_prices_only_what_it_may_send() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "scenario"}]));
    stage_context(&mut config, json!({"prompt_post_processing": "merge_consecutive"}));
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some(SYSTEM_PROMPT));
    add_user_turn(&mut chat, "Before the road.");
    add_user_turn(&mut chat, "Before the mill.");
    populate_long_transcript(&mut chat, 20_000);
    for turn in Arc::make_mut(&mut chat.turns)[..10].iter_mut().map(Arc::make_mut) {
        turn.alternates[0].stamp_content_tokens(7, chat::hash("Priced long ago."));
    }
    set_context_size(&mut chat, &config, 180_000);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 512);
    for (per_message, first_kept) in [(None, 26_237), (Some(3), 25_090)] {
        let counts = ChatCounts::new(per_message);
        let snapshot = plan(&chat, &config, &counts);
        let kept = chat.turns[first_kept..].iter().map(|turn| turn.active().unwrap().content().to_owned());
        assert_eq!(
            selected_contents(&snapshot),
            [SYSTEM_PROMPT.to_owned()].into_iter().chain(kept).collect::<Vec<_>>()
        );
        let evicted = (message_id(&chat, 0), message_id(&chat, first_kept - 1));
        assert_eq!(snapshot.plan.rejected, [budget_run(evicted, first_kept, 70, EvictionStrategy::OldestFirst)]);
        assert_eq!((snapshot.preflight_passes, snapshot_count(&snapshot)), (0, None));
        let sent = snapshot.plan.selected.len();
        assert!(counts.items.get() < 3 * sent, "{} items counted to send {sent}", counts.items.get());
        assert!(counts.widest.get() < 2 * sent, "{} items rendered as one prompt to send {sent}", counts.widest.get());
        let stored = counts.stored.borrow();
        for item in snapshot.plan.selected_items().iter().filter(|item| item.kind == CandidateKind::ChatMessage) {
            let priced = (item.source_id.clone().unwrap(), item.content.len() as i64 / 5);
            assert!(stored.contains(&priced), "{priced:?} not stored");
        }
    }
}

const FILLER_TEMPLATES: [&str; 4] = ["Llama 2 Chat", "Mistral V1", "Mistral V2/V3", "Mistral V3 Tekken"];

const POST_PROCESSING: [&str; 5] = ["none", "merge_consecutive", "semi_strict", "strict", "single_user"];

const REPLY: &str = "The road climbs past the old mill, where the wheel still turns, and on toward the quiet village.";

fn turns_chat(config: &mut Config, provider: ProviderKey, template: &str, fixed: bool, turns: &[(char, &str)]) -> Chat {
    let mut chat = chat(config, provider, fixed.then_some(SYSTEM_PROMPT));
    let patch = settings_patch!(instruct_template: Some(Some(template.to_owned())));
    chat.update_settings(config, &patch).unwrap();
    chat.set_setting(config, Kind::Connection, "model", &json!("test/model-1")).unwrap();
    let examples = json!(["User: Any rooms?\nAssistant: One, upstairs.\nUser: Thanks."]);
    set_character(&mut chat, config, "example_messages", examples);
    if !fixed {
        set_character(&mut chat, config, "description", json!(""));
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
    let slack = estimator.front_slack(&mut snapshot);
    let mut totals = Vec::new();
    for index in [None].into_iter().chain(order.iter().rev().map(Some)) {
        if let Some(&index) = index {
            kept[index] = true;
        }
        snapshot.plan.selected = (0..kept.len()).filter(|&index| kept[index]).collect();
        totals.push(estimator.build_prompt_estimate(&snapshot).total);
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
            assert!(
                total >= highest - slack,
                "{label}: keeping {kept} costs {total}, past the slack of {slack} below {highest}"
            );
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
            let mut config = config(rows.clone());
            stage_context(&mut config, json!({"prompt_post_processing": mode}));
            let chat = turns_chat(&mut config, openrouter::KEY, "Raw role labels", *fixed, turns);
            check(&chat, &config, format!("{mode}, {label}"), false);
        }
        for template in ["Raw role labels"].into_iter().chain(FILLER_TEMPLATES) {
            let mut config = config(rows.clone());
            let chat = turns_chat(&mut config, koboldcpp::KEY, template, *fixed, turns);
            check(&chat, &config, format!("{template}, {label}"), true);
        }
    }
    assert_eq!(dipped, [true, true], "the front merge and the filler both lower the estimate somewhere");
}

fn assert_keeps_the_most_history_that_fits(chat: &mut Chat, config: &Config, label: &str) {
    let (totals, _) = kept_totals(chat, config);
    let budget = plan(chat, config, &NoCounts).budget.unwrap();
    let reserve = budget.context_size - budget.effective;
    for effective in totals.iter().take(40).flat_map(|&total| [total - 1, total]) {
        set_context_size(chat, config, effective + reserve);
        let snapshot = plan(chat, config, &NoCounts);
        let kept = selected_kinds(&snapshot).iter().filter(|&&kind| kind == CandidateKind::ChatMessage).count() - 1;
        let most = totals.iter().rposition(|&total| total <= effective).unwrap_or(0);
        assert_eq!(kept, most, "{label}: history kept within {effective}");
    }
}

#[test]
fn the_planner_keeps_exactly_the_most_history_that_fits() {
    let question = [('u', LAST_QUESTION)];
    let merges =
        [[('u', "Hi."), ('s', "Night falls."), ('a', "The fire crackles low.")].repeat(40), question.to_vec()].concat();
    for mode in POST_PROCESSING {
        let mut config = config(json!([]));
        stage_context(&mut config, json!({"prompt_post_processing": mode}));
        let mut chat = turns_chat(&mut config, openrouter::KEY, "Raw role labels", false, &merges);
        set_context_size(&mut chat, &config, 4096);
        assert_keeps_the_most_history_that_fits(&mut chat, &config, mode);
    }
    let long_replies = [[('u', "Ok."), ('a', REPLY)].repeat(60), question.to_vec()].concat();
    let short_replies = [[('u', "Ok."), ('a', "Go on.")].repeat(60), question.to_vec()].concat();
    for (template, turns) in [("Mistral V1", long_replies), ("Llama 2 Chat", short_replies)] {
        let mut config = baseline_config();
        let mut chat = turns_chat(&mut config, koboldcpp::KEY, template, true, &turns);
        set_context_size(&mut chat, &config, 4096);
        assert_keeps_the_most_history_that_fits(&mut chat, &config, template);
    }
}
