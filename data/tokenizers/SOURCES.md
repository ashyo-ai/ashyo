# Tokenizer vocabulary sources

Third-party tokenizer vocabularies, not covered by this repository's license. A vocabulary is
factual data about how a model segments text; upstream license tags are recorded as claims, not
accepted characterizations. All files retrieved, processed, and verified 2026-07-31.

Canonical form: HuggingFace `tokenizer.json`, minified single-line JSON, UTF-8. Files marked
*verbatim* are byte-faithful reserializations of the upstream artifact (parse -> compact dump,
round-trip verified equal, encode verified identical). Files marked *converted* were produced
from a non-HF upstream format and verified id-identical against the named reference
implementation over a 135-case corpus (119 fiction slices + 16 failure-mode cases: emoji/ZWJ,
CJK, NFKC forms, digit and whitespace runs, contractions, code/JSON, and special-token literals).

The single accepted divergence, present in every *converted*/cross-library comparison, is the
special token literals case: text that spells a special token (e.g. `</s>`) is matched as one
token by HF format consumers and split as plain text by the publisher-primitive libraries. The
canonical files reproduce serving-stack (HF) behavior.

| File | Upstream artifact | Upstream md5 | Production | Verified against | License tag |
| --- | --- | --- | --- | --- | --- |
| command-a.json | storage.googleapis.com/cohere-public/tokenizers/command-a-03-2025.json | d29b2d37d92de7689ff4dc66f7b202ab | verbatim | - | cc-by-nc-4.0 |
| command-r.json | storage.googleapis.com/cohere-public/tokenizers/command-r-08-2024.json | cf4e56dbed40262ecf4f95ab9edae036 | verbatim | - | cc-by-nc-4.0 |
| deepseek3.json | deepseek-ai/DeepSeek-V3 tokenizer.json | a3acd066a7f206efd5d5dd020e847f1f | verbatim | - | (untagged) |
| gemma1.json | google/gemma-2 tokenizer.json, via unsloth/gemma-2-9b-it (gated upstream) | cf4cb9d4108ed1fc0df171832d726c45 | verbatim | - | gemma |
| gemma3.json | google/gemma-3-27b-it tokenizer.json, via unsloth mirror (gated upstream) | 47a57159581e58f7886ef7f99a0e7dc9 | verbatim | - | gemma |
| glm4.json | zai-org/GLM-4.5 tokenizer.json (all sections equal; formatting differed) | ed550f90eea154ed6e8da7c705792bbd | verbatim | - | mit |
| glm5.json | zai-org/GLM-5 tokenizer.json | 752f6cd2e6a4a2ea824d1b513530e0b0 | verbatim | - | mit |
| gpt-oss.json | openai/gpt-oss-120b tokenizer.json (o200k_harmony) | 50732becd3190df1ba056e6b050345eb | verbatim | tiktoken o200k_base and o200k_harmony, 134/135 | apache-2.0 |
| kimi-k2.json | moonshotai/Kimi-K2-Instruct tiktoken.model + tokenization_kimi.py pattern + tokenizer_config.json specials | d94182879fdcd560c79fdc346afc20b6 | converted (TikTokenConverter) | tiktoken, 135/135 | other (Moonshot modified MIT) |
| llama1.json | meta-llama/Llama-2-7b-hf tokenizer.json, via NousResearch/Llama-2-7b-hf | tokenizer.model eeec4125e9c7560836b4873b6f8e3025 | verbatim (official conversion) | sentencepiece, 134/135 | llama2 |
| llama3.json | meta-llama/Meta-Llama-3-8B-Instruct tokenizer.json, via NousResearch mirror | 3bab03a9c7c4029467cf2a870fab0261 | verbatim | - | llama3 |
| llama4.json | meta-llama/Llama-4-Scout-17B-16E-Instruct tokenizer.json, via unsloth mirror | 555e9044801f6695da416a3dc1ad89bf | verbatim | - | other (llama4) |
| mistral.json | mistral-common mistral_instruct_tokenizer_241114.model.v7 (≡ v7m1) | e16ab7b99defd35a3125813da6cb0e26 | converted (score-ordered SPM extraction) | sentencepiece, 134/135 | apache-2.0 |
| mistral-tekken.json | mistralai/Mistral-Nemo-Instruct-2407 tokenizer.json, via unsloth mirror | b8aad0f6dd242b6d01ddfab26018e42e (tekken_240911, rank-identical to 240718) | verbatim (official conversion) | mistral-common Tekkenizer, 134/135 | apache-2.0 |
| nerdstash1.json | NovelAI/nerdstash-tokenizer-v1 tokenizer.model | 5fee483611e0a1e4729dc4af87b96f94 | converted (score-ordered SPM extraction) | sentencepiece, 134/135 | gpl-2.0 |
| nerdstash2.json | NovelAI/nerdstash-tokenizer-v2 tokenizer.model | 5cf15df4dc8c68198d88212b8a0ff764 | converted (score-ordered SPM extraction) | sentencepiece, 134/135 | gpl-2.0 |
| qwen1.5.json | Qwen/Qwen1.5-7B-Chat tokenizer.json | 1c74fd33061313fafc6e2561d1ac3164 | verbatim | - | other (Tongyi Qianwen) |
| qwen3.5.json | Qwen/Qwen3.5-9B tokenizer.json | 7b6074791b84e7ce3a5fc12746b82d48 | verbatim | - | apache-2.0 |

Cross-model identity established during selection (same bytes serve these models):

- command-r: Command-R and R-plus - every vintage (four bucket aliases hash-identical).
- command-a: command-r7b-12-2024 introduced this vocabulary; command-a-03-2025 identical.
- deepseek3: V3, R1, V3.1, V3.2, V4-Flash - added_tokens-only deltas upstream.
- glm4: GLM-4-9B-0414 introduced; 4.5/4.6/4.7 identical in vocab/merges (added_tokens differ).
- glm5: GLM-5 and GLM-5.2 hash-identical (5.1 unchecked).
- gemma3: a live Gemma 4 (gemma-4-26B-A4B-it GGUF under llama.cpp) tokenizes id-identically to
  this file over the 136-case corpus via the KoboldCPP id endpoint, 135/136 with the accepted
  special-token-literals divergence only — the Gemma 4 line serves this vocabulary.
- gpt-oss: mergeable ranks equal tiktoken o200k_base rank-for-rank (199,998 entries), so the one
  file carries the GPT-4o/GPT-4.1/GPT-5.x and o-series content vocabulary; harmony adds only
  special tokens. As a prior for the cl100k era (gpt-3.5/gpt-4/gpt-4-turbo, no published HF
  artifact), o200k counts measured -1.5% mean, -3.6% worst over the 119 fiction slices against
  tiktoken cl100k_base, versus +9.7% mean, +18.0% worst for the character heuristic.
- kimi-k2: tiktoken.model hash-identical K2 through K3, including Linear and K2.7-Code.
- mistral: SP base pieces unchanged v1→v7; v7 ships the superset control tokens.
- mistral-tekken: 240718 and 240911 rank-identical; one file serves Nemo through Small 3.x.
- qwen1.5: Qwen 1.5 and 2 hash-identical; 2.5/3 identical in vocab+merges (added_tokens differ).
- qwen3.5: Qwen 3.5 and 3.6 hash-identical.
