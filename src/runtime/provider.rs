//! Provider requests, connection tests, and fetches.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use log::{Level, debug, log, warn};
use serde_json::{Map, Value, json};

use crate::chat::{self, Chat, Message};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderKey};
use crate::context::{
    Calibration, Collector, Estimate, Estimator, Method, Overhead, ParityDeltas, Plan, ProviderCounts, RequestType,
    Snapshot, collect_system_prompt_candidate, fetch_chat_connection_context_size, freeze_context_budget,
    hash_context_content,
};
use crate::prompt::{Candidate, CandidateKind, Inputs, Role};
use crate::provider::{self, Adapter, Model, ModelProvider, Recovery};
use crate::report::Chain;
use crate::settings_patch;
use crate::transport::{self, ContentType, Request};

use super::{Error, Result, Runtime};

const CONNECTION_TEST_MESSAGE: &str = "Reply with OK.";

/// What the adapters learn from the backends, kept for the session.
#[derive(Default)]
pub(crate) struct ProviderState {
    /// How far each prompt shape's backend count came out from its measured count.
    pub(crate) parity: ParityDeltas,
    /// The envelopes sampled from reported usage.
    pub(crate) calibration: Calibration,
    /// The names of the providers a provider routes to, by slug.
    pub(crate) model_provider_names: HashMap<String, String>,
    /// What only one adapter reads or writes, by its provider.
    slots: HashMap<ProviderKey, Box<dyn Any + Send>>,
}

fn protocol_intent(protocol: Protocol) -> EndpointIntent {
    match protocol {
        Protocol::ChatCompletions => EndpointIntent::ChatCompletions,
        Protocol::TextCompletions => EndpointIntent::TextCompletions,
    }
}

/// Whether `error` or a source of it is an endpoint refusing or not answering, which the endpoint
/// reports itself.
fn endpoint_down(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |error| error.source()).any(|error| {
        matches!(
            error.downcast_ref(),
            Some(transport::Error::EndpointRefused { .. } | transport::Error::EndpointUnavailable { .. })
        )
    })
}

/// `warn` for what degraded the endpoint did not already report, else `debug`.
fn degraded(error: &(dyn std::error::Error + 'static), what: &str, outcome: &str) {
    let level = if endpoint_down(error) { Level::Debug } else { Level::Warn };
    log!(level, "{what} {outcome}: {}", Chain(error));
}

/// None when it failed, logged as `what` learning nothing.
pub(crate) fn learned<T, E: std::error::Error + 'static>(result: Result<T, E>, what: &str) -> Option<T> {
    result.inspect_err(|error| degraded(error, what, "learned nothing")).ok()
}

/// None when it failed, logged as `what` falling back a rung.
pub(crate) fn counted<T, E: std::error::Error + 'static>(result: Result<T, E>, what: &str) -> Option<T> {
    result.inspect_err(|error| degraded(error, what, "fell back a rung")).ok()
}

/// A count as a message keeps it, none below zero.
pub(crate) fn stored_count(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

/// Binds a chat to its provider as of the connection's making; the chat's [`ProviderCounts`].
pub struct Connection<'a> {
    pub(crate) runtime: &'a Runtime,
    pub(crate) chat: Chat,
    pub(crate) config: Config,
    pub(crate) key: ProviderKey,
    /// Each with the hash of the content it counted, by message id.
    stamps: RefCell<HashMap<String, (i64, String)>>,
}

impl<'a> Connection<'a> {
    /// Works on copies of `chat` and `config`; the connection needs a provider.
    pub fn new(runtime: &'a Runtime, chat: &Chat, config: &Config) -> Result<Connection<'a>> {
        let key = chat.provider(config).ok_or(chat::Error::NoProvider)?;
        Ok(Connection {
            runtime,
            chat: chat.clone(),
            config: config.clone(),
            key,
            stamps: RefCell::new(HashMap::new()),
        })
    }

    pub fn key(&self) -> ProviderKey {
        self.key
    }

    /// The adapter speaking to the connection's provider.
    pub fn adapter(&self) -> &'static dyn Adapter {
        self.key.adapter()
    }

    pub(super) fn stamped(&self) -> HashSet<String> {
        self.stamps.borrow().keys().cloned().collect()
    }

    /// None when the provider has no endpoint with `intent`.
    pub(crate) fn url(&self, intent: EndpointIntent) -> Result<Option<String>> {
        Ok(self.chat.endpoint_url(&self.config, intent)?)
    }

