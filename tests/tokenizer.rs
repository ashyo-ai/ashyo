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

fn check_shipped(name: &str, added: [&str; 3]) {
    let vocabulary = Vocabulary::built_in(name);
    let added_case = format!("before {} after", added.join(" mid "));
    let mut rendered = String::new();
    for text in GOLDEN_CORPUS.iter().copied().chain([added_case.as_str()]) {
        let ids: Vec<String> = vocabulary.encode(text).unwrap().iter().map(u32::to_string).collect();
        rendered.push_str(&ids.join(" "));
        rendered.push('\n');
    }
    assert_eq!(rendered, staging::golden(&format!("tokenizer_{name}")));
}

macro_rules! shipped {
    ($($test:ident: $name:literal, $added:expr;)*) => {
        const SHIPPED: &[&str] = &[$($name),*];

        mod a_shipped_vocabulary_encodes_its_golden {
            $(
                #[test]
                fn $test() {
                    super::check_shipped($name, $added);
                }
            )*
        }
    };
}

shipped! {
    command_a: "command-a", ["<PAD>", "<UNK>", "<CLS>"];
    command_r: "command-r", ["<PAD>", "<UNK>", "<CLS>"];
    deepseek3: "deepseek3", ["<｜begin▁of▁sentence｜>", "<｜end▁of▁sentence｜>", "<｜▁pad▁｜>"];
    gemma1: "gemma1", ["<pad>", "<eos>", "<bos>"];
    gemma3: "gemma3", ["<pad>", "<eos>", "<bos>"];
    glm4: "glm4", ["<|endoftext|>", "[MASK]", "[gMASK]"];
    glm5: "glm5", ["<|endoftext|>", "[MASK]", "[gMASK]"];
    gpt_oss: "gpt-oss", ["<|startoftext|>", "<|endoftext|>", "<|reserved_200000|>"];
    kimi_k2: "kimi-k2", ["[BOS]", "[EOS]", "<|im_end|>"];
    llama1: "llama1", ["<unk>", "<s>", "</s>"];
    llama3: "llama3", ["<|begin_of_text|>", "<|end_of_text|>", "<|reserved_special_token_0|>"];
    llama4: "llama4", ["<|begin_of_text|>", "<|end_of_text|>", "<|fim_prefix|>"];
    mistral: "mistral", ["<s>", "</s>", "[INST]"];
    mistral_tekken: "mistral-tekken", ["<unk>", "<s>", "</s>"];
    nerdstash1: "nerdstash1", ["<|pad|>", "<|startoftext|>", "<|endoftext|>"];
    nerdstash2: "nerdstash2", ["<|pad|>", "<|startoftext|>", "<|endoftext|>"];
    qwen1_5: "qwen1.5", ["<|endoftext|>", "<|im_start|>", "<|im_end|>"];
    qwen3_5: "qwen3.5", ["<|endoftext|>", "<|im_start|>", "<|im_end|>"];
}

#[test]
fn the_shipped_vocabularies_are_the_json_files_of_the_checkout_folder() {
    let mut names: Vec<String> = fs::read_dir(checkout_vocabularies())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    assert_eq!(names, SHIPPED);
}
