use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ashyo::config::ProviderKey::{Koboldcpp, Openrouter};
use ashyo::runtime::{Paths, Runtime};
use ashyo::tokenizer::{
    AddedToken, Error, ModelSlugs, Vocabularies, canonicalize_model_name,
    find_canonical_vocabulary, resolve_tokenizer_file, select_tokenizer_vocabulary,
    shipped_tokenizers_dir,
};
use serde_json::{Value, json};

/// A fresh, empty directory under a scratch root.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("tokenizer")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tokenizers")
        .join(format!("{name}.json"))
}

fn fixture(name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(fixture_path(name)).unwrap()).unwrap()
}

/// Copy the fixture `name` into `dir` as the vocabulary `name`.
fn stage(dir: &Path, name: &str) {
    fs::copy(fixture_path(name), dir.join(format!("{name}.json"))).unwrap();
}

/// Write `value` into `dir` as the vocabulary `name`.
fn stage_value(dir: &Path, name: &str, value: &Value) {
    fs::write(dir.join(format!("{name}.json")), value.to_string()).unwrap();
}

/// Vocabularies over a fresh override directory with `fixtures` staged, and the shipped set.
fn vocabularies(test: &str, fixtures: &[&str]) -> (PathBuf, Vocabularies) {
    let dir = scratch(test);
    for name in fixtures {
        stage(&dir, name);
    }
    let vocabularies = Vocabularies::new(dir.clone(), shipped_tokenizers_dir());
    (dir, vocabularies)
}

fn reason(vocabularies: &Vocabularies, name: &str) -> String {
    match vocabularies.get(name).unwrap_err() {
        Error::Rejected { vocabulary, reason } => {
            assert_eq!(vocabulary, name);
            reason
        }
        error => panic!("not a rejection: {error}"),
    }
}

// Selection.

#[test]
fn the_canonical_table_maps_generations_to_vocabularies() {
    assert_eq!(find_canonical_vocabulary("gemma-3"), Some("gemma3"));
    assert_eq!(find_canonical_vocabulary("gemini-2"), Some("gemma3"));
    assert_eq!(find_canonical_vocabulary("gemini-1"), Some("gemma1"));
    assert_eq!(find_canonical_vocabulary("llama-2"), Some("llama1"));
    assert_eq!(find_canonical_vocabulary("qwen-3"), Some("qwen1.5"));
    assert_eq!(find_canonical_vocabulary("qwen-3.7"), Some("qwen3.5"));
    assert_eq!(find_canonical_vocabulary("o3"), Some("gpt-oss"));
    assert_eq!(
        find_canonical_vocabulary("mistral-large-2411"),
        Some("mistral")
    );
    assert_eq!(
        find_canonical_vocabulary("mistral-large-2512"),
        Some("mistral-tekken")
    );
    assert_eq!(find_canonical_vocabulary("nerdstash-2"), Some("nerdstash2"));
    assert_eq!(find_canonical_vocabulary("gemini-4"), None);
    assert_eq!(find_canonical_vocabulary("claude"), None);
    assert_eq!(find_canonical_vocabulary(""), None);
}

#[test]
fn every_canonical_vocabulary_is_shipped() {
    let names = [
        "codestral",
        "command-a",
        "command-r",
        "deepseek-3",
        "gemini-1",
        "gemma-3",
        "glm-4",
        "glm-5",
        "gpt-oss",
        "kimi-k2",
        "llama-1",
        "llama-3",
        "llama-4",
        "mistral-7b",
        "nerdstash-1",
        "nerdstash-2",
        "qwen-1.5",
        "qwen-3.5",
    ];
    let mut vocabularies: Vec<_> = names
        .iter()
        .map(|name| find_canonical_vocabulary(name).unwrap())
        .collect();
    vocabularies.sort_unstable();
    vocabularies.dedup();
    assert_eq!(vocabularies.len(), 18);
    for name in vocabularies {
        assert!(
            shipped_tokenizers_dir()
                .join(format!("{name}.json"))
                .is_file(),
            "{name}"
        );
    }
}

