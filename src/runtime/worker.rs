//! Provider requests on worker threads, so a frontend's input thread never waits on the network.

use std::panic::{self, AssertUnwindSafe};
use std::thread;

use log::error;
use serde::Serialize;

use crate::provider::{Model, ModelProvider};

use super::tasks::panic_message;
use super::{Connection, Error, Result, Runtime, StreamEvent};

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Models(Vec<Model>),
    /// The providers a provider routes to.
    ModelProviders(Vec<ModelProvider>),
    ConnectionTested,
    /// As JSON.
    Inspection(String),
}

impl Runtime {
    /// A panic is logged and ends only `work`; a lock it poisoned is taken by the next as is.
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

    /// Returns its number at once; a panic fails as [`Error::Panicked`].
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

    /// Sends nothing for a chat without a provider, or one closed, reopened, or replaced since.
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

    /// Its failure ignored, as the adapter's `abort_generation` ignores it.
    pub(super) fn start_abort(&self, connection: &Connection) {
        let (chat, config) = (connection.chat.clone(), connection.config.clone());
        let abort = move |runtime: &Runtime| {
            if let Ok(connection) = Connection::new(runtime, &chat, &config) {
                connection.adapter().abort_generation(&connection);
            }
        };
        self.spawn_worker("abort", abort, |_, _| {});
    }
}
