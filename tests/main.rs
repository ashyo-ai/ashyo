#![recursion_limit = "256"]

#[path = "support/bundle.rs"]
mod bundle;
#[path = "support/chats.rs"]
mod chats;
#[path = "support/codex.rs"]
mod codex_support;
#[path = "support/estimate.rs"]
mod estimate;
#[path = "support/http.rs"]
mod http;
#[path = "support/json.rs"]
mod json;
#[path = "support/log.rs"]
mod logs;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/staging.rs"]
mod staging;
#[path = "support/transcript.rs"]
mod transcript;

macro_rules! scenarios {
    ($module:ident: $($test:ident => $check:expr;)*) => {
        mod $module {
            use super::*;

            $(
                #[test]
                fn $test() {
                    $check;
                }
            )*
        }
    };
}

mod auth;
mod card;
mod chat_model;
mod config;
mod context;
mod context_records;
mod flags;
mod item_file;
mod lore;
mod prompt;
mod provider;
mod runtime;
mod settings;
mod sillytavern;
mod streaming;
mod tokenizer;
mod transcript_file;
mod transport;
mod view;
mod world_info;