#[test]
fn openrouter_exceptions_canonicalize_inspected_models() {
    let canonical = |model| canonicalize_model_name(Openrouter, model, &ModelSlugs::default());
    assert_eq!(canonical("thedrummer/rocinante-12b"), Some("mistral-nemo"));
    assert_eq!(canonical("microsoft/wizardlm-2-8x22b"), Some("mixtral"));
    assert_eq!(
        canonical("deepseek/deepseek-r1-distill-llama-70b"),
        Some("llama-3")
    );
    assert_eq!(canonical("gryphe/mythomax-l2-13b"), Some("llama-2"));
    assert_eq!(canonical("mancer/weaver"), Some("llama-2"));
    assert_eq!(
        select_tokenizer_vocabulary(
            Openrouter,
            "thedrummer/rocinante-12b",
            &ModelSlugs::default()
        ),
        Some("mistral-tekken")
    );
}

#[test]
fn openrouter_fragments_parse_publisher_generations() {
    let canonical = |model| canonicalize_model_name(Openrouter, model, &ModelSlugs::default());
    assert_eq!(
        canonical("meta-llama/llama-3.1-8b-instruct"),
        Some("llama-3")
    );
    assert_eq!(canonical("google/gemma-4-31b-it:free"), Some("gemma-4"));
    assert_eq!(canonical("google/gemini-2.5-flash"), Some("gemini-2"));
    assert_eq!(canonical("openai/gpt-5.4-mini:batch"), Some("gpt-5"));
    assert_eq!(canonical("openai/o3-mini-high"), Some("o3"));
    assert_eq!(canonical("mistralai/ministral-8b-2512"), Some("ministral"));
    assert_eq!(
        canonical("mistralai/mixtral-8x22b-instruct"),
        Some("mixtral")
    );
    assert_eq!(canonical("z-ai/glm-5.2"), Some("glm-5"));
    assert_eq!(canonical("qwen/qwen3.6-35b-a3b"), Some("qwen-3.6"));
    assert_eq!(canonical("moonshotai/kimi-k2.7-code"), Some("kimi-k2"));
}

#[test]
fn openrouter_model_ids_are_lowercased() {
    assert_eq!(
        canonicalize_model_name(
            Openrouter,
            "Meta-Llama/Llama-3.1-8B-Instruct",
            &ModelSlugs::default()
        ),
        Some("llama-3")
    );
}

#[test]
fn the_longest_openrouter_fragment_wins() {
    let canonical = |model| canonicalize_model_name(Openrouter, model, &ModelSlugs::default());
    assert_eq!(canonical("openai/gpt-4o-mini"), Some("gpt-4o"));
    assert_eq!(canonical("openai/gpt-4.1-nano"), Some("gpt-4.1"));
    assert_eq!(canonical("openai/gpt-4-turbo"), Some("gpt-4"));
    assert_eq!(canonical("cohere/command-r7b-12-2024"), Some("command-r7b"));
    assert_eq!(
        canonical("cohere/command-r-plus-08-2024"),
        Some("command-r")
    );
    assert_eq!(canonical("qwen/qwen3.5-27b"), Some("qwen-3.5"));
    assert_eq!(canonical("qwen/qwen3-coder-next"), Some("qwen-3"));
}

#[test]
fn unmapped_models_canonicalize_to_nothing() {
    let canonical = |model| canonicalize_model_name(Openrouter, model, &ModelSlugs::default());
    assert_eq!(canonical("openrouter/auto"), None);
    assert_eq!(canonical("openrouter/free"), None);
    assert_eq!(canonical("anthropic/claude-sonnet-5"), None);
    assert_eq!(canonical("x-ai/grok-4.5"), None);
    assert_eq!(canonical("~moonshotai/kimi-latest"), None);
    assert_eq!(canonical("mistralai/mistral-large"), None);
    assert_eq!(canonical(""), None);
    assert_eq!(canonical(":free"), None);
    assert_eq!(
        select_tokenizer_vocabulary(
            Koboldcpp,
            "meta-llama/llama-3.1-8b-instruct",
            &ModelSlugs::default()
        ),
        None
    );
}

// Resolution.

