use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use ashyo::config::ProviderKey::{Koboldcpp, Openrouter};
use ashyo::runtime::{Paths, Runtime};
use ashyo::tokenizer::{
    AddedToken, Error, ModelSlugs, Vocabularies, canonicalize_model_name,
    find_canonical_vocabulary, resolve_tokenizer_file, select_tokenizer_vocabulary,
    shipped_tokenizers_dir,
};
use serde_json::Value;

/// A fresh, empty directory under a scratch root.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("tokenizer")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fresh directory standing in for the shipped vocabularies, holding a copy of each shipped
/// vocabulary in `names`.
fn staged(test: &str, names: &[&str]) -> PathBuf {
    let dir = scratch(test);
    for name in names {
        let file = format!("{name}.json");
        fs::copy(shipped_tokenizers_dir().join(&file), dir.join(file)).unwrap();
    }
    dir
}

/// The shipped vocabularies, shared by every test that reads them, so each loads once.
fn shipped() -> &'static Vocabularies {
    static SHIPPED_VOCABULARIES: LazyLock<Vocabularies> =
        LazyLock::new(|| Vocabularies::new(shipped_tokenizers_dir()));
    &SHIPPED_VOCABULARIES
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
fn a_vocabulary_resolves_to_the_shipped_set() {
    let shipped = shipped_tokenizers_dir();
    assert!(shipped.ends_with("data/tokenizers"));
    assert_eq!(
        resolve_tokenizer_file(&shipped, "llama1"),
        Some(shipped.join("llama1.json"))
    );
    assert_eq!(resolve_tokenizer_file(&shipped, "no-such-vocabulary"), None);
    assert_eq!(resolve_tokenizer_file(&shipped, "SOURCES"), None);
}

#[test]
fn the_runtime_loads_from_its_shipped_vocabularies() {
    let root = scratch("runtime");
    let paths = Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        shipped_tokenizers_dir: staged("runtime-shipped", &["llama1"]),
    };
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let vocabulary = runtime.vocabulary("llama1").unwrap();
    assert_eq!(vocabulary.name(), "llama1");
    assert_eq!(vocabulary.template_overhead_ids(), [1]);
    assert!(Arc::ptr_eq(
        &vocabulary,
        &runtime.vocabulary("llama1").unwrap()
    ));
    let missing = runtime.vocabulary("llama3").unwrap_err();
    fs::copy(
        shipped_tokenizers_dir().join("llama3.json"),
        paths.shipped_tokenizers_dir.join("llama3.json"),
    )
    .unwrap();
    assert_eq!(runtime.vocabulary("llama3").unwrap_err(), missing);
}

// Loading.

#[test]
fn a_vocabulary_reads_its_added_tokens_by_id() {
    let vocabularies = shipped();
    let vocabulary = vocabularies.get("qwen1.5").unwrap();
    assert_eq!(vocabulary.name(), "qwen1.5");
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
        [
            token(151643, "<|endoftext|>"),
            token(151644, "<|im_start|>"),
            token(151645, "<|im_end|>"),
        ]
    );
    assert!(vocabulary.template_overhead_ids().is_empty());
    let normalized = vocabularies.get("llama1").unwrap();
    assert!(
        normalized
            .added_tokens()
            .iter()
            .all(|token| token.normalized)
    );
}

#[test]
fn every_shipped_vocabulary_keeps_its_declared_added_tokens_in_file_order() {
    let vocabularies = shipped();
    for &name in SHIPPED {
        let file = shipped_tokenizers_dir().join(format!("{name}.json"));
        let value: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let declared: Vec<(u64, &str)> = value["added_tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|token| {
                (
                    token["id"].as_u64().unwrap(),
                    token["content"].as_str().unwrap(),
                )
            })
            .collect();
        let vocabulary = vocabularies.get(name).unwrap();
        let loaded: Vec<(u64, &str)> = vocabulary
            .added_tokens()
            .iter()
            .map(|token| (u64::from(token.id), token.content.as_str()))
            .collect();
        assert_eq!(loaded, declared, "{name}");
    }
}

#[test]
fn template_overhead_is_read_from_the_template_and_left_out_of_content() {
    let vocabularies = shipped();
    let expected: &[(&str, &[u32])] = &[
        ("command-a", &[5]),
        ("gemma3", &[2]),
        ("llama1", &[1]),
        ("llama3", &[128000]),
        ("mistral", &[]),
        ("qwen3.5", &[]),
    ];
    for &(name, ids) in expected {
        let vocabulary = vocabularies.get(name).unwrap();
        assert_eq!(vocabulary.template_overhead_ids(), ids, "{name}");
        for id in ids {
            assert!(
                !vocabulary.encode("Hello there.").unwrap().contains(id),
                "{name}"
            );
        }
    }
    let llama3 = vocabularies.get("llama3").unwrap();
    assert!(llama3.encode("").unwrap().is_empty());
    assert_eq!(
        llama3.count("Hello there.").unwrap(),
        llama3.encode("Hello there.").unwrap().len()
    );
}

#[test]
fn a_missing_file_is_rejected() {
    let vocabularies = Vocabularies::new(staged("absent", &[]));
    assert_eq!(reason(&vocabularies, "llama1"), "No vocabulary file found.");
    assert_eq!(
        vocabularies.get("llama1").unwrap_err().to_string(),
        "Tokenizer vocabulary \"llama1\" is unusable: No vocabulary file found."
    );
}

#[test]
fn an_unreadable_or_refused_file_is_rejected() {
    let dir = staged("refused", &["llama1", "llama3"]);
    let truncated = fs::read(dir.join("llama1.json")).unwrap();
    fs::write(dir.join("llama1.json"), &truncated[..truncated.len() / 2]).unwrap();
    let mut invalid = fs::read(dir.join("llama3.json")).unwrap();
    invalid.splice(1..1, [0xff, 0xfe]);
    fs::write(dir.join("llama3.json"), invalid).unwrap();
    let vocabularies = Vocabularies::new(dir);
    for name in ["llama1", "llama3"] {
        assert!(
            reason(&vocabularies, name).starts_with("Unreadable vocabulary file: "),
            "{name}"
        );
    }
}

// The cache.

#[test]
fn the_cache_keeps_both_outcomes() {
    let dir = staged("cache", &["llama1"]);
    fs::write(dir.join("llama3.json"), "{").unwrap();
    let vocabularies = Vocabularies::new(dir.clone());
    let vocabulary = vocabularies.get("llama1").unwrap();
    let rejection = vocabularies.get("llama3").unwrap_err();
    fs::write(dir.join("llama1.json"), "{").unwrap();
    fs::copy(
        shipped_tokenizers_dir().join("llama3.json"),
        dir.join("llama3.json"),
    )
    .unwrap();
    assert!(Arc::ptr_eq(
        &vocabulary,
        &vocabularies.get("llama1").unwrap()
    ));
    assert_eq!(vocabularies.get("llama3").unwrap_err(), rejection);
    let fresh = Vocabularies::new(dir);
    assert!(fresh.get("llama1").is_err());
    assert!(fresh.get("llama3").is_ok());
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
    let vocabularies = shipped();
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
    let vocabularies = shipped();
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
