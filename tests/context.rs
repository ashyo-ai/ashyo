use std::fs;
use std::path::PathBuf;

use ashyo::chat::{Chat, HumanMessage, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Config, ConnectionPreset, Kind, Protocol, ProviderKey};
use ashyo::context::{
    Budget, COLD_START_ESTIMATOR_MARGIN, Calibration, Category, Collector, ESTIMATED_CONFIDENCE,
    Estimate, Estimator, Eviction, EvictionPolicy, EvictionStrategy, MEASURED_CONFIDENCE, Method,
    Origin, Overhead, OverviewKey, ParityDeltas, ParityKey, Provenance, ProviderCounts, Ratio,
    RequestType, Snapshot, TOKENIZED_CONFIDENCE, Tier, TreeNodeKind, Trigger, Unit,
    build_prompt_budget, build_prompt_overview, build_prompt_tree, collect_context_candidates,
    collect_context_item_groups, effective_context_size, ensure_chat_context_size,
    estimate_token_weight, estimator_margin, fetch_chat_connection_context_size,
    freeze_context_budget, measure_context_row_item_weight, measure_token_weight,
    sum_tokenized_context_items, update_chat_connection_context_size,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Role};
use ashyo::runtime::{Paths, Runtime};
use ashyo::tokenizer::{
    ModelSlugs, Vocabularies, select_tokenizer_vocabulary, shipped_tokenizers_dir,
};
use serde_json::{Map, Value, json};

const SYSTEM_PROMPT: &str =
    "You are a concise, imaginative storyteller.\nKeep replies under three sentences.";

const LLAMA: &str = "meta-llama/llama-3.1-8b-instruct";

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The shipped config with the default context template rendering the context `rows`,
/// untrimmed.
fn config(rows: Value) -> Config {
    let mut config = Config::default();
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"rows": rows, "trim_spaces": false})),
        )
        .unwrap();
    config
}

fn stage_instruct(config: &mut Config, values: Value) {
    config
        .update_item(Kind::InstructTemplate, "Raw role labels", &map(values))
        .unwrap();
}

/// A chat on `provider` with the system prompt overridden to `system_prompt`.
fn chat(config: &mut Config, provider: ProviderKey, system_prompt: &str) -> Chat {
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(provider)),
        system_prompt: Some(Some(system_prompt.to_owned())),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
    chat
}

/// An OpenRouter chat on `model`.
fn openrouter_chat(config: &mut Config, model: &str) -> Chat {
    let mut chat = chat(config, ProviderKey::Openrouter, "Be brief.");
    chat.set_setting(config, Kind::Connection, "model", &json!(model))
        .unwrap();
    chat
}

fn set_character(chat: &mut Chat, config: &Config, key: &str, value: Value) {
    chat.set_setting(config, Kind::Character, key, &value)
        .unwrap();
}

fn add_user_turn(chat: &mut Chat, content: &str) -> String {
    let message = HumanMessage::new(chat, content.to_owned());
    let turn = Turn::new(Message::Human(message));
    let id = turn.id.clone();
    chat.register_turn(turn);
    id
}

fn add_model_turn(chat: &mut Chat, content: &str) -> String {
    let mut message = ModelMessage::new(chat);
    message.content = content.to_owned();
    let turn = Turn::new(Message::Model(message));
    let id = turn.id.clone();
    chat.register_turn(turn);
    id
}

fn populate_standard_transcript(chat: &mut Chat) {
    add_user_turn(chat, "Hello there. How are you today?");
    add_model_turn(chat, "I'm doing well, thank you! How can I help?  \n");
    add_user_turn(
        chat,
        "Tell me a story about a naïve café — with an émoji 😀.",
    );
    add_model_turn(
        chat,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself.",
    );
}

fn populate_greeting_first_transcript(chat: &mut Chat) {
    add_model_turn(chat, "Welcome, traveler. The fire is warm.");
    add_user_turn(chat, "Thank you. May I sit?");
    add_model_turn(chat, "Of course. Rest your feet.");
}

fn candidates(chat: &Chat, config: &Config) -> Vec<Candidate> {
    let inputs = Inputs::freeze(chat, config).unwrap();
    collect_context_candidates(chat, config, &inputs, None).unwrap()
}

fn snapshot(chat: &Chat, config: &Config, request_type: RequestType) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    Snapshot::new(chat, config, inputs, None, request_type, None).unwrap()
}

fn vocabularies() -> Vocabularies {
    Vocabularies::new(shipped_tokenizers_dir())
}

/// A provider counting nothing itself.
struct NoCounts;

impl ProviderCounts for NoCounts {}

/// A provider whose backend counts every item as `item` tokens and the prompt as `prompt`.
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

/// A candidate of `kind` speaking as `system`, with no content.
fn item(kind: CandidateKind) -> Candidate {
    Candidate::new(kind, Role::System, String::new(), 0, Collector::Transcript)
}

fn item_with(kind: CandidateKind, participant: Option<&str>, parent: Option<&str>) -> Candidate {
    Candidate {
        participant: participant.map(str::to_owned),
        parent_id: parent.map(str::to_owned),
        ..item(kind)
    }
}

// Item kinds.

fn classify(kind: CandidateKind) -> (Category, Origin, Eviction) {
    let presentation = item(kind).presentation(None);
    (
        presentation.category,
        presentation.origin,
        presentation.eviction,
    )
}

#[test]
fn each_kind_has_its_category_origin_and_eviction() {
    use Category::*;
    use Eviction::*;
    let template = Origin::ContextTemplate;
    let history = Origin::ChatHistory;
    assert_eq!(
        classify(CandidateKind::SystemPrompt),
        (SystemPrompt, template, Never)
    );
    assert_eq!(
        classify(CandidateKind::Persona),
        (Injections, template, Never)
    );
    assert_eq!(
        classify(CandidateKind::CharacterDescription),
        (Injections, template, Never)
    );
    assert_eq!(
        classify(CandidateKind::CharacterPersonality),
        (Injections, template, Never)
    );
    assert_eq!(
        classify(CandidateKind::Scenario),
        (Injections, template, Never)
    );
    assert_eq!(
        classify(CandidateKind::CharacterExampleMessages),
        (Injections, template, Overflow)
    );
    assert_eq!(
        classify(CandidateKind::ChatMessage),
        (ChatHistory, history, Overflow)
    );
}

#[test]
fn an_undeclared_kind_degrades_to_the_fallback() {
    let presentation = item(CandidateKind::UserFillerMessage).presentation(None);
    assert_eq!(presentation.category, Category::Injections);
    assert_eq!(presentation.origin, Origin::ContextTemplate);
    assert_eq!(presentation.eviction, Eviction::Never);
    assert_eq!(presentation.header, "User Filler Message");
}

