//! Provider requests run off their caller's thread, so a frontend's input thread never waits on
//! the network: each runs on a worker thread of its own, and what it answers reaches the
//! receiver [`Runtime::stream_events`] handed out as a [`StreamEvent`]. A worker's panic is
//! caught and logged at `error` as a task's is, and sends nothing.

use std::panic::{self, AssertUnwindSafe};
use std::thread;

use log::error;
use serde::Serialize;

use crate::provider::{Model, ModelProvider};

use super::tasks::panic_message;
use super::{Adapter, Error, Result, Runtime, StreamEvent};

/// What a provider request run off its caller's thread answered.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The models a connection lists.
    Models(Vec<Model>),
    /// The providers a provider routes to.
    ModelProviders(Vec<ModelProvider>),
    /// The connection test passed.
    ConnectionTested,
    /// The inspection of the prompt a generation would send, as JSON.
    Inspection(String),
}

impl Runtime {
    /// Run `work` on a worker thread named after `name` with a handle on this runtime, then
    /// `done` with what it returned, none when it panicked. A panic is logged at `error` and
    /// ends only `work`; a lock it poisoned is taken by the next holder as it is, as a task's is.
    fn spawn_worker<T>(
        &self,
        name: &'static str,
        work: impl FnOnce(&Runtime) -> T + Send + 'static,
        done: impl FnOnce(&Runtime, Option<T>) + Send + 'static,
    ) {
        let runtime = self.handle();
        thread::Builder::new()
            .name(format!("ashyo-worker {name}"))
            .spawn(move || {
                let worked = panic::catch_unwind(AssertUnwindSafe(|| work(&runtime)));
                let worked = worked
                    .inspect_err(|payload| {
                        error!(
                            "[ashyo worker {name}] panicked: {}",
                            panic_message(&**payload)
                        );
                    })
                    .ok();
                done(&runtime, worked);
            })
            .expect("the OS starts a thread");
    }

    /// Run the provider request `request`, named `name`, on a worker thread and return its
    /// number at once; what it answers is sent as [`StreamEvent::Answered`], or its failure as
    /// [`StreamEvent::Refused`], each with that number, a panic failing as
    /// [`Error::Panicked`].
    pub fn start_request(
        &self,
        name: &'static str,
        request: impl FnOnce(&Runtime) -> Result<Answer> + Send + 'static,
    ) -> u64 {
        let number = {
            let mut shared = self.lock();
            shared.requests += 1;
            shared.requests
        };
        self.spawn_worker(name, request, move |runtime, answered| {
            let event = match answered.unwrap_or(Err(Error::Panicked(name))) {
                Ok(answer) => StreamEvent::Answered {
                    request: number,
                    answer,
                },
                Err(error) => StreamEvent::Refused {
                    request: number,
                    error,
                },
            };
            runtime.lock().publish(event);
        });
        number
    }

    /// Refresh what the connection of the open chat with `chat_id` reports, as
    /// [`Runtime::refresh_chat_connection_metadata`] does, on a worker thread, for the chat as
    /// it is open now: once applied it is sent as [`StreamEvent::Refreshed`], and a failure as
    /// [`StreamEvent::RefreshFailed`]; nothing is sent for a chat without a provider, nor for
    /// one closed, reopened, or replaced since. Nothing is done for a chat that is not open.
    pub fn start_connection_metadata_refresh(&self, chat_id: &str) {
        let Some(opening) = self.lock().open_chat(chat_id).map(|chat| chat.opening) else {
            return;
        };
        let chat_id = chat_id.to_owned();
        let refresh = move |runtime: &Runtime| {
            let refreshed = runtime.refresh_opening(&chat_id, Some(opening));
            (chat_id, refreshed)
        };
        self.spawn_worker("connection-metadata", refresh, |runtime, refreshed| {
            let event = match refreshed {
                None | Some((_, Ok(false))) => return,
                Some((chat_id, Ok(true))) => StreamEvent::Refreshed { chat_id },
                Some((chat_id, Err(error))) => StreamEvent::RefreshFailed { chat_id, error },
            };
            runtime.lock().publish(event);
        });
    }

    /// Ask `adapter`'s backend to stop generating, as [`Adapter::abort_generation`] does, on a
    /// worker thread, its failure ignored as it is there.
    pub(super) fn start_abort(&self, adapter: &Adapter) {
        let (chat, config) = (adapter.chat.clone(), adapter.config.clone());
        let abort = move |runtime: &Runtime| {
            if let Ok(adapter) = Adapter::new(runtime, &chat, &config) {
                adapter.abort_generation();
            }
        };
        self.spawn_worker("abort", abort, |_, _| {});
    }
}
