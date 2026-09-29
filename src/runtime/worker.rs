//! Provider requests on worker threads, so a frontend's input thread never waits on the network.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use log::{error, info};
use serde::Serialize;

use crate::auth::Method;
use crate::config::ProviderKey;
use crate::provider::{Model, ModelProvider};
use crate::transport;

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
    /// The account holds the login's tokens.
    LoggedIn,
    /// The account holds nothing.
    LoggedOut,
}

/// A running login's way to the user: its notices, sent as [`StreamEvent::Notice`] before its
/// answer, and the stop flag [`Runtime::cancel_request`] sets.
pub struct Notify {
    runtime: Runtime,
    request: u64,
    stop: Arc<AtomicBool>,
}

impl Notify {
    /// What the user must do, such as where to enter a code.
    pub fn notice(&self, text: String) {
        let request = self.request;
        self.runtime
            .lock()
            .publish(StreamEvent::Notice { request, text });
    }

    /// Set once the request is cancelled.
    pub fn stop(&self) -> &AtomicBool {
        &self.stop
    }
}

impl Runtime {
    /// A panic is logged and ends only `work`; a lock it poisoned is taken by the next as is.
    pub(super) fn spawn_worker<T>(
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
        self.start_numbered(name, None, move |runtime, _| request(runtime))
    }

    /// [`Runtime::start_request`], `request` handed its number; with `stop`, the flag
    /// [`Runtime::cancel_request`] sets until it answers.
    fn start_numbered(
        &self,
        name: &'static str,
        stop: Option<Arc<AtomicBool>>,
        request: impl FnOnce(&Runtime, u64) -> Result<Answer> + Send + 'static,
    ) -> u64 {
        let number = {
            let mut shared = self.lock();
            shared.requests += 1;
            let number = shared.requests;
            if let Some(stop) = stop {
                shared.stops.insert(number, stop);
            }
            number
        };
        let request = move |runtime: &Runtime| request(runtime, number);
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
            let mut shared = runtime.lock();
            shared.stops.remove(&number);
            shared.publish(event);
        });
        number
    }

    /// Stops the request with `number` if it can be and is still running; returns whether it was.
    pub fn cancel_request(&self, number: u64) -> bool {
        let stop = self.lock().stops.get(&number).cloned();
        if let Some(stop) = &stop {
            info!("Cancelling request {number}");
            stop.store(true, Ordering::SeqCst);
        }
        stop.is_some()
    }

    /// Logs `account` of `provider` in by `method` on a worker, answering
    /// [`Answer::LoggedIn`]; its notices arrive first, and cancelling it stops its waits and calls.
    pub fn start_login(&self, provider: ProviderKey, account: &str, method: Method) -> u64 {
        let account = account.to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        self.start_numbered("login", Some(stop), move |runtime, request| {
            transport::cancel_calls_on_this_thread(Arc::clone(&flag));
            info!(
                "Logging {:?} account {account:?} in by {method:?}",
                provider.label()
            );
            let notify = Notify {
                runtime: runtime.handle(),
                request,
                stop: flag,
            };
            (provider.adapter()).login(runtime, &account, method, &notify)?;
            Ok(Answer::LoggedIn)
        })
    }

    /// Logs `account` of `provider` out on a worker, answering [`Answer::LoggedOut`]; a revoke
    /// that failed is refused after the account is logged out regardless.
    pub fn start_logout(&self, provider: ProviderKey, account: &str) -> u64 {
        let account = account.to_owned();
        self.start_request("logout", move |runtime| {
            provider.adapter().logout(runtime, &account)?;
            Ok(Answer::LoggedOut)
        })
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