    /// The connection setting `key` as text; empty when it has none.
    pub(crate) fn setting(&self, key: &str) -> String {
        self.chat
            .setting(&self.config, Kind::Connection, key)
            .ok()
            .and_then(|setting| setting.value.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The effective `account` setting; none when the connection names none.
    pub fn account(&self) -> Option<String> {
        let account = self.setting("account");
        (!account.is_empty()).then_some(account)
    }

    /// The effective account's API key from `auth.json`, empty, and no `Authorization` sent, for
    /// a provider that needs none; a provider that needs one refuses without it, and an account
    /// the provider lacks is refused.
    pub(crate) fn api_key(&self) -> Result<String> {
        let key = match self.account() {
            Some(account) => self.runtime.api_key(self.key, &account)?,
            None => None,
        };
        match key {
            Some(key) => Ok(key),
            None if self.config.provider(self.key).category.auth_required() => Err(Error::ApiKeyRequired),
            None => Ok(String::new()),
        }
    }

    /// None when it has none.
    pub(crate) fn model(&self) -> Option<String> {
        let model = self.setting("model");
        (!model.is_empty()).then_some(model)
    }

    /// [`Runtime::http_get`] with the adapter's headers.
    pub(crate) fn http_get(&self, url: &str, error_message: &str) -> Result<String> {
        let headers = self.adapter().headers(self)?;
        Ok(self.runtime.http_get(url, &headers, error_message)?)
    }

    /// [`Runtime::http_post`] of a JSON body with the adapter's headers.
    pub(crate) fn http_post(&self, url: &str, content: &str, error_message: &str) -> Result<String> {
        let headers = self.adapter().headers(self)?;
        let body = (ContentType::Json, content);
        Ok(self.runtime.http_post(url, &headers, body, error_message)?)
    }

    /// With the adapter's headers; reads an error body and the stream as the provider does.
    fn request(&self, prompt: String) -> Result<Request> {
        let protocol = self.chat.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        let url = self.url(protocol_intent(protocol))?.expect("a provider has an endpoint for each protocol it speaks");
        let adapter = self.adapter();
        let headers = adapter.headers(self)?;
        let backend = &self.config.backend;
        let request = Request::new(backend, adapter.label(), &url, headers, prompt, move |json: &Value| {
            adapter.parse_error(json)
        });
        Ok(request.decoding(move |event| adapter.decode_event(event)))
    }

    /// Leaves out `source_turn` for a swipe; `overflow_retry` plans within one margin less.
    pub fn freeze_prompt_snapshot(
        &self,
        request_type: RequestType,
        source_turn: Option<&str>,
        overflow_retry: bool,
    ) -> Result<Snapshot> {
        let skipped_turn = match request_type {
            RequestType::CompletionSwipe => source_turn,
            RequestType::Completion | RequestType::CompletionContinue => None,
        };
        let (chat, config) = (&self.chat, &self.config);
        let inputs = Inputs::freeze(chat, config)?;
        let parity = self.runtime.providers(|state| state.parity.clone());
        let budget = freeze_context_budget(chat, config, &inputs, &parity)?;
        let mut snapshot = Snapshot::new(chat, config, inputs, budget, request_type, skipped_turn)?;
        let estimator = Estimator { provider: self, vocabularies: &self.runtime.vocabularies };
        estimator.estimate_prompt_snapshot(&mut snapshot);
        estimator.plan_prompt_snapshot(&mut snapshot, overflow_retry)?;
        Ok(snapshot)
    }

    pub fn build_provider_request(
        &self,
        request_type: RequestType,
        source_turn: Option<&str>,
        overflow_retry: bool,
    ) -> Result<(Request, Snapshot)> {
        let snapshot = self.freeze_prompt_snapshot(request_type, source_turn, overflow_retry)?;
        let request = self.request(self.adapter().encode_request(&snapshot))?;
        Ok((request, snapshot))
    }

    /// As the adapter recovers from `error`: the same body with fresh headers, marked resent, or
    /// a replan within one margin less; none when it does not, or has recovered so already, a
    /// resend only before a replan.
    pub fn recover(
        &self,
        error: &transport::Error,
        snapshot: &Snapshot,
        source_turn: Option<&str>,
    ) -> Result<Option<(Request, Snapshot)>> {
        let replanned = snapshot.overflow_retry.is_some();
        match self.adapter().recover(self, error, snapshot) {
            Recovery::Resend if !snapshot.resent && !replanned => {
                let request = self.request(self.adapter().encode_request(snapshot))?;
                let retry = Snapshot { resent: true, ..snapshot.clone() };
                Ok(Some((request, retry)))
            }
            Recovery::Replan if !replanned => {
                let (request, mut retry) = self.build_provider_request(snapshot.request_type, source_turn, true)?;
                retry.overflow_retry = Some(error.to_string());
                retry.resent = snapshot.resent;
                Ok(Some((request, retry)))
            }
            Recovery::No | Recovery::Resend | Recovery::Replan => Ok(None),
        }
    }

    /// Text completions add the system prompt; the samplers are overridden to allow a single token.
    pub fn connection_test_snapshot(&self) -> Result<Snapshot> {
        let protocol = self.chat.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        let mut candidates = Vec::new();
        if protocol == Protocol::TextCompletions {
            collect_system_prompt_candidate(&mut candidates, &self.chat, &self.config)?;
        }
        candidates.push(Candidate {
            source_id: Some(self.chat.id.clone()),
            ..Candidate::new(
                CandidateKind::ChatMessage,
                Role::User,
                CONNECTION_TEST_MESSAGE.to_owned(),
                0,
                Collector::ConnectionTest,
            )
        });
        let mut chat = self.chat.clone();
        let samplers = &mut chat.state.samplers;
        let selection = match protocol {
            Protocol::ChatCompletions => &mut samplers.chat_completions,
            Protocol::TextCompletions => &mut samplers.text_completions,
        };
        selection.overrides = Map::from_iter([("max_tokens".to_owned(), json!(1))]);
        let inputs = Inputs::freeze(&chat, &self.config)?;
        Ok(Snapshot::from_plan(Plan::new(candidates), inputs, None, RequestType::Completion, None))
    }

    /// A provider that needs a credential refuses to without one, as every request does.
    pub fn test_connection(&self) -> Result<()> {
        self.adapter().headers(self)?;
        let snapshot = self.connection_test_snapshot()?;
        let request = self.request(self.adapter().encode_request(&snapshot))?;
        drop(self.runtime.send_request(&request)?);
        Ok(())
    }

    /// Records what the listing teaches; a provider without a model-list endpoint refuses.
    pub fn list_models(&self) -> Result<Vec<Model>> {
        let unavailable = Error::ModelPickerUnavailable(self.key);
        let url = self.url(EndpointIntent::ModelList)?.ok_or(unavailable)?;
        let body = self.http_get(&url, "Model listing failed.")?;
        Ok(self.adapter().decode_model_list(self.runtime, &body))
    }

    /// Cached while the content is unchanged, else the backend's count stamped on the open chat.
    pub(crate) fn resolve_content_tokens(&self, message: &Message) -> Option<i64> {
        let content = message.content();
        let hash = hash_context_content(content);
        let id = message.id();
        if let Some((count, stamped)) = self.stamps.borrow().get(id)
            && *stamped == hash
        {
            return Some(*count);
        }
        if let (Some(count), Some(counted)) = message.content_tokens()
            && counted == hash
        {
            return i64::try_from(count).ok();
        }
        let count = self.adapter().count_content_tokens(self, content)?;
        self.stamps.borrow_mut().insert(id.to_owned(), (count, hash.clone()));
        self.runtime.stamp_content_tokens(&self.chat.id, id, stored_count(count), hash);
        Some(count)
    }
}

impl ProviderCounts for Connection<'_> {
    fn max_context_size(&self) -> Option<i64> {
        self.adapter().max_context_size(self)
    }

    fn count_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.adapter().count_item(self, inputs, items, index)
    }

    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        self.adapter().count_prompt(self, snapshot)
    }

    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        self.adapter().estimate_overhead(self.runtime, snapshot)
    }

    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        provider::select_tokenizer_vocabulary(self.adapter(), self.runtime, inputs)
    }
}