#[test]
fn the_registry_decides_what_the_planner_may_evict() {
    assert!(CandidateKind::ChatMessage.is_evictable());
    assert!(CandidateKind::CharacterExampleMessages.is_evictable());
    assert!(!CandidateKind::SystemPrompt.is_evictable());
    assert!(!CandidateKind::Persona.is_evictable());
    assert!(!CandidateKind::UserFillerMessage.is_evictable());
}

#[test]
fn a_chat_message_header_shows_its_turn_ordinal_and_participant() {
    let mut config = config(json!([{"section": "system_prompt"}]));
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    let turn = add_user_turn(&mut chat, "Hello.");
    let item = item_with(CandidateKind::ChatMessage, Some("Alice"), Some(&turn));
    assert_eq!(item.presentation(Some(&chat)).header, "Turn 1 · Alice");
    assert_eq!(item.presentation(None).header, "Turn · Alice");
}

#[test]
fn an_example_message_header_shows_its_participant() {
    let named = item_with(CandidateKind::CharacterExampleMessages, Some("User"), None);
    let anonymous = item(CandidateKind::CharacterExampleMessages);
    assert_eq!(named.header(None), "Character · Example Messages · User");
    assert_eq!(anonymous.header(None), "Character · Example Messages");
}

#[test]
fn groups_partition_items_by_category_in_declaration_order() {
    let items = [
        item(CandidateKind::ChatMessage),
        item(CandidateKind::SystemPrompt),
        item(CandidateKind::Scenario),
        item(CandidateKind::Persona),
        item(CandidateKind::ChatMessage),
    ];
    let groups = collect_context_item_groups(&items);
    let categories: Vec<Category> = groups.iter().map(|group| group.category).collect();
    assert_eq!(
        categories,
        [
            Category::SystemPrompt,
            Category::Injections,
            Category::ChatHistory
        ]
    );
    let counts: Vec<Option<usize>> = groups.iter().map(|group| group.count).collect();
    assert_eq!(counts, [None, Some(2), Some(2)]);
    let total: usize = groups.iter().map(|group| group.items.len()).sum();
    assert_eq!(total, items.len());
}

#[test]
fn group_children_follow_declaration_order() {
    let items = [
        item(CandidateKind::Persona),
        item(CandidateKind::Scenario),
        item(CandidateKind::CharacterDescription),
    ];
    let groups = collect_context_item_groups(&items);
    let kinds: Vec<CandidateKind> = groups[1].children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            CandidateKind::CharacterDescription,
            CandidateKind::Scenario,
            CandidateKind::Persona
        ]
    );
    assert!(groups[0].children.is_empty());
    assert!(groups[2].children.is_empty());
}

#[test]
fn an_undeclared_kind_joins_the_fallback_group() {
    let items = [
        item(CandidateKind::Persona),
        item(CandidateKind::UserFillerMessage),
    ];
    let groups = collect_context_item_groups(&items);
    assert_eq!(groups[1].count, Some(2));
    let kinds: Vec<CandidateKind> = groups[1].children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [CandidateKind::Persona, CandidateKind::UserFillerMessage]
    );
}

// Candidates.

fn examples_config() -> Config {
    config(json!([{"section": "system_prompt"}, {"section": "character"}]))
}

fn kinds(candidates: &[Candidate]) -> Vec<CandidateKind> {
    candidates.iter().map(|candidate| candidate.kind).collect()
}

fn examples(candidates: &[Candidate]) -> Vec<&Candidate> {
    candidates
        .iter()
        .filter(|candidate| candidate.kind == CandidateKind::CharacterExampleMessages)
        .collect()
}

#[test]
fn example_blocks_become_role_messages() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    let blocks = json!([
        "{{user}}: Hi there\nand another line\n{{char}}: Hello back",
        "{{user}}: Second block?"
    ]);
    set_character(&mut chat, &config, "example_messages", blocks);
    add_user_turn(&mut chat, "Hello.");
    let candidates = candidates(&chat, &config);
    let items = examples(&candidates);
    let roles: Vec<Role> = items.iter().map(|item| item.role).collect();
    assert_eq!(roles, [Role::User, Role::Assistant, Role::User]);
    let contents: Vec<&str> = items.iter().map(|item| item.content.as_str()).collect();
    assert_eq!(
        contents,
        ["Hi there\nand another line", "Hello back", "Second block?"]
    );
    let participants: Vec<Option<&str>> = items
        .iter()
        .map(|item| item.participant.as_deref())
        .collect();
    assert_eq!(
        participants,
        [Some("User"), Some("Assistant"), Some("User")]
    );
    let parents: Vec<Option<&str>> = items.iter().map(|item| item.parent_id.as_deref()).collect();
    assert_eq!(
        parents,
        [
            Some("example-block-0"),
            Some("example-block-0"),
            Some("example-block-1")
        ]
    );
    assert!(items.iter().all(|item| item.priority == -100));
    assert!(
        items
            .iter()
            .all(|item| item.provenance.collector == Collector::CharacterExampleMessages)
    );
}

#[test]
fn example_lines_before_the_first_marker_drop() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    let blocks = json!(["narration first\n{{user}}: A question"]);
    set_character(&mut chat, &config, "example_messages", blocks);
    let candidates = candidates(&chat, &config);
    let contents: Vec<&str> = examples(&candidates)
        .iter()
        .map(|item| item.content.as_str())
        .collect();
    assert_eq!(contents, ["A question"]);
}

#[test]
fn an_unattributed_example_block_is_a_system_item() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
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
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(&mut chat, &config, "personality", json!("Warm and wry."));
    set_character(
        &mut chat,
        &config,
        "scenario",
        json!("A rainy border town."),
    );
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["{{user}}: Hi?"]),
    );
    let user = add_user_turn(&mut chat, "Hello.");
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
    assert_eq!(message.parent_id.as_deref(), Some(user.as_str()));
    assert_eq!(message.content, "Hello.");
    assert_eq!(candidates[7].role, Role::Assistant);
    assert_eq!(candidates[7].participant.as_deref(), Some("Assistant"));
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.estimate == Estimate::default())
    );
    assert_default_provenance(&candidates);
}

/// Every candidate's provenance is its collector's default: always included, with no tier and
/// no dependencies.
fn assert_default_provenance(candidates: &[Candidate]) {
    for candidate in candidates {
        let provenance = &candidate.provenance;
        assert_eq!(provenance.trigger, Trigger::Always);
        assert_eq!(provenance.tier, None);
        assert!(provenance.dependencies.is_empty());
        assert_eq!(*provenance, Provenance::new(provenance.collector));
    }
}