#[test]
fn the_override_rung_shadows_the_shipped_vocabularies() {
    let dir = scratch("resolution");
    let shipped = shipped_tokenizers_dir();
    let file = resolve_tokenizer_file(&dir, &shipped, "llama1").unwrap();
    assert_eq!(file, shipped.join("llama1.json"));
    assert!(file.ends_with("data/tokenizers/llama1.json"));
    assert_eq!(
        resolve_tokenizer_file(&dir, &shipped, "no-such-vocabulary"),
        None
    );
    let target = dir.join("llama1.json");
    fs::copy(fixture_path("byte-level"), &target).unwrap();
    assert_eq!(
        resolve_tokenizer_file(&dir, &shipped, "llama1"),
        Some(target)
    );
}

#[test]
fn the_runtime_resolves_through_its_tokenizers_directory() {
    let root = scratch("runtime");
    let paths = Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        tokenizers_dir: root.join("data").join("ashyo").join("tokenizers"),
        shipped_tokenizers_dir: shipped_tokenizers_dir(),
    };
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    fs::copy(
        fixture_path("byte-level"),
        paths.tokenizers_dir.join("llama1.json"),
    )
    .unwrap();
    let vocabulary = runtime.vocabulary("llama1").unwrap();
    assert_eq!(vocabulary.encode("ab c").unwrap(), [3, 5, 2]);
}

// Loading.

#[test]
fn a_vocabulary_reads_its_added_tokens() {
    let (_, vocabularies) = vocabularies("added-tokens", &["byte-level"]);
    let vocabulary = vocabularies.get("byte-level").unwrap();
    assert_eq!(vocabulary.name(), "byte-level");
    let token = |id: u32, content: &str| AddedToken {
        id,
        content: content.to_owned(),
        special: true,
        normalized: false,
        left_strip: false,
        right_strip: false,
        single_word: false,
    };
    assert_eq!(
        vocabulary.added_tokens(),
        [token(6, "<|start|>"), token(7, "<|end|>")]
    );
    assert!(vocabulary.template_overhead_ids().is_empty());
}

#[test]
fn a_missing_file_is_rejected() {
    let (_, vocabularies) = vocabularies("absent", &[]);
    assert_eq!(
        reason(&vocabularies, "byte-level"),
        "No vocabulary file found."
    );
}

#[test]
fn malformed_json_is_rejected() {
    let (_, vocabularies) = vocabularies("malformed", &["malformed"]);
    assert!(reason(&vocabularies, "malformed").starts_with("Unreadable vocabulary file: "));
}

#[test]
fn invalid_utf_8_is_rejected() {
    let (_, vocabularies) = vocabularies("invalid-utf8", &["invalid-utf8"]);
    assert!(reason(&vocabularies, "invalid-utf8").starts_with("Unreadable vocabulary file: "));
}

#[test]
fn declared_truncation_is_rejected() {
    let (_, vocabularies) = vocabularies("truncation", &["truncation"]);
    assert_eq!(
        reason(&vocabularies, "truncation"),
        "Declared truncation would silently shorten a prompt."
    );
    assert_eq!(
        vocabularies.get("truncation").unwrap_err().to_string(),
        "Tokenizer vocabulary \"truncation\" is unusable: \
         Declared truncation would silently shorten a prompt."
    );
}

#[test]
fn declared_padding_is_rejected() {
    let (dir, vocabularies) = vocabularies("padding", &[]);
    let mut value = fixture("byte-level");
    value["padding"] = json!({
        "strategy": "BatchLongest",
        "direction": "Right",
        "pad_to_multiple_of": null,
        "pad_id": 0,
        "pad_type_id": 0,
        "pad_token": "a"
    });
    stage_value(&dir, "padding", &value);
    assert_eq!(
        reason(&vocabularies, "padding"),
        "Declared padding would silently lengthen a prompt."
    );
}

#[test]
fn bpe_dropout_is_rejected() {
    let (dir, vocabularies) = vocabularies("dropout", &[]);
    let mut value = fixture("byte-level");
    value["model"]["dropout"] = json!(0.1);
    stage_value(&dir, "dropout", &value);
    assert_eq!(
        reason(&vocabularies, "dropout"),
        "BPE dropout makes tokenization non-deterministic."
    );
}