impl Runtime {
    /// The state shared among the adapters, locked only while `f` runs.
    pub(crate) fn providers<R>(&self, f: impl FnOnce(&mut ProviderState) -> R) -> R {
        f(&mut self.lock().providers)
    }

    /// The session's parity deltas, locked only while `f` runs.
    pub fn parity<R>(&self, f: impl FnOnce(&mut ParityDeltas) -> R) -> R {
        f(&mut self.lock().providers.parity)
    }

    /// The slot only the adapter of `key` reads or writes, made on first use; locked only while
    /// `f` runs.
    pub(crate) fn provider_state<T: Default + Send + 'static, R>(
        &self,
        key: ProviderKey,
        f: impl FnOnce(&mut T) -> R,
    ) -> R {
        self.providers(|state| {
            let slot = (state.slots).entry(key).or_insert_with(|| Box::new(T::default()));
            f(slot.downcast_mut().expect("an adapter's slot holds the state it made it with"))
        })
    }

    pub fn connection(&self, chat_id: &str) -> Result<Connection<'_>> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        Connection::new(self, chat, &config)
    }

    /// As a new chat would start with it.
    pub fn default_connection(&self) -> Result<Connection<'_>> {
        let config = self.config();
        let mut chat = Chat::new(None);
        chat.state = config.defaults.clone();
        Connection::new(self, &chat, &config)
    }

    /// Only if the content still hashes to `hash`; returns whether it did.
    pub(super) fn stamp_content_tokens(&self, chat_id: &str, message_id: &str, tokens: u64, hash: String) -> bool {
        let mut shared = self.lock();
        let Some(chat) = shared.open_chat(chat_id) else {
            return false;
        };
        let message = chat
            .turns
            .iter_mut()
            .flat_map(|turn| turn.alternates.iter_mut())
            .find(|message| message.id() == message_id);
        match message {
            Some(message) if hash_context_content(message.content()) == hash => {
                message.stamp_content_tokens(tokens, hash);
                true
            }
            _ => false,
        }
    }

    /// At the provider's own address without an API key.
    pub(super) fn fetch_model_provider_list(&self, provider: &Provider) -> Result<Option<Vec<ModelProvider>>> {
        let Some(url) = provider.endpoint_url(EndpointIntent::ModelProviderList) else {
            return Ok(None);
        };
        let body = self.http_get(&url, &[], "Model provider listing failed.")?;
        Ok(Some(provider.key.adapter().decode_model_provider_list(&body)))
    }

    /// Records their names; a provider without a model-provider-list endpoint refuses.
    pub fn list_model_providers(&self, provider: &Provider) -> Result<Vec<ModelProvider>> {
        let providers =
            self.fetch_model_provider_list(provider)?.ok_or(Error::ModelProvidersUnavailable(provider.key))?;
        self.record_model_provider_names(&providers);
        Ok(providers)
    }

    pub(super) fn record_model_provider_names(&self, providers: &[ModelProvider]) {
        let mut shared = self.lock();
        let names = &mut shared.providers.model_provider_names;
        for provider in providers {
            names.insert(provider.id.clone(), provider.name.clone());
        }
    }

    pub(super) fn model_provider_names_missing(&self) -> bool {
        self.lock().providers.model_provider_names.is_empty()
    }

    /// Learns context size and routed provider names only while the same opening stays open.
    pub fn refresh_chat_connection_metadata(&self, chat_id: &str) -> Result<()> {
        self.refresh_opening(chat_id, None).map(drop)
    }

    /// With `opening` none, whichever opening; false when no provider or the opening changed.
    pub(super) fn refresh_opening(&self, chat_id: &str, opening: Option<u64>) -> Result<bool> {
        let connection = match self.connection(chat_id) {
            Err(Error::Chat(chat::Error::NoProvider)) => return Ok(false),
            Err(Error::ChatNotLoaded) if opening.is_some() => return Ok(false),
            connection => connection?,
        };
        let opening = opening.unwrap_or(connection.chat.opening);
        if connection.chat.opening != opening {
            return Ok(false);
        }
        let size = fetch_chat_connection_context_size(&connection.chat, &connection.config, &connection);
        let providers = if self.model_provider_names_missing() {
            let fetched = self.fetch_model_provider_list(connection.config.provider(connection.key));
            learned(fetched, "Fetching the model providers").flatten()
        } else {
            None
        };
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = match shared.open_chat(chat_id) {
            Some(chat) if chat.opening == opening => chat,
            None => {
                debug!("Dropped chat {chat_id}'s connection metadata: the chat was closed while it was fetched");
                return Ok(false);
            }
            Some(_) => {
                if size.is_some() || providers.is_some() {
                    warn!(
                        "Fetching chat {chat_id}'s connection metadata learned nothing: the chat \
                         was reopened while it was fetched"
                    );
                }
                return Ok(false);
            }
        };
        if let Some(size) = size {
            let config = &connection.config;
            chat.set_setting(config, Kind::Connection, "context_size", &json!(size))?;
        }
        let names = &mut shared.providers.model_provider_names;
        for provider in providers.into_iter().flatten() {
            names.insert(provider.id, provider.name);
        }
        Ok(true)
    }

    /// As [`Connection::test_connection`], then refresh what it reports.
    pub fn test_chat_connection(&self, chat_id: &str) -> Result<()> {
        self.connection(chat_id)?.test_connection()?;
        self.refresh_chat_connection_metadata(chat_id)
    }

    /// Of the named connection preset, or the default connection, with `values` set on it.
    pub fn list_library_connection_models(
        &self,
        name: Option<&str>,
        values: &Map<String, Value>,
    ) -> Result<Vec<Model>> {
        let config = self.config();
        let mut chat = Chat::new(None);
        let patch = settings_patch!(
            connection_preset: Some(name.map(str::to_owned)),
            connection_overrides: values.clone(),
        );
        chat.update_settings(&mut config.clone(), &patch)?;
        Connection::new(self, &chat, &config)?.list_models()
    }
}