#[test]
fn connection_test_candidates_have_the_default_provenance() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("context")
        .join("connection-test-provenance");
    let _ = fs::remove_dir_all(&root);
    let runtime = Runtime::prepare(Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("data").join("chats"),
        shipped_tokenizers_dir: shipped_tokenizers_dir(),
    })
    .unwrap();
    let id = runtime.create_chat(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Koboldcpp)),
        system_prompt: Some(Some(SYSTEM_PROMPT.to_owned())),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    let snapshot = runtime
        .adapter(&id)
        .unwrap()
        .connection_test_snapshot()
        .unwrap();
    let candidates = snapshot.plan.selected_items();
    let collectors: Vec<Collector> = candidates.iter().map(|c| c.provenance.collector).collect();
    assert_eq!(
        collectors,
        [Collector::SystemPrompt, Collector::ConnectionTest]
    );
    assert_default_provenance(&candidates);
}

#[test]
fn empty_disabled_and_skipped_items_are_left_out() {
    let mut config = config(json!([
        {"section": "system_prompt"},
        {"section": "persona", "enabled": false},
        {"section": "scenario"}
    ]));
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, "");
    let first = add_user_turn(&mut chat, "Hello.");
    let second = add_model_turn(&mut chat, "A reply.");
    add_user_turn(&mut chat, "More.");
    chat.disable_turn(&first).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let candidates = collect_context_candidates(&chat, &config, &inputs, Some(&second)).unwrap();
    assert_eq!(kinds(&candidates), [CandidateKind::ChatMessage]);
    assert_eq!(candidates[0].content, "More.");
}

#[test]
fn collected_content_is_formatted_as_the_context_template_sets() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "character"}]));
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"trim_spaces": true, "normalize_whitespace": true})),
        )
        .unwrap();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, "  Be\n\n\n\nbrief.  ");
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["  Narration.\n\n\n\nEnd.  "]),
    );
    let candidates = candidates(&chat, &config);
    assert_eq!(candidates[0].content, "Be\n\nbrief.");
    assert_eq!(examples(&candidates)[0].content, "Narration.\n\nEnd.");
}

#[test]
fn collected_items_present_their_eviction_header_and_origin() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["{{user}}: An example?"]),
    );
    add_user_turn(&mut chat, "Hello.");
    let candidates = candidates(&chat, &config);
    let present = |kind| {
        candidates
            .iter()
            .find(|candidate| candidate.kind == kind)
            .unwrap()
            .presentation(Some(&chat))
    };
    let example = present(CandidateKind::CharacterExampleMessages);
    let message = present(CandidateKind::ChatMessage);
    assert_eq!(example.eviction, Eviction::Overflow);
    assert_eq!(message.eviction, Eviction::Overflow);
    assert_eq!(
        present(CandidateKind::SystemPrompt).eviction,
        Eviction::Never
    );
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
    let body = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cards/v2.json"),
    )
    .unwrap();
    let name = config.import_character_card(&body).unwrap();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, "Stay in character.");
    let patch = SettingsPatch {
        character: Some(name),
        ..Default::default()
    };
    chat.update_settings(&mut config, &patch).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let prompt = inputs
        .render_text_completions_prompt(&candidates(&chat, &config), false)
        .unwrap();
    for present in [
        "About Nyx:",
        "A night-courier who knows every mountain pass. Nyx rides at dusk.",
        "Wry and watchful.",
        "User:\nAny rooms left?",
        "Assistant:\nOne, upstairs.",
        "Scenario: A rain-soaked border town at dusk.",
    ] {
        assert!(
            prompt.contains(present),
            "{present:?} missing from {prompt:?}"
        );
    }
    for absent in [
        "<START>",
        "{{user}}",
        "{{char}}",
        "Ignore the app system prompt.",
        "The high pass closes after first snow.",
    ] {
        assert!(!prompt.contains(absent), "{absent:?} in {prompt:?}");
    }
}

// Estimates.

#[test]
fn token_weight_prices_each_byte_by_its_class() {
    // A letter 1/4, a digit 2/3, a symbol 1/2, a space 1/4, and 2, 3, and 4 bytes at 1/6, 2/7,
    // and 1/2 each: 1/4 + 2/3 + 1/2 + 1/4 + 1/3 + 6/7 + 2 = 4 + 47/84.
    let weight = measure_token_weight("a1! é€😀");
    let estimate = estimate_token_weight(weight);
    assert_eq!(estimate.value, Some(5));
    assert_eq!(estimate.method, Method::ByteClasses);
    assert_eq!(estimate.confidence, ESTIMATED_CONFIDENCE);
    assert_eq!(
        measure_token_weight("aaaa") + measure_token_weight("aaaa"),
        measure_token_weight("aaaaaaaa")
    );
    assert_eq!(
        estimate_token_weight(measure_token_weight("aaaa")).value,
        Some(1)
    );
    assert_eq!(
        estimate_token_weight(measure_token_weight("")).value,
        Some(0)
    );
    let negative = measure_token_weight("a") - measure_token_weight("aaaaa");
    assert_eq!(estimate_token_weight(negative).value, Some(-1));
}

#[test]
fn estimates_carry_their_confidence_and_tier() {
    let counted = Estimate::measured(3, Method::Tokenizer);
    assert_eq!(counted.confidence, TOKENIZED_CONFIDENCE);
    assert_eq!(counted.tier(), Tier::Counted);
    assert_eq!(
        Estimate::measured(3, Method::Calibrated).confidence,
        TOKENIZED_CONFIDENCE
    );
    let measured = Estimate::measured(3, Method::TokenCount);
    assert_eq!(measured.confidence, MEASURED_CONFIDENCE);
    assert_eq!(measured.tier(), Tier::Measured);
    assert_eq!(
        Estimate::estimated(3, Method::FixedOverhead).tier(),
        Tier::Estimated
    );
    assert_eq!(Estimate::default().value, None);
    assert_eq!(Estimate::default().confidence, 0.0);
    assert_eq!(Tier::combine([]), Tier::Estimated);
    assert_eq!(
        Tier::combine([Tier::Measured, Tier::Counted]),
        Tier::Counted
    );
    assert_eq!(Tier::combine([Tier::Measured]), Tier::Measured);
    assert_eq!(
        Tier::combine([Tier::Counted, Tier::Estimated, Tier::Measured]),
        Tier::Estimated
    );
}

/// The byte-class weight of the snapshot's prompt summed from its parts, the story string, the
/// messages, and the generation prefix, each the items' weight plus the overhead beyond it.
fn measure_prompt_partition(snapshot: &Snapshot) -> ashyo::context::TokenWeight {
    let inputs = &snapshot.inputs;
    let instruct = inputs.instruct.as_ref().unwrap();
    let selected = snapshot.plan.selected_items();
    let items: Vec<&Candidate> = selected
        .iter()
        .filter(|item| !item.kind.is_context_row())
        .collect();
    let row_weight = (0..selected.len())
        .filter(|&index| selected[index].kind.is_context_row())
        .map(|index| measure_context_row_item_weight(inputs, &selected, index))
        .sum();
    let item_weight = items
        .iter()
        .map(|item| measure_token_weight(&instruct.render_message(inputs, item)))
        .sum();
    let story_string = instruct.render_story_string(inputs, &selected);
    let messages = instruct.render_messages(inputs, &items, false);
    let prefix = instruct.render_generation_prefix(inputs);
    item_weight
        + row_weight
        + (measure_token_weight(&story_string) - row_weight)
        + (measure_token_weight(&messages) - item_weight)
        + measure_token_weight(&prefix)
}

