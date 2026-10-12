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
pub mod text;
pub mod tokenizer;
pub mod transcript;
pub mod transport;
pub mod view;
