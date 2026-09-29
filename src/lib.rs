//! Every module logs through the `log` facade; only a binary configures where entries go.

/// musl's allocator serializes threads and crawls on the vocabularies' parse; mimalloc does neither.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod auth;
pub mod chat;
pub mod config;
pub mod context;
mod files;
mod json;
pub mod prompt;
pub mod provider;
pub mod report;
pub mod runtime;
mod text;
pub mod tokenizer;
pub mod transport;
pub mod view;