/// The byte-class estimate of `chat`'s prompt for `request_type` against its rendering: the
/// rendered prompt, how far the estimate's total is from its weight rounded up, and how many
/// entries were each rounded up.
fn reconcile(chat: &Chat, config: &Config, request_type: RequestType) -> (Snapshot, i64, i64) {
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let mut snapshot = snapshot(chat, config, request_type);
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let continuing = request_type == RequestType::CompletionContinue;
    let rendered = snapshot
        .inputs
        .render_text_completions_prompt(&snapshot.plan.selected_items(), continuing)
        .unwrap();
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let drift = (estimate.total
        - estimate_token_weight(measure_token_weight(&rendered))
            .value
            .unwrap())
    .abs();
    let nodes = (snapshot.plan.selected.len() + estimate.overhead.len()) as i64;
    (snapshot, drift, nodes)
}

/// The partition of `chat`'s prompt sums to its rendered weight, and the estimate's total is
/// within one token per entry of it.
fn check_partition(chat: &Chat, config: &Config) {
    let (snapshot, drift, nodes) = reconcile(chat, config, RequestType::Completion);
    let rendered = snapshot
        .inputs
        .render_text_completions_prompt(&snapshot.plan.selected_items(), false)
        .unwrap();
    assert_eq!(
        measure_prompt_partition(&snapshot),
        measure_token_weight(&rendered)
    );
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
}

fn standard_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    populate_standard_transcript(&mut chat);
    chat
}

fn baseline_config() -> Config {
    config(json!([{"section": "system_prompt"}]))
}

#[test]
fn the_estimate_partitions_the_baseline_prompt() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn continuing_drops_the_generation_prefix() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let (snapshot, drift, nodes) = reconcile(&chat, &config, RequestType::CompletionContinue);
    assert!(drift <= nodes, "drift {drift} over {nodes} entries");
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let overhead: Vec<Overhead> = estimator
        .estimate_overhead(&snapshot)
        .iter()
        .map(|&(name, _)| name)
        .collect();
    assert_eq!(overhead, [Overhead::StoryString, Overhead::FillerMessage]);
}

#[test]
fn the_estimate_partitions_wrapped_sequences() {
    let mut config = baseline_config();
    stage_instruct(&mut config, json!({"wrap_sequences_with_newlines": true}));
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_names_always_included() {
    let mut config = baseline_config();
    stage_instruct(&mut config, json!({"include_names": "always"}));
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_a_triggered_filler_message() {
    let mut config = baseline_config();
    stage_instruct(
        &mut config,
        json!({"user_filler_message": "Continue the story."}),
    );
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    populate_greeting_first_transcript(&mut chat);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_an_untriggered_filler_message() {
    let mut config = baseline_config();
    stage_instruct(
        &mut config,
        json!({"user_filler_message": "Continue the story."}),
    );
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_a_filler_message_in_an_empty_chat() {
    let mut config = baseline_config();
    stage_instruct(
        &mut config,
        json!({"user_filler_message": "Continue the story."}),
    );
    let chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_injection_rows() {
    let mut config = config(json!([
        {"section": "scenario", "prefix": "Scenario: "},
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}:\n"},
        {"section": "character", "prefix": "About {{char}}:\n"}
    ]));
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(
        &mut chat,
        &config,
        "personality",
        json!("Warm, wry, unhurried."),
    );
    set_character(
        &mut chat,
        &config,
        "scenario",
        json!("A rain-soaked border town at dusk."),
    );
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]),
    );
    populate_standard_transcript(&mut chat);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_disabled_rows() {
    let mut config = config(json!([
        {"section": "system_prompt", "enabled": false},
        {"section": "persona", "prefix": "Persona: ", "enabled": false},
        {"section": "character"}
    ]));
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_an_empty_system_prompt() {
    let mut config = baseline_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, "");
    populate_standard_transcript(&mut chat);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_a_turn_end_prefix() {
    let mut config = baseline_config();
    stage_instruct(
        &mut config,
        json!({"turn_end_assistant_prefix": "Assistant (final):\n"}),
    );
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

#[test]
fn the_estimate_partitions_a_system_in_the_user_format() {
    let mut config = baseline_config();
    stage_instruct(&mut config, json!({"system_uses_user_format": true}));
    let chat = standard_chat(&mut config);
    check_partition(&chat, &config);
}

// Estimator.

#[test]
fn a_row_item_is_priced_as_its_row_renders_it() {
    let mut config = config(json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "About {{user}}: "}
    ]));
    let chat = chat(&mut config, ProviderKey::Koboldcpp, "Be brief.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let candidates = &snapshot.plan.candidates;
    let weight = |text| estimate_token_weight(measure_token_weight(text));
    assert_eq!(candidates[0].estimate, weight("Be brief.\n"));
    assert_eq!(
        candidates[1].estimate,
        weight("About User: A curious human.")
    );
}

#[test]
fn a_row_item_no_row_renders_costs_nothing() {
    let mut config = config(json!([{"section": "persona"}]));
    let chat = chat(&mut config, ProviderKey::Koboldcpp, "Be brief.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let system = &snapshot.plan.candidates[0];
    assert_eq!(system.kind, CandidateKind::SystemPrompt);
    assert_eq!(system.estimate, Estimate::estimated(0, Method::ByteClasses));
}

#[test]
fn the_provider_count_is_the_first_rung() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let provider = StubCounts {
        item: Some(7),
        prompt: None,
    };
    let estimator = Estimator {
        provider: &provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    assert!(
        snapshot
            .plan
            .candidates
            .iter()
            .all(|item| item.estimate == Estimate::measured(7, Method::TokenCount))
    );
}

#[test]
fn a_shipped_vocabulary_counts_chat_completions_items() {
    let mut config = config(
        json!([{"section": "system_prompt"}, {"section": "persona", "prefix": "Persona: "}]),
    );
    let mut chat = openrouter_chat(&mut config, LLAMA);
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let vocabulary = vocabularies
        .get(
            select_tokenizer_vocabulary(ProviderKey::Openrouter, LLAMA, &ModelSlugs::default())
                .unwrap(),
        )
        .unwrap();
    let count = |text: &str| vocabulary.count(text).unwrap() as i64;
    let estimates: Vec<Estimate> = snapshot
        .plan
        .candidates
        .iter()
        .map(|c| c.estimate)
        .collect();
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

#[test]
fn a_model_without_a_vocabulary_falls_back_to_byte_classes() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1");
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let weight = |text| estimate_token_weight(measure_token_weight(text));
    let estimates: Vec<Estimate> = snapshot
        .plan
        .candidates
        .iter()
        .map(|c| c.estimate)
        .collect();
    assert_eq!(estimates, [weight("Be brief."), weight("Hello there.")]);
    estimator.measure_prompt_snapshot(&mut snapshot);
    assert_eq!(snapshot.measured_count, None);
}

#[test]
fn chat_completions_overhead_is_a_fixed_envelope_per_message() {
    let mut config = config(json!([{"section": "system_prompt"}, {"section": "persona"}]));
    let mut chat = openrouter_chat(&mut config, "test/model-1");
    add_user_turn(&mut chat, "Hello there.");
    add_user_turn(&mut chat, "Anyone?");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    assert_eq!(
        estimate.overhead,
        [(
            Overhead::MessageEnvelope,
            Estimate::estimated(12, Method::FixedOverhead)
        )]
    );
    assert_eq!(estimate.overhead_total, 12);
    assert_eq!(estimate.total, estimate.item_total + 12);
    assert_eq!(estimate.method, Method::Mixed);
    assert_eq!(estimate.confidence, ESTIMATED_CONFIDENCE);
}

#[test]
fn the_provider_count_measures_the_prompt() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let provider = StubCounts {
        item: None,
        prompt: Some((1234, Method::TokenCount)),
    };
    let estimator = Estimator {
        provider: &provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.measure_prompt_snapshot(&mut snapshot);
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate {
            unit: Unit::Tokens,
            value: Some(1234),
            method: Method::TokenCount,
            confidence: 1.0
        })
    );
}

#[test]
fn without_a_provider_count_the_tree_totals_the_estimate() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator.measure_prompt_snapshot(&mut snapshot);
    assert_eq!(snapshot.measured_count, None);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let tree = build_prompt_tree(&snapshot, &estimate);
    assert!(tree.total > 0);
    assert_eq!(tree.total, estimate.total);
    assert_eq!(tree.kind, TreeNodeKind::Root { description: None });
    assert_eq!(tree.tier, Tier::Estimated);
    assert_eq!(tree.method, Method::ByteClasses);
    let names: Vec<&TreeNodeKind> = tree.children.iter().map(|node| &node.kind).collect();
    assert_eq!(
        names,
        [
            &TreeNodeKind::Items,
            &TreeNodeKind::Overhead(Overhead::StoryString),
            &TreeNodeKind::Overhead(Overhead::FillerMessage),
            &TreeNodeKind::Overhead(Overhead::GenerationPrefix)
        ]
    );
    let items = &tree.children[0];
    assert_eq!(items.total, estimate.item_total);
    assert_eq!(items.children.len(), 5);
    assert_eq!(
        items.children[0].kind,
        TreeNodeKind::Item {
            index: 0,
            label: "System prompt".to_owned()
        }
    );
    assert_eq!(
        items.children[1].kind,
        TreeNodeKind::Item {
            index: 1,
            label: "User".to_owned()
        }
    );
}

