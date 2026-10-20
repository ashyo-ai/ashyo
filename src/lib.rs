#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[macro_export]
macro_rules! labels {
    ($($type:ty),* $(,)?) => {
        $(impl $type {
            pub fn label(self) -> &'static str {
                self.into()
            }
        })*
    };
}

pub mod auth;
pub mod chat;
pub mod config;
pub mod context;
mod files;
mod json;
pub mod prompt;
pub mod provider;
pub mod report;
pub mod rules;
pub mod runtime;
pub mod text;
pub mod tokenizer;
pub mod transcript;
pub mod transport;
pub mod view;

#[cfg(test)]
extern crate self as ashyo;

#[cfg(test)]
#[path = "../tests/support"]
mod support {
    pub(crate) mod bundle;
    #[path = "codex.rs"]
    pub(crate) mod codex_support;
    pub(crate) mod http;
    pub(crate) mod json;
    #[path = "log.rs"]
    pub(crate) mod logs;
    pub(crate) mod oauth;
    pub(crate) mod port;
    pub(crate) mod scratch;
    pub(crate) mod staging;
    pub(crate) mod transcript;
}