#[test]
fn an_unknown_token_missing_from_the_vocabulary_is_rejected() {
    let (_, vocabularies) = vocabularies("unk-token", &["unk-token"]);
    assert_eq!(
        reason(&vocabularies, "unk-token"),
        "Unknown token \"<unk>\" has no id in the vocabulary."
    );
}

#[test]
fn a_normalized_added_token_loads_without_a_normalizer() {
    let (_, vocabularies) =
        vocabularies("added-normalized-identity", &["added-normalized-identity"]);
    let vocabulary = vocabularies.get("added-normalized-identity").unwrap();
    assert!(vocabulary.added_tokens()[0].normalized);
}

#[test]
fn a_template_special_without_ids_is_rejected() {
    let (_, vocabularies) = vocabularies("template-no-ids", &["template-no-ids"]);
    assert_eq!(
        reason(&vocabularies, "template-no-ids"),
        "Template special token \"<|start|>\" has no declared ids."
    );
}

#[test]
fn a_template_with_two_sequences_is_rejected() {
    let (_, vocabularies) = vocabularies("template-two-sequences", &["template-two-sequences"]);
    assert_eq!(
        reason(&vocabularies, "template-two-sequences"),
        "A template must reference exactly one sequence."
    );
}

#[test]
fn a_single_template_over_sequence_b_is_rejected() {
    let (dir, vocabularies) = vocabularies("template-sequence-b", &[]);
    let mut value = fixture("template-post");
    value["post_processor"]["single"] = json!([{"Sequence": {"id": "B", "type_id": 0}}]);
    stage_value(&dir, "template-sequence-b", &value);
    assert_eq!(
        reason(&vocabularies, "template-sequence-b"),
        "A single-sequence template must reference sequence A."
    );
}

#[test]
fn an_added_token_the_crate_renumbers_is_rejected() {
    let (dir, vocabularies) = vocabularies("added-token-gap", &["added-token-gap"]);
    let expected = "Added token \"<|start|>\" declares id 10 but loads as id 6.";
    assert_eq!(reason(&vocabularies, "added-token-gap"), expected);
    fs::copy(fixture_path("byte-level"), dir.join("added-token-gap.json")).unwrap();
    assert_eq!(reason(&vocabularies, "added-token-gap"), expected);
}

#[test]
fn every_contiguous_fixture_loads() {
    let fixtures = [
        "added-normalized",
        "added-normalized-identity",
        "byte-fallback",
        "byte-level",
        "digits",
        "fuse-unk",
        "merge-loop",
        "merge-pairs",
        "split-literal",
        "split-merged",
        "template-post",
        "unk-no-fuse",
    ];
    let (_, vocabularies) = vocabularies("contiguous", &fixtures);
    for name in fixtures {
        assert!(vocabularies.get(name).is_ok(), "{name}");
    }
}

// The cache.

#[test]
fn the_cache_keeps_both_outcomes() {
    let (dir, vocabularies) = vocabularies("cache", &["byte-level", "malformed"]);
    let vocabulary = vocabularies.get("byte-level").unwrap();
    let rejection = vocabularies.get("malformed").unwrap_err();
    fs::copy(fixture_path("merge-pairs"), dir.join("byte-level.json")).unwrap();
    fs::copy(fixture_path("byte-level"), dir.join("malformed.json")).unwrap();
    assert!(Arc::ptr_eq(
        &vocabulary,
        &vocabularies.get("byte-level").unwrap()
    ));
    assert_eq!(vocabularies.get("malformed").unwrap_err(), rejection);
    let fresh = Vocabularies::new(dir, shipped_tokenizers_dir());
    assert!(fresh.get("malformed").is_ok());
}

// Encoding.

#[test]
fn merges_apply_lowest_rank_first_then_rescan() {
    let (_, vocabularies) = vocabularies("merge-loop", &["merge-loop"]);
    let vocabulary = vocabularies.get("merge-loop").unwrap();
    assert_eq!(vocabulary.encode("aab").unwrap(), [0, 8]);
    assert_eq!(vocabulary.encode("aaa").unwrap(), [1, 0]);
    assert_eq!(vocabulary.encode("aaaaa").unwrap(), [2, 0]);
    assert_eq!(vocabulary.encode("cba").unwrap(), [6, 5, 0]);
}