#[test]
fn a_measured_count_is_reconciled_by_a_remainder() {
    let mut config = baseline_config();
    let chat = standard_chat(&mut config);
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let provider = StubCounts {
        item: None,
        prompt: Some((1234, Method::TokenCount)),
    };
    let estimator = Estimator {
        provider: &provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator.measure_prompt_snapshot(&mut snapshot);
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let tree = build_prompt_tree(&snapshot, &estimate);
    assert_eq!(tree.total, 1234);
    assert_eq!(tree.method, Method::TokenCount);
    assert_eq!(tree.tier, Tier::Measured);
    assert_eq!(tree.confidence, MEASURED_CONFIDENCE);
    let description = format!(
        "The backend counted 1234 tokens; the itemized entries sum to ≈{}.",
        estimate.total
    );
    assert_eq!(
        tree.kind,
        TreeNodeKind::Root {
            description: Some(description)
        }
    );
    let remainder = tree.children.last().unwrap();
    assert_eq!(remainder.kind, TreeNodeKind::Remainder);
    assert_eq!(remainder.total, 1234 - estimate.total);
    assert_eq!(remainder.method, Method::Remainder);
    assert_eq!(remainder.tier, Tier::Measured);

    let overview = build_prompt_overview(&snapshot, &estimate);
    assert_eq!(overview.total, 1234);
    assert_eq!(overview.tier, Tier::Measured);
    let sum: i64 = overview.categories.iter().map(|c| c.total).sum();
    assert_eq!(sum, 1234);
    assert_eq!(
        overview.categories[0].total,
        estimate.overhead_total + 1234 - estimate.total
    );

    snapshot.measured_count = Some(Estimate::measured(1000, Method::Tokenizer));
    let tree = build_prompt_tree(&snapshot, &estimate);
    assert_eq!(tree.tier, Tier::Counted);
    assert_eq!(
        tree.kind,
        TreeNodeKind::Root {
            description: Some(format!(
                "Ashyo counted 1000 tokens; the itemized entries sum to ≈{}.",
                estimate.total
            ))
        }
    );
}

#[test]
fn the_overview_totals_each_category_and_counts_injections() {
    let mut config = examples_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["{{user}}: An example?"]),
    );
    add_user_turn(&mut chat, "Hello.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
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
    let injections = &overview.categories[2];
    assert_eq!(injections.count, Some(2));
    let kinds: Vec<CandidateKind> = injections.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            CandidateKind::CharacterDescription,
            CandidateKind::CharacterExampleMessages
        ]
    );
    let children: i64 = injections.children.iter().map(|c| c.total).sum();
    assert_eq!(injections.total, children);
    assert_eq!(overview.categories[3].count, Some(1));
    assert_eq!(overview.categories[1].count, None);
    assert_eq!(overview.total, estimate.total);
    let sum: i64 = overview.categories.iter().map(|c| c.total).sum();
    assert_eq!(sum, estimate.total);
    assert_eq!(overview.tier, Tier::Estimated);
    assert_eq!(overview.categories[0].total, estimate.overhead_total);
}

// Calibration.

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
    let cheap = calibration
        .select_envelope_fit("m", &["cheap".to_owned()], 10)
        .unwrap();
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
    // Least squares through (1, 10), (2, 10), (3, 11): 28/3 plus 1/2 per message, which
    // misses the middle sample by 1/3 and predicts 40/3 for 8 messages.
    let ratio =
        |numerator: i64, denominator: i64| Ratio::from(numerator) / Ratio::from(denominator);
    assert_eq!(fit.envelope, ratio(1, 2));
    assert_eq!(fit.fixed, ratio(28, 3));
    assert_eq!(fit.residual, ratio(1, 3));
    assert_eq!(fit.predict(8), ratio(40, 3));
    assert_eq!(fit.predict(8).ceil(), 14);
}

