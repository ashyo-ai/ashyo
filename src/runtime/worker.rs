use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::PoisonError;
use std::thread::{self, JoinHandle};

use log::{error, info};
use ratatui_explorer::FileExplorer;

use crate::auth::Method;
use crate::config::ProviderKey;
use crate::provider::{Model, ModelProvider};
use crate::transport::Stop;
use crate::view::BranchView;

use super::tasks::panic_message;
use super::{Connection, Error, Imported, Preview, Result, Runtime, StreamEvent};

#[derive(Debug)]
pub enum Answer {
    Models(Vec<Model>),
    ModelProviders(Vec<ModelProvider>),
    ConnectionTested,
    Inspection(Box<Preview>),
    LoggedIn,
    LoggedOut,
    Branched(Box<BranchView>),
    Listed(Result<Box<FileExplorer>, (PathBuf, io::Error)>),
    Saved(Saved),
    Transcribed(Result<Imported>),
    Read(String, Result<Vec<u8>>),
    Tail { text: String, cut: bool },
    Searched(Option<Vec<TreeRow>>),
    Alerted,
}

#[derive(Debug)]
pub enum Saved {
    Written(PathBuf),
    Exists(PathBuf),
    Failed(PathBuf, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub node: usize,
    pub via: Option<usize>,
    pub branch: bool,
    pub rails: Vec<bool>,
    pub on_path: bool,
    pub fold: Fold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    None,
    Closed,
    Open,
}

pub struct Notify {
    runtime: Runtime,
    request: u64,
    stop: Stop,
}

impl Notify {
    pub fn notice(&self, text: String) {
        let request = self.request;
        self.runtime.lock().publish(StreamEvent::Notice { request, text });
    }

    pub fn stop(&self) -> &Stop {
        &self.stop
    }
}

struct Working(Runtime);

impl Drop for Working {
    fn drop(&mut self) {
        *self.0.state.workers.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.state.worker_finished.notify_all();
    }
}

impl Runtime {
    pub(super) fn spawn_worker<T>(
        &self,
        name: &'static str,
        work: impl FnOnce(&Runtime) -> T + Send + 'static,
        done: impl FnOnce(&Runtime, Result<T>) + Send + 'static,
    ) -> JoinHandle<()> {
        let runtime = self.clone();
        *self.state.workers.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        thread::Builder::new()
            .name(format!("ashyo-worker {name}"))
            .spawn(move || {
                let working = Working(runtime);
                let runtime = &working.0;
                let worked = panic::catch_unwind(AssertUnwindSafe(|| work(runtime))).map_err(|payload| {
                    error!("[ashyo worker {name}] panicked: {}", panic_message(&*payload));
                    Error::Panicked(name)
                });
                done(runtime, worked);
            })
            .expect("the OS starts a thread")
    }

    pub fn wait_idle(&self) {
        let workers = self.state.workers.lock().unwrap_or_else(PoisonError::into_inner);
        let idle = self.state.worker_finished.wait_while(workers, |workers| *workers > 0);
        drop(idle.unwrap_or_else(PoisonError::into_inner));
    }

    pub fn start_request(
        &self,
        name: &'static str,
        request: impl FnOnce(&Runtime) -> Result<Answer> + Send + 'static,
    ) -> u64 {
        self.start_numbered(name, None, move |runtime, _| request(runtime))
    }

    fn start_numbered(
        &self,
        name: &'static str,
        stop: Option<Stop>,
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
            let event = match answered.flatten() {
                Ok(answer) => StreamEvent::Answered { request: number, answer },
                Err(error) => StreamEvent::Refused { request: number, error },
            };
            let mut shared = runtime.lock();
            shared.stops.remove(&number);
            shared.publish(event);
        });
        number
    }

    pub fn cancel_request(&self, number: u64) -> bool {
        let stop = self.lock().stops.get(&number).cloned();
        if let Some(stop) = &stop {
            info!("Cancelling request {number}");
            stop.cancel();
        }
        stop.is_some()
    }

    pub fn start_login(&self, provider: ProviderKey, account: &str, method: Method) -> u64 {
        let account = account.to_owned();
        let stop = Stop::cancellable();
        self.start_numbered("login", Some(stop.clone()), move |runtime, request| {
            info!("Logging {:?} account {account:?} in by {method:?}", provider.label());
            let notify = Notify { runtime: runtime.clone(), request, stop };
            (provider.adapter()).login(runtime, &account, method, &notify)?;
            Ok(Answer::LoggedIn)
        })
    }

    pub fn start_logout(&self, provider: ProviderKey, account: &str) -> u64 {
        let account = account.to_owned();
        self.start_request("logout", move |runtime| {
            provider.adapter().logout(runtime, &account)?;
            Ok(Answer::LoggedOut)
        })
    }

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
                Err(_) | Ok((_, Ok(false))) => return,
                Ok((chat_id, Ok(true))) => StreamEvent::Refreshed { chat_id },
                Ok((chat_id, Err(error))) => StreamEvent::RefreshFailed { chat_id, error },
            };
            runtime.lock().publish(event);
        });
    }

    pub(super) fn start_abort(&self, chat_id: &str) {
        let Some((chat, config)) = self.lock().aborts.get(chat_id).cloned() else {
            return;
        };
        let abort = move |runtime: &Runtime| {
            if let Ok(connection) = Connection::new(runtime, &chat, &config) {
                connection.adapter().abort_generation(&connection);
            }
        };
        self.spawn_worker("abort", abort, |_, _| {});
    }
}