#[test]
fn ignore_merges_matches_a_whole_word() {
    let (_, vocabularies) = vocabularies("ignore-merges", &["byte-level"]);
    let vocabulary = vocabularies.get("byte-level").unwrap();
    assert_eq!(vocabulary.encode("abc").unwrap(), [4]);
    assert_eq!(vocabulary.encode("ab c").unwrap(), [3, 5, 2]);
    assert_eq!(vocabulary.count("ab c").unwrap(), 3);
}

#[test]
fn paired_merge_rules_merge() {
    let (_, vocabularies) = vocabularies("merge-pairs", &["merge-pairs"]);
    let vocabulary = vocabularies.get("merge-pairs").unwrap();
    assert_eq!(vocabulary.encode("abc").unwrap(), [4]);
    assert_eq!(vocabulary.encode("cab").unwrap(), [2, 3]);
    assert!(vocabulary.added_tokens().is_empty());
}

#[test]
fn added_tokens_match_before_pre_tokenizing() {
    let (_, vocabularies) = vocabularies("added-tokens-encode", &["byte-level"]);
    let vocabulary = vocabularies.get("byte-level").unwrap();
    assert_eq!(vocabulary.encode("<|start|>").unwrap(), [6]);
    assert_eq!(vocabulary.encode("<|start|><|end|>").unwrap(), [6, 7]);
    assert_eq!(vocabulary.encode("abc<|end|>abc").unwrap(), [4, 7, 4]);
    assert_eq!(vocabulary.encode("<|start|>abc").unwrap(), [6, 4]);
}

#[test]
fn template_overhead_is_excluded_from_content() {
    let (_, vocabularies) = vocabularies("template-post", &["template-post"]);
    let vocabulary = vocabularies.get("template-post").unwrap();
    assert_eq!(vocabulary.template_overhead_ids(), [6]);
    assert_eq!(vocabulary.encode("abc").unwrap(), [4]);
    assert_eq!(vocabulary.count("abc").unwrap(), 1);
}

#[test]
fn split_matches_merge_with_previous_text() {
    let (_, vocabularies) = vocabularies("split-merged", &["split-merged"]);
    let vocabulary = vocabularies.get("split-merged").unwrap();
    assert_eq!(vocabulary.encode("-a").unwrap(), [7]);
    assert_eq!(vocabulary.encode("b-a").unwrap(), [1, 7]);
    assert_eq!(vocabulary.encode("ab").unwrap(), [3]);
}

#[test]
fn individual_digits_are_isolated() {
    let (_, vocabularies) = vocabularies("digits", &["digits"]);
    let vocabulary = vocabularies.get("digits").unwrap();
    assert_eq!(vocabulary.encode("12").unwrap(), [0, 1]);
    assert_eq!(vocabulary.encode("a1").unwrap(), [3, 0]);
}

#[test]
fn a_literal_pattern_splits() {
    let (_, vocabularies) = vocabularies("split-literal", &["split-literal"]);
    let vocabulary = vocabularies.get("split-literal").unwrap();
    assert_eq!(vocabulary.encode("ab abc").unwrap(), [3, 5, 4]);
    assert_eq!(vocabulary.encode("abc").unwrap(), [4]);
}

#[test]
fn unknown_characters_fall_back_to_byte_pieces() {
    let (_, vocabularies) = vocabularies("byte-fallback", &["byte-fallback"]);
    let vocabulary = vocabularies.get("byte-fallback").unwrap();
    assert_eq!(vocabulary.encode("a\u{e9}").unwrap(), [0, 1, 2]);
    assert_eq!(vocabulary.encode("a").unwrap(), [0]);
}

#[test]
fn unknown_tokens_are_emitted_and_fused() {
    let (_, vocabularies) = vocabularies("unknown", &["fuse-unk", "unk-no-fuse"]);
    let fusing = vocabularies.get("fuse-unk").unwrap();
    let plain = vocabularies.get("unk-no-fuse").unwrap();
    assert_eq!(fusing.encode("axy").unwrap(), [0, 9]);
    assert_eq!(fusing.encode("xa").unwrap(), [9, 0]);
    assert_eq!(plain.encode("axy").unwrap(), [0, 9, 9]);
}