/// A tokenized snapshot of an OpenRouter chat on the Llama 3 vocabulary.
fn tokenized_snapshot() -> Snapshot {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, LLAMA);
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = snapshot(&chat, &config, RequestType::Completion);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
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
    assert_eq!(
        envelope.samples,
        [ashyo::context::Sample {
            messages: 2,
            overhead: 18
        }]
    );
    assert_eq!(calibration.select_prompt_envelope_fit(&snapshot, &[]), None);
    calibration.record_envelope_sample(LLAMA, "Alpha", 4, 26);
    let fit = calibration
        .select_prompt_envelope_fit(&snapshot, &[])
        .unwrap();
    assert_eq!(fit.envelope, Ratio::from(4));
    assert_eq!(fit.fixed, Ratio::from(10));
    assert_eq!(
        calibration.select_prompt_envelope_fit(&snapshot, &["Beta".to_owned()]),
        None
    );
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

/// A provider pricing the envelope from a calibrated fit.
struct CalibratedCounts<'a> {
    calibration: &'a Calibration,
}

impl ProviderCounts for CalibratedCounts<'_> {
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        let fit = self.calibration.select_prompt_envelope_fit(snapshot, &[])?;
        let messages = Ratio::from(snapshot.plan.selected.len() as i64);
        let envelope = (fit.envelope * messages).ceil();
        Some(vec![(
            Overhead::MessageEnvelope,
            Estimate::measured(envelope, Method::Calibrated),
        )])
    }
}

#[test]
fn the_provider_prices_the_overhead_first() {
    let snapshot = tokenized_snapshot();
    let mut calibration = Calibration::default();
    let vocabularies = vocabularies();
    let provider = CalibratedCounts {
        calibration: &calibration,
    };
    let estimator = Estimator {
        provider: &provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let overhead = estimator.build_prompt_estimate(&snapshot).overhead;
    assert_eq!(overhead[0].1.method, Method::FixedOverhead);
    calibration.record_envelope_sample(LLAMA, "Alpha", 2, 20);
    calibration.record_envelope_sample(LLAMA, "Alpha", 4, 30);
    let provider = CalibratedCounts {
        calibration: &calibration,
    };
    let estimator = Estimator {
        provider: &provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let estimate = estimator.build_prompt_estimate(&snapshot);
    assert_eq!(
        estimate.overhead,
        [(
            Overhead::MessageEnvelope,
            Estimate::measured(10, Method::Calibrated)
        )]
    );
    assert_eq!(estimate.method, Method::Mixed);
    assert_eq!(estimate.confidence, TOKENIZED_CONFIDENCE);
    let tree = build_prompt_tree(&snapshot, &estimate);
    assert_eq!(tree.tier, Tier::Counted);
}

// Candidate sources.

#[test]
fn each_candidate_names_its_source() {
    let mut config = config(json!([{"section": "persona"}, {"section": "character"}]));
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(
        &mut chat,
        &config,
        "example_messages",
        json!(["{{user}}: Hi.\n{{char}}: Hello."]),
    );
    add_user_turn(&mut chat, "Hello there.");
    let message = chat.turns[0].active().unwrap().id().to_owned();
    let sources: Vec<(CandidateKind, Option<String>)> = candidates(&chat, &config)
        .into_iter()
        .map(|item| (item.kind, item.source_id))
        .collect();
    let named = |kind, source: &str| (kind, Some(source.to_owned()));
    assert_eq!(
        sources,
        [
            named(CandidateKind::SystemPrompt, &chat.id),
            named(CandidateKind::Persona, "User"),
            named(CandidateKind::CharacterDescription, "Assistant"),
            named(CandidateKind::CharacterExampleMessages, "Assistant"),
            named(CandidateKind::CharacterExampleMessages, "Assistant"),
            named(CandidateKind::ChatMessage, &message),
        ]
    );
}

// Context budget.

fn set_context_size(chat: &mut Chat, config: &Config, size: i64) {
    chat.set_setting(config, Kind::Connection, "context_size", &json!(size))
        .unwrap();
}

fn set_max_tokens(chat: &mut Chat, config: &Config, kind: Kind, tokens: i64) {
    chat.set_setting(config, kind, "max_tokens", &json!(tokens))
        .unwrap();
}

fn capture_budget(chat: &Chat, config: &Config, parity: &ParityDeltas) -> Option<Budget> {
    let inputs = Inputs::freeze(chat, config).unwrap();
    freeze_context_budget(chat, config, &inputs, parity).unwrap()
}

fn measure_budget(budget: Option<Budget>) -> Option<(i64, i64, i64, i64)> {
    budget.map(|budget| {
        (
            budget.context_size,
            budget.generation_reserve,
            budget.margin,
            budget.effective,
        )
    })
}

/// A koboldcpp chat with one user turn.
fn greeting_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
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
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &parity)),
        Some((4096, 1024, 0, 3072))
    );
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &parity)),
        Some((4096, 256, 0, 3840))
    );
}

#[test]
fn the_margin_is_the_cold_start_value_on_the_estimate_path() {
    let mut config = baseline_config();
    let mut chat = openrouter_chat(&mut config, "test/model-1");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    set_context_size(&mut chat, &config, 32768);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 2048);
    assert_eq!(
        estimator_margin(ProviderKey::Openrouter, Protocol::ChatCompletions),
        COLD_START_ESTIMATOR_MARGIN
    );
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
            provider: ProviderKey::Koboldcpp,
            protocol: Protocol::TextCompletions,
            model: None,
            instruct_template: Some("Raw role labels".to_owned()),
        }
    );
    let mut parity = ParityDeltas::default();
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &parity)),
        Some((4096, 256, 0, 3840))
    );
    parity.record(&inputs, 2);
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &parity)),
        Some((4096, 256, 2, 3838))
    );
}

#[test]
fn an_over_count_clamps_the_margin_to_zero() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    set_context_size(&mut chat, &config, 4096);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    let mut parity = ParityDeltas::default();
    parity.record(&Inputs::freeze(&chat, &config).unwrap(), -3);
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &parity)),
        Some((4096, 256, 0, 3840))
    );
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
    assert_eq!(
        measure_budget(capture_budget(&chat, &config, &ParityDeltas::default())),
        Some((100, 256, 0, -156))
    );
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let snapshot =
        plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, false).unwrap();
    let estimate = estimator.build_prompt_estimate(&snapshot);
    let budget = build_prompt_budget(&snapshot, &estimate).unwrap();
    assert!(budget.over);
    assert_eq!(budget.budget.effective, -156);
    assert!(budget.remaining < 0);
    assert_eq!(budget.used, build_prompt_tree(&snapshot, &estimate).total);
}

