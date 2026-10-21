use std::fs;
use std::path::{Path, PathBuf};

use ashyo::tokenizer::{CANONICAL_VOCABULARIES, Vocabulary};

use crate::staging;

fn checkout_vocabularies() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("data").join("tokenizers")
}

#[test]
fn every_canonical_vocabulary_is_shipped() {
    let mut vocabularies: Vec<&str> = CANONICAL_VOCABULARIES.iter().map(|&(_, vocabulary)| vocabulary).collect();
    vocabularies.sort_unstable();
    vocabularies.dedup();
    assert_eq!(vocabularies.len(), 18);
    for name in vocabularies {
        assert!(checkout_vocabularies().join(format!("{name}.json")).is_file(), "{name}");
    }
}

#[test]
fn a_vocabulary_is_loaded_once_and_kept() {
    assert!(std::ptr::eq(Vocabulary::built_in("llama1"), Vocabulary::built_in("llama1")));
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

fn check_shipped(name: &str, added: [&str; 3]) -> Result<(), String> {
    let vocabulary = Vocabulary::built_in(name);
    let added_case = format!("before {} after", added.join(" mid "));
    let mut rendered = String::new();
    for text in GOLDEN_CORPUS.iter().copied().chain([added_case.as_str()]) {
        let ids: Vec<String> = vocabulary.encode(text).unwrap().iter().map(u32::to_string).collect();
        rendered.push_str(&ids.join(" "));
        rendered.push('\n');
    }
    if rendered != staging::golden(&format!("tokenizer_{name}")) {
        return Err(format!("{name} mismatches its golden"));
    }
    Ok(())
}

#[test]
fn every_shipped_vocabulary_loads_and_encodes_its_golden() {
    let mut names: Vec<String> = fs::read_dir(checkout_vocabularies())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    assert_eq!(names, SHIPPED.iter().map(|&(name, _)| name).collect::<Vec<_>>());
    let failures: Vec<String> = std::thread::scope(|scope| {
        let checks: Vec<_> =
            SHIPPED.iter().map(|&(name, added)| scope.spawn(move || check_shipped(name, added))).collect();
        checks.into_iter().filter_map(|check| check.join().unwrap().err()).collect()
    });
    assert!(failures.is_empty(), "{failures:#?}");
}
