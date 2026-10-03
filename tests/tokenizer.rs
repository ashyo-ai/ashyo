use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use ashyo::runtime::{Paths, Runtime};
use ashyo::tokenizer::{
    Error, Vocabularies, find_canonical_vocabulary, resolve_tokenizer_file, shipped_tokenizers_dir,
};

use crate::scratch;

use scratch::vocabularies;

fn scratch(name: &str) -> PathBuf {
    let dir = scratch::dir(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn staged(test: &str, names: &[&str]) -> PathBuf {
    let dir = scratch(test);
    for name in names {
        let file = format!("{name}.json");
        fs::copy(shipped_tokenizers_dir().join(&file), dir.join(file)).unwrap();
    }
    dir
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

#[test]
fn the_canonical_table_maps_generations_to_vocabularies() {
    assert_eq!(find_canonical_vocabulary("gemma-3"), Some("gemma3"));
    assert_eq!(find_canonical_vocabulary("gemini-2"), Some("gemma3"));
    assert_eq!(find_canonical_vocabulary("gemini-1"), Some("gemma1"));
    assert_eq!(find_canonical_vocabulary("llama-2"), Some("llama1"));
    assert_eq!(find_canonical_vocabulary("qwen-3"), Some("qwen1.5"));
    assert_eq!(find_canonical_vocabulary("qwen-3.7"), Some("qwen3.5"));
    assert_eq!(find_canonical_vocabulary("o3"), Some("gpt-oss"));
    assert_eq!(find_canonical_vocabulary("mistral-large-2411"), Some("mistral"));
    assert_eq!(find_canonical_vocabulary("mistral-large-2512"), Some("mistral-tekken"));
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
    let mut vocabularies: Vec<_> = names.iter().map(|name| find_canonical_vocabulary(name).unwrap()).collect();
    vocabularies.sort_unstable();
    vocabularies.dedup();
    assert_eq!(vocabularies.len(), 18);
    for name in vocabularies {
        assert!(shipped_tokenizers_dir().join(format!("{name}.json")).is_file(), "{name}");
    }
}

#[test]
fn a_vocabulary_resolves_to_the_shipped_set() {
    let shipped = shipped_tokenizers_dir();
    assert!(shipped.ends_with("data/tokenizers"));
    assert_eq!(resolve_tokenizer_file(&shipped, "llama1"), Some(shipped.join("llama1.json")));
    assert_eq!(resolve_tokenizer_file(&shipped, "no-such-vocabulary"), None);
    assert_eq!(resolve_tokenizer_file(&shipped, "SOURCES"), None);
}

#[test]
fn the_runtime_loads_from_its_shipped_vocabularies() {
    let root = scratch("runtime");
    let paths = Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        credentials_file: root.join("data").join("ashyo").join("auth.json"),
        shipped_tokenizers_dir: staged("runtime-shipped", &["llama1"]),
    };
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let vocabulary = runtime.vocabulary("llama1").unwrap();
    assert_eq!(vocabulary.name(), "llama1");
    assert!(Arc::ptr_eq(&vocabulary, &runtime.vocabulary("llama1").unwrap()));
    let missing = runtime.vocabulary("llama3").unwrap_err();
    fs::copy(shipped_tokenizers_dir().join("llama3.json"), paths.shipped_tokenizers_dir.join("llama3.json")).unwrap();
    assert_eq!(runtime.vocabulary("llama3").unwrap_err(), missing);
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
        assert!(reason(&vocabularies, name).starts_with("Unreadable vocabulary file: "), "{name}");
    }
}

#[test]
fn the_cache_keeps_both_outcomes() {
    let dir = staged("cache", &["llama1"]);
    fs::write(dir.join("llama3.json"), "{").unwrap();
    let vocabularies = Vocabularies::new(dir.clone());
    let vocabulary = vocabularies.get("llama1").unwrap();
    let rejection = vocabularies.get("llama3").unwrap_err();
    fs::write(dir.join("llama1.json"), "{").unwrap();
    fs::copy(shipped_tokenizers_dir().join("llama3.json"), dir.join("llama3.json")).unwrap();
    assert!(Arc::ptr_eq(&vocabulary, &vocabularies.get("llama1").unwrap()));
    assert_eq!(vocabularies.get("llama3").unwrap_err(), rejection);
    let fresh = Vocabularies::new(dir);
    assert!(fresh.get("llama1").is_err());
    assert!(fresh.get("llama3").is_ok());
}

const SHIPPED: &[(&str, [&str; 3])] = &[
    ("command-a", ["<PAD>", "<UNK>", "<CLS>"]),
    ("command-r", ["<PAD>", "<UNK>", "<CLS>"]),
    ("deepseek3", ["<｜begin▁of▁sentence｜>", "<｜end▁of▁sentence｜>", "<｜▁pad▁｜>"]),
    ("gemma1", ["<pad>", "<eos>", "<bos>"]),
    ("gemma3", ["<pad>", "<eos>", "<bos>"]),
    ("glm4", ["<|endoftext|>", "[MASK]", "[gMASK]"]),
    ("glm5", ["<|endoftext|>", "[MASK]", "[gMASK]"]),
    ("gpt-oss", ["<|startoftext|>", "<|endoftext|>", "<|reserved_200000|>"]),
    ("kimi-k2", ["[BOS]", "[EOS]", "<|im_end|>"]),
    ("llama1", ["<unk>", "<s>", "</s>"]),
    ("llama3", ["<|begin_of_text|>", "<|end_of_text|>", "<|reserved_special_token_0|>"]),
    ("llama4", ["<|begin_of_text|>", "<|end_of_text|>", "<|fim_prefix|>"]),
    ("mistral", ["<s>", "</s>", "[INST]"]),
    ("mistral-tekken", ["<unk>", "<s>", "</s>"]),
    ("nerdstash1", ["<|pad|>", "<|startoftext|>", "<|endoftext|>"]),
    ("nerdstash2", ["<|pad|>", "<|startoftext|>", "<|endoftext|>"]),
    ("qwen1.5", ["<|endoftext|>", "<|im_start|>", "<|im_end|>"]),
    ("qwen3.5", ["<|endoftext|>", "<|im_start|>", "<|im_end|>"]),
];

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

fn check_shipped(vocabularies: &Vocabularies, name: &str, added: [&str; 3]) -> Result<(), String> {
    let vocabulary = vocabularies.get(name).map_err(|error| error.to_string())?;
    let added_case = format!("before {} after", added.join(" mid "));
    let mut rendered = String::new();
    for text in GOLDEN_CORPUS.iter().copied().chain([added_case.as_str()]) {
        let ids: Vec<String> = vocabulary.encode(text).unwrap().iter().map(u32::to_string).collect();
        rendered.push_str(&ids.join(" "));
        rendered.push('\n');
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens").join(format!("tokenizer_{name}.golden"));
    if rendered != fs::read_to_string(&path).unwrap() {
        return Err(format!("{name} mismatches its golden"));
    }
    Ok(())
}

#[test]
fn every_shipped_vocabulary_loads_and_encodes_its_golden() {
    let vocabularies = vocabularies();
    let mut names: Vec<String> = fs::read_dir(shipped_tokenizers_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    assert_eq!(names, SHIPPED.iter().map(|&(name, _)| name).collect::<Vec<_>>());
    let failures: Vec<String> = std::thread::scope(|scope| {
        let checks: Vec<_> = SHIPPED
            .iter()
            .map(|&(name, added)| scope.spawn(move || check_shipped(vocabularies, name, added)))
            .collect();
        checks.into_iter().filter_map(|check| check.join().unwrap().err()).collect()
    });
    assert!(failures.is_empty(), "{failures:#?}");
}