#[test]
fn a_measured_count_is_what_the_prompt_uses() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    let counts = StubCounts {
        item: None,
        prompt: Some((1234, Method::TokenCount)),
    };
    let unbudgeted =
        plan_snapshot(&chat, &config, &counts, RequestType::Completion, false).unwrap();
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &counts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let estimate = estimator.build_prompt_estimate(&unbudgeted);
    assert_eq!(build_prompt_budget(&unbudgeted, &estimate), None);
    set_context_size(&mut chat, &config, 4096);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 256);
    let snapshot = plan_snapshot(&chat, &config, &counts, RequestType::Completion, false).unwrap();
    let budget = build_prompt_budget(&snapshot, &estimate).unwrap();
    assert_eq!(
        (budget.used, budget.remaining, budget.over),
        (1234, 2606, false)
    );
}

#[test]
fn the_connection_exposes_the_context_size_alone() {
    let config = Config::default();
    for (key, exposed) in [
        (ProviderKey::Koboldcpp, ["address"]),
        (ProviderKey::Openrouter, ["model"]),
    ] {
        let provider = config.provider(key);
        let persists = |field| ConnectionPreset::persists(field, provider);
        assert!(persists("context_size"));
        assert!(!persists("context_buffer"));
        assert!(persists(exposed[0]));
    }
    let persists = |field, key| ConnectionPreset::persists(field, config.provider(key));
    assert!(!persists("model", ProviderKey::Koboldcpp));
    assert!(!persists("address", ProviderKey::Openrouter));
}

/// A provider whose backend reports `size` as the model's context window.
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
fn a_set_context_size_is_refetched_only_when_it_auto_updates() {
    let mut config = baseline_config();
    let mut chat = greeting_chat(&mut config);
    set_context_size(&mut chat, &config, 2048);
    let reported = ReportedSize(Some(8192));
    assert_eq!(
        fetch_chat_connection_context_size(&chat, &config, &reported),
        None
    );
    update_chat_connection_context_size(&mut chat, &config, &reported).unwrap();
    assert_eq!(effective_context_size(&chat, &config).unwrap(), Some(2048));
    chat.set_setting(
        &config,
        Kind::Connection,
        "context_size_auto_update",
        &json!(true),
    )
    .unwrap();
    update_chat_connection_context_size(&mut chat, &config, &reported).unwrap();
    assert_eq!(effective_context_size(&chat, &config).unwrap(), Some(8192));
}

// Planning.

/// A snapshot of `chat` frozen and planned as a generation plans it: its inputs and budget, its
/// candidates estimated, then planned with `provider` counting.
fn plan_snapshot(
    chat: &Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
    request_type: RequestType,
    overflow_retry: bool,
) -> ashyo::chat::Result<Snapshot> {
    let inputs = Inputs::freeze(chat, config)?;
    let budget = freeze_context_budget(chat, config, &inputs, &ParityDeltas::default())?;
    let mut snapshot = Snapshot::new(chat, config, inputs, budget, request_type, None)?;
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator.plan_prompt_snapshot(&mut snapshot, overflow_retry)?;
    Ok(snapshot)
}