#[test]
fn normalized_added_tokens_match_after_normalizing() {
    let (_, vocabularies) = vocabularies("added-normalized", &["added-normalized"]);
    let vocabulary = vocabularies.get("added-normalized").unwrap();
    assert!(vocabulary.added_tokens()[0].normalized);
    assert_eq!(vocabulary.encode("<|x|>").unwrap(), [3]);
    assert_eq!(vocabulary.encode("ab<|x|>ab").unwrap(), [2, 3, 2]);
}

// The shipped vocabularies.

const SHIPPED: &[&str] = &[
    "command-a",
    "command-r",
    "deepseek3",
    "gemma1",
    "gemma3",
    "glm4",
    "glm5",
    "gpt-oss",
    "kimi-k2",
    "llama1",
    "llama3",
    "llama4",
    "mistral",
    "mistral-tekken",
    "nerdstash1",
    "nerdstash2",
    "qwen1.5",
    "qwen3.5",
];

#[test]
fn every_shipped_vocabulary_loads() {
    let (_, vocabularies) = vocabularies("shipped", &[]);
    let mut names: Vec<String> = fs::read_dir(shipped_tokenizers_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    assert_eq!(names, SHIPPED);
    for name in names {
        assert!(vocabularies.get(&name).is_ok(), "{name}");
    }
}

/// The texts each shipped vocabulary's golden encodes, one line each, before the added-token
/// case.
const GOLDEN_CORPUS: &[&str] = &[
    "",
    " ",
    "  \t\n",
    "\n\n\n",
    "don't can't won't it's I'd we're they've",
    "1234567890 and 42 and 3.14159 and 1,000,000",
    "こんにちは世界 中文分词测试 한국어 조사 처리",
    "👋🏽 👨‍👩‍👧‍👦 🏳️‍🌈 émigré naïve Zürich",
    "e\u{301}migre\u{301} A\u{30a} \u{fb01}nal \u{fb02}ow \u{2460}\u{2461}\u{2462} \u{2167} \u{2115}",
    "{\"key\": [1, 2, {\"nested\": null}], \"s\": \"\\n\"}",
    "def f(x):\n    return x**2  # comment\n",
    "Supercalifragilisticexpialidocious antidisestablishmentarianism",
    "<|im_start|> <|endoftext|> [INST] </s> <think> <|user|>",
    "mixed日本語andEnglishのword",
    "    indented\n\ttabbed\n very    spaced    out   ",
    "The lighthouse keeper counted seventeen gulls before breakfast.",
    "\"We can't just leave it,\" she said — but they did, all the same.",
    "Der Zug fährt um 14:32 Uhr von Gleis 7b ab.",
    "A 2.5kg payload costs $1,200/launch at 98.6% reliability.",
    "for (let i = 0; i < n; ++i) { sum += arr[i] * 2; }",
    "she offered him tea\tthen coffee\tthen silence",
];

#[test]
fn shipped_vocabularies_encode_their_goldens() {
    let (_, vocabularies) = vocabularies("goldens", &[]);
    let mut mismatches = Vec::new();
    for &name in SHIPPED {
        let vocabulary = vocabularies.get(name).unwrap();
        let added: Vec<&str> = vocabulary
            .added_tokens()
            .iter()
            .take(3)
            .map(|token| token.content.as_str())
            .collect();
        let added_case = format!("before {} after", added.join(" mid "));
        let mut rendered = String::new();
        for text in GOLDEN_CORPUS.iter().copied().chain([added_case.as_str()]) {
            let ids: Vec<String> = vocabulary
                .encode(text)
                .unwrap()
                .iter()
                .map(u32::to_string)
                .collect();
            rendered.push_str(&ids.join(" "));
            rendered.push('\n');
        }
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/goldens")
            .join(format!("tokenizer_{name}.golden"));
        if rendered != fs::read_to_string(&path).unwrap() {
            mismatches.push(name);
        }
    }
    assert!(mismatches.is_empty(), "mismatched goldens: {mismatches:?}");
}