fn plan(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> Snapshot {
    plan_snapshot(chat, config, provider, RequestType::Completion, false).unwrap()
}

fn plan_failure_message(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> String {
    match plan_snapshot(chat, config, provider, RequestType::Completion, false) {
        Ok(_) => "<no error>".to_owned(),
        Err(error) => error.to_string(),
    }
}

/// A backend counting the prompt as `count` tokens.
fn prompt_count(count: i64) -> StubCounts {
    StubCounts {
        item: None,
        prompt: Some((count, Method::TokenCount)),
    }
}

/// A vocabulary counting the prompt as `count` tokens.
fn tokenizer_count(count: i64) -> StubCounts {
    StubCounts {
        item: None,
        prompt: Some((count, Method::Tokenizer)),
    }
}

/// A backend counting a token per so many characters of the rendered text-completions prompt,
/// rounded up.
struct DenseCounts(i64);

impl ProviderCounts for DenseCounts {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let continuing = snapshot.request_type == RequestType::CompletionContinue;
        let prompt = snapshot
            .inputs
            .render_text_completions_prompt(&snapshot.plan.selected_items(), continuing)?;
        let characters = prompt.chars().count() as i64;
        Some((-(-characters).div_euclid(self.0), Method::TokenCount))
    }
}

fn populate_long_transcript(chat: &mut Chat, pairs: usize) {
    for index in 1..=pairs {
        add_user_turn(
            chat,
            &format!("Question {index} about the road past the old mill."),
        );
        add_model_turn(
            chat,
            &format!("Answer {index}: it climbs toward the quiet village."),
        );
    }
    add_user_turn(chat, "And what lies beyond the village?");
}

const LAST_QUESTION: &str = "And what lies beyond the village?";

/// A koboldcpp chat of six question and answer pairs and a last question, with `context_size`
/// and a reserve of 1024 tokens.
fn long_chat(config: &mut Config, context_size: Option<i64>) -> Chat {
    let mut chat = chat(config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    populate_long_transcript(&mut chat, 6);
    if let Some(size) = context_size {
        set_context_size(&mut chat, config, size);
    }
    set_max_tokens(&mut chat, config, Kind::TextCompletions, 1024);
    chat
}

/// An OpenRouter chat on a model without a vocabulary, of six question and answer pairs and a
/// last question.
fn long_openrouter_chat(config: &mut Config) -> Chat {
    let mut chat = chat(config, ProviderKey::Openrouter, SYSTEM_PROMPT);
    chat.set_setting(config, Kind::Connection, "model", &json!("test/model-1"))
        .unwrap();
    populate_long_transcript(&mut chat, 6);
    chat
}

fn selected_contents(snapshot: &Snapshot) -> Vec<String> {
    snapshot
        .plan
        .selected_items()
        .into_iter()
        .map(|item| item.content)
        .collect()
}

fn selected_kinds(snapshot: &Snapshot) -> Vec<CandidateKind> {
    snapshot
        .plan
        .selected_items()
        .into_iter()
        .map(|item| item.kind)
        .collect()
}

fn rejection_strategies(snapshot: &Snapshot) -> Vec<EvictionStrategy> {
    snapshot
        .plan
        .rejected
        .iter()
        .map(|run| run.strategy)
        .collect()
}

fn snapshot_count(snapshot: &Snapshot) -> Option<i64> {
    snapshot.measured_count.and_then(|count| count.value)
}

/// The estimated total of `chat`'s whole prompt.
fn estimate_total(chat: &Chat, config: &Config) -> i64 {
    let snapshot = plan(chat, config, &NoCounts);
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.build_prompt_estimate(&snapshot).total
}

/// Whether each selected candidate a row renders is estimated as the rows render it among the
/// selected ones.
fn row_item_estimates_current(snapshot: &Snapshot) -> bool {
    let selected = snapshot.plan.selected_items();
    (0..selected.len())
        .filter(|&index| selected[index].kind.is_context_row())
        .all(|index| {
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
    let chat = long_chat(&mut config, Some(1030));
    let snapshot = plan(&chat, &config, &NoCounts);
    assert_eq!(
        selected_kinds(&snapshot),
        [CandidateKind::SystemPrompt, CandidateKind::ChatMessage]
    );
    assert_eq!(selected_contents(&snapshot), [SYSTEM_PROMPT, LAST_QUESTION]);
}

#[test]
fn eviction_pins_the_continued_message() {
    let mut config = baseline_config();
    let mut chat = long_chat(&mut config, Some(1030));
    add_model_turn(&mut chat, "The road runs on beyond the village.");
    let snapshot = plan_snapshot(
        &chat,
        &config,
        &NoCounts,
        RequestType::CompletionContinue,
        false,
    )
    .unwrap();
    assert_eq!(
        selected_kinds(&snapshot),
        [
            CandidateKind::SystemPrompt,
            CandidateKind::ChatMessage,
            CandidateKind::ChatMessage
        ]
    );
    assert_eq!(
        selected_contents(&snapshot),
        [
            SYSTEM_PROMPT,
            LAST_QUESTION,
            "The road runs on beyond the village."
        ]
    );
}

#[test]
fn the_rejected_record_one_contiguous_range() {
    let mut config = baseline_config();
    let chat = long_chat(&mut config, Some(1030));
    let first = chat.turns[0].active().unwrap().id().to_owned();
    let last = chat.turns[11].active().unwrap().id().to_owned();
    let snapshot = plan(&chat, &config, &NoCounts);
    let [run] = snapshot.plan.rejected.as_slice() else {
        panic!("one run expected: {:?}", snapshot.plan.rejected);
    };
    assert_eq!(run.first_source_id, Some(first));
    assert_eq!(run.last_source_id, Some(last));
    assert_eq!(run.count, 12);
    assert!(run.estimate_sum > 0);
    assert_eq!(run.strategy, EvictionStrategy::OldestFirst);
}

#[test]
fn the_rejected_split_a_run_around_the_pinned_message() {
    let mut config = baseline_config();
    let mut chat = chat(&mut config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    populate_standard_transcript(&mut chat);
    set_context_size(&mut chat, &config, 1030);
    set_max_tokens(&mut chat, &config, Kind::TextCompletions, 1024);
    let snapshot = plan(&chat, &config, &NoCounts);
    let counts: Vec<usize> = snapshot.plan.rejected.iter().map(|run| run.count).collect();
    assert_eq!(counts, [2, 1]);
    assert_eq!(
        selected_contents(&snapshot),
        [
            SYSTEM_PROMPT,
            "Tell me a story about a naïve café — with an émoji 😀."
        ]
    );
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
    assert_eq!(
        plan_failure_message(&chat, &config, &tokenizer_count(500)),
        "<no error>"
    );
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
    assert_eq!(
        plan_failure_message(&chat, &config, &NoCounts),
        "<no error>"
    );
}

#[test]
fn an_overflow_retry_evicts_one_margin_deeper() {
    let mut config = baseline_config();
    let mut chat = long_openrouter_chat(&mut config);
    set_max_tokens(&mut chat, &config, Kind::ChatCompletions, 1024);
    let total = estimate_total(&chat, &config);
    set_context_size(&mut chat, &config, total + 1024 + 500 + 250);
    let normal = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, false).unwrap();
    let retry = plan_snapshot(&chat, &config, &NoCounts, RequestType::Completion, true).unwrap();
    assert!(normal.plan.rejected.is_empty());
    assert!(!retry.plan.rejected.is_empty());
}

/// A koboldcpp chat whose rows render the system prompt and the character, with the character's
/// example `block`, four question and answer pairs, and a last question, its context size
/// `short` tokens short of the whole prompt and a reserve of 1024 tokens.
fn example_chat(config: &mut Config, block: &str, short: i64) -> Chat {
    let mut chat = chat(config, ProviderKey::Koboldcpp, SYSTEM_PROMPT);
    set_character(&mut chat, config, "example_messages", json!([block]));
    populate_long_transcript(&mut chat, 4);
    set_max_tokens(&mut chat, config, Kind::TextCompletions, 1024);
    let total = estimate_total(&chat, config);
    set_context_size(&mut chat, config, total + 1024 - short);
    chat
}

fn character_config() -> Config {
    config(json!([{"section": "system_prompt"}, {"section": "character"}]))
}

#[test]
fn example_messages_drop_before_messages() {
    let mut config = character_config();
    let chat = example_chat(
        &mut config,
        "User: Any rooms left?\nAssistant: One, upstairs, with a window over the pass. It \
         creaks in the wind, but the stove is good and the blankets are thick. Take it before \
         the caravan arrives and the common room fills with wet coats and louder voices.",
        20,
    );
    let snapshot = plan(&chat, &config, &NoCounts);
    let kinds = selected_kinds(&snapshot);
    assert!(!kinds.contains(&CandidateKind::CharacterExampleMessages));
    assert!(kinds.contains(&CandidateKind::CharacterDescription));
    let messages = kinds
        .iter()
        .filter(|&&kind| kind == CandidateKind::ChatMessage)
        .count();
    assert_eq!(messages, 9);
    assert_eq!(
        rejection_strategies(&snapshot),
        [EvictionStrategy::Priority]
    );
    let [run] = snapshot.plan.rejected.as_slice() else {
        panic!("one run expected: {:?}", snapshot.plan.rejected);
    };
    assert_eq!(run.count, 2);
    assert_eq!(run.first_source_id.as_deref(), Some("Assistant"));
    assert!(row_item_estimates_current(&snapshot));
}

#[test]
fn messages_follow_once_examples_are_gone() {
    let mut config = character_config();
    let chat = example_chat(
        &mut config,
        "User: Hello?  Assistant: Come in out of the rain.",
        100,
    );
    let snapshot = plan(&chat, &config, &NoCounts);
    let kinds = selected_kinds(&snapshot);
    assert!(!kinds.contains(&CandidateKind::CharacterExampleMessages));
    let messages = kinds
        .iter()
        .filter(|&&kind| kind == CandidateKind::ChatMessage)
        .count();
    assert!(messages < 9);
    assert!(
        !selected_contents(&snapshot)
            .contains(&"Question 1 about the road past the old mill.".to_owned())
    );
    assert_eq!(
        rejection_strategies(&snapshot),
        [EvictionStrategy::Priority, EvictionStrategy::OldestFirst]
    );
    assert!(
        snapshot
            .plan
            .rejected
            .iter()
            .all(|run| run.policy == EvictionPolicy::Budget)
    );
    assert!(row_item_estimates_current(&snapshot));
}
