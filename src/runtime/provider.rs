use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::iter;

use log::{Level, debug, log, warn};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chat::{self, Chat, Message, Patch, token_count};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderKey};
use crate::context::{
    Calibration, Collector, Estimate, Estimator, Method, Overhead, ParityDeltas, Plan, ProviderCounts, Replan,
    RequestType, Snapshot, collect_system_prompt_candidate, fetch_chat_connection_context_size, stamped_content_tokens,
};
use crate::prompt::{Candidate, CandidateKind, Inputs, Macros, Role};
use crate::provider::{self, Adapter, Model, ModelProvider, Recovery};
use crate::report::Chain;
use crate::settings_patch;
use crate::transport::{self, ContentType, Request, Stop};

use super::{Error, Result, Runtime};

const CONNECTION_TEST_MESSAGE: &str = "Reply with OK.";

const LOADED_MODEL: &str = "Loaded model";

#[derive(Default)]
pub(crate) struct ProviderState {
    pub(crate) parity: ParityDeltas,
    pub(crate) calibration: Calibration,
    pub(crate) model_provider_names: HashMap<String, String>,
    pub(crate) fragment_counts: HashMap<(String, Option<String>, String), i64>,
    slots: HashMap<ProviderKey, Box<dyn Any + Send>>,
}

fn protocol_intent(protocol: Protocol) -> EndpointIntent {
    match protocol {
        Protocol::ChatCompletions => EndpointIntent::ChatCompletions,
        Protocol::TextCompletions => EndpointIntent::TextCompletions,
    }
}

pub fn endpoint_label(chat: &Chat, config: &Config) -> Option<String> {
    let protocol = chat.state.protocol(config)?;
    let url = chat.endpoint_url(config, protocol_intent(protocol)).ok()??;
    let (host, port) = transport::address(&url).ok()?;
    Some(transport::label(&host, port))
}

fn endpoint_down_or_stopped(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |error| error.source()).any(|error| {
        matches!(
            error.downcast_ref(),
            Some(
                transport::Error::EndpointRefused { .. }
                    | transport::Error::EndpointUnavailable { .. }
                    | transport::Error::Cancelled
            )
        )
    })
}

fn degraded(error: &(dyn std::error::Error + 'static), what: &str, outcome: &str) {
    let level = if endpoint_down_or_stopped(error) { Level::Debug } else { Level::Warn };
    log!(level, "{what} {outcome}: {}", Chain(error));
}

pub(crate) fn learned<T, E: std::error::Error + 'static>(result: Result<T, E>, what: &str) -> Option<T> {
    result.inspect_err(|error| degraded(error, what, "learned nothing")).ok()
}

pub(crate) fn counted<T, E: std::error::Error + 'static>(result: Result<T, E>, what: &str) -> Option<T> {
    result.inspect_err(|error| degraded(error, what, "fell back a rung")).ok()
}

pub(crate) fn stored_count(count: i64) -> u32 {
    u64::try_from(count).map_or(0, token_count)
}

pub struct Connection<'a> {
    pub(crate) runtime: &'a Runtime,
    pub(crate) chat: Chat,
    pub(crate) config: Config,
    pub(crate) key: ProviderKey,
    pub(super) stop: Stop,
    stamps: RefCell<HashMap<(Uuid, Uuid), (u32, chat::Hash)>>,
    urls: RefCell<HashMap<EndpointIntent, Option<String>>>,
}

impl<'a> Connection<'a> {
    pub fn new(runtime: &'a Runtime, chat: &Chat, config: &Config) -> Result<Connection<'a>> {
        let key = chat.state.provider(config).ok_or(chat::Error::NoProvider)?;
        Ok(Connection {
            runtime,
            chat: chat.without_turns(),
            config: config.clone(),
            key,
            stop: Stop::never(),
            stamps: RefCell::new(HashMap::new()),
            urls: RefCell::new(HashMap::new()),
        })
    }

    pub fn adapter(&self) -> &'static dyn Adapter {
        self.key.adapter()
    }

    pub(super) fn stamped(&self) -> HashSet<Uuid> {
        self.stamps.borrow().keys().map(|&(turn, _)| turn).collect()
    }

    pub(crate) fn url(&self, intent: EndpointIntent) -> Result<Option<String>> {
        if let Some(url) = self.urls.borrow().get(&intent) {
            return Ok(url.clone());
        }
        let url = self.chat.endpoint_url(&self.config, intent)?;
        self.urls.borrow_mut().insert(intent, url.clone());
        Ok(url)
    }

    pub(crate) fn setting(&self, key: &str) -> String {
        self.chat
            .state
            .setting(&self.config, Kind::Connection, key)
            .ok()
            .and_then(|setting| setting.value.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    pub fn account(&self) -> Option<String> {
        let account = self.setting("account");
        (!account.is_empty()).then_some(account)
    }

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

    pub(crate) fn model(&self) -> Option<String> {
        let model = self.setting("model");
        (!model.is_empty()).then_some(model)
    }

    pub(crate) fn http_get(&self, url: &str, error_message: &str) -> Result<String> {
        let headers = self.adapter().headers(self)?;
        Ok(self.runtime.http_get(url, &headers, error_message, &self.stop)?)
    }

    pub(crate) fn http_post(&self, url: &str, content: &str, error_message: &str) -> Result<String> {
        let headers = self.adapter().headers(self)?;
        let body = (ContentType::Json, content);
        Ok(self.runtime.http_post(url, &headers, body, error_message, &self.stop)?)
    }

    pub(super) fn request_url(&self) -> Result<String> {
        let protocol = self.chat.state.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        Ok(self.url(protocol_intent(protocol))?.expect("a provider has an endpoint for each protocol it speaks"))
    }

    fn request(&self, prompt: String) -> Result<Request> {
        let url = self.request_url()?;
        let adapter = self.adapter();
        let headers = adapter.headers(self)?;
        let backend = &self.config.backend;
        let request = Request::new(backend, adapter.key().label(), &url, headers, prompt, move |json: &Value| {
            adapter.parse_error(json)
        });
        Ok(request.decoding(move |event| adapter.decode_event(event)))
    }

    pub fn freeze_prompt_snapshot(
        &self,
        chat: &Chat,
        request_type: RequestType,
        source_turn: Option<Uuid>,
        prompt: Option<&str>,
        replan: Option<Replan>,
    ) -> Result<Snapshot> {
        let parity = self.runtime.providers(|state| state.parity.clone());
        let estimator = Estimator { provider: self, vocabularies: &self.runtime.vocabularies };
        let records = self.runtime.chat_records(&chat.id)?;
        let generation = (request_type, source_turn);
        let planned = (chat, None, prompt);
        Ok(estimator.freeze_prompt_snapshot(planned, &self.config, &parity, generation, replan, records.as_ref())?)
    }

    pub fn stamp_counted(&self) {
        let stamps = self.stamps.borrow();
        if stamps.is_empty() {
            return;
        }
        if let Some(chat) = self.runtime.lock().open_chat(&self.chat.id) {
            chat.stamp_content_tokens(&stamps);
        }
    }

    pub fn build_provider_request(
        &self,
        chat: &Chat,
        request_type: RequestType,
        source_turn: Option<Uuid>,
        prompt: Option<&str>,
        replan: Option<Replan>,
    ) -> Result<(Request, Snapshot)> {
        let snapshot = self.freeze_prompt_snapshot(chat, request_type, source_turn, prompt, replan)?;
        self.encode_snapshot(snapshot)
    }

    pub(super) fn encode_snapshot(&self, snapshot: Snapshot) -> Result<(Request, Snapshot)> {
        Ok((self.request(self.adapter().encode_request(&snapshot))?, snapshot))
    }

    pub fn recover(
        &self,
        chat: &Chat,
        error: &transport::Error,
        snapshot: &Snapshot,
        (source_turn, prompt): (Option<Uuid>, Option<&str>),
    ) -> Result<Option<(Request, Snapshot)>> {
        let replanned = snapshot.overflow_retry.is_some();
        match self.adapter().recover(self, error, snapshot) {
            Recovery::Resend if !snapshot.resent && !replanned => {
                let request = self.request(self.adapter().encode_request(snapshot))?;
                let retry = Snapshot { resent: true, ..snapshot.clone() };
                Ok(Some((request, retry)))
            }
            Recovery::Replan if !replanned => {
                let replan = Some(Replan::Overflowed(snapshot));
                let (request, mut retry) =
                    self.build_provider_request(chat, snapshot.request_type, source_turn, prompt, replan)?;
                retry.overflow_retry = Some(error.to_string());
                retry.resent = snapshot.resent;
                Ok(Some((request, retry)))
            }
            Recovery::No | Recovery::Resend | Recovery::Replan => Ok(None),
        }
    }

    pub fn connection_test_snapshot(&self) -> Result<Snapshot> {
        let protocol = self.chat.state.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        let mut chat = self.chat.clone();
        *chat.state.overrides_mut(Kind::samplers(protocol))? = Map::from_iter([("max_tokens".to_owned(), json!(1))]);
        let mut inputs = Inputs::freeze(&chat, &self.config)?;
        let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, iter::empty());
        inputs.expand_row_prefixes(&macros);
        let mut candidates = Vec::new();
        if protocol == Protocol::TextCompletions {
            collect_system_prompt_candidate(&mut candidates, &self.chat, &self.config, &macros)?;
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
        let plan = Plan::new(candidates);
        Ok(Snapshot::with_source(plan, inputs, None, RequestType::Completion, None, &self.chat.source))
    }

    pub fn test_connection(&self) -> Result<()> {
        self.adapter().headers(self)?;
        let snapshot = self.connection_test_snapshot()?;
        let request = self.request(self.adapter().encode_request(&snapshot))?;
        drop(self.runtime.send_request(&request)?);
        Ok(())
    }

    pub fn list_models(&self) -> Result<Vec<Model>> {
        let unavailable = Error::ModelPickerUnavailable(self.key);
        let url = self.url(EndpointIntent::ModelList)?.ok_or(unavailable)?;
        let body = self.http_get(&url, "Model listing failed.")?;
        let loaded = (self.adapter().offers_loaded_model()).then(|| Model {
            id: String::new(),
            name: LOADED_MODEL.to_owned(),
            context_length: None,
        });
        Ok(loaded.into_iter().chain(self.adapter().decode_model_list(self.runtime, &body)).collect())
    }

    pub(crate) fn resolve_content_tokens(&self, item: &Candidate) -> Option<i64> {
        let message = item.source_message.as_ref()?;
        if let Some(count) = stamped_content_tokens(message) {
            return Some(i64::from(count));
        }
        let count = self.adapter().count_content_tokens(self, &message.content)?;
        self.stamp(item, message, count);
        Some(count)
    }

    fn stamp(&self, item: &Candidate, message: &Message, count: i64) {
        if let Some(turn) = item.parent_id.as_deref().and_then(|id| Uuid::try_parse(id).ok()) {
            let stamp = (stored_count(count), message.content.hash());
            self.stamps.borrow_mut().insert((turn, message.id), stamp);
        }
    }
}

impl ProviderCounts for Connection<'_> {
    fn max_context_size(&self) -> Option<i64> {
        self.adapter().max_context_size(self)
    }

    fn count_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.adapter().count_item(self, inputs, items, index)
    }

    fn count_envelope(&self, inputs: &Inputs, item: &Candidate) -> Option<i64> {
        self.adapter().count_envelope(self, inputs, item)
    }

    fn store_count(&self, item: &Candidate, count: i64) {
        if let Some(message) = &item.source_message
            && !item.rewritten()
            && stamped_content_tokens(message).map(i64::from) != Some(count)
        {
            self.stamp(item, message, count);
        }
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
    pub(crate) fn providers<R>(&self, f: impl FnOnce(&mut ProviderState) -> R) -> R {
        f(&mut self.lock().providers)
    }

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

    pub fn default_connection(&self) -> Result<Connection<'_>> {
        let config = self.config();
        let mut chat = Chat::with_source(None, self.source.clone());
        chat.state = config.defaults.clone();
        Connection::new(self, &chat, &config)
    }

    pub(super) fn stamp_content_tokens(&self, chat_id: &str, message_id: Uuid, tokens: u32, hash: chat::Hash) -> bool {
        self.lock().open_chat(chat_id).is_some_and(|chat| chat.stamp_message(message_id, tokens, hash))
    }

    pub(super) fn fetch_model_provider_list(
        &self,
        provider: &Provider,
        stop: &Stop,
    ) -> Result<Option<Vec<ModelProvider>>> {
        let Some(url) = provider.endpoint_url(EndpointIntent::ModelProviderList) else {
            return Ok(None);
        };
        let body = self.http_get(&url, &[], "Model provider listing failed.", stop)?;
        Ok(Some(provider.key.adapter().decode_model_provider_list(&body)))
    }

    pub fn list_model_providers(&self, provider: &Provider) -> Result<Vec<ModelProvider>> {
        let providers = self
            .fetch_model_provider_list(provider, &Stop::never())?
            .ok_or(Error::ModelProvidersUnavailable(provider.key))?;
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

    pub fn refresh_chat_connection_metadata(&self, chat_id: &str) -> Result<()> {
        self.refresh_opening(chat_id, None).map(drop)
    }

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
            let fetched = self.fetch_model_provider_list(connection.config.provider(connection.key), &connection.stop);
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
            shared.revise();
        }
        let names = &mut shared.providers.model_provider_names;
        for provider in providers.into_iter().flatten() {
            names.insert(provider.id, provider.name);
        }
        Ok(true)
    }

    pub fn test_chat_connection(&self, chat_id: &str) -> Result<()> {
        self.connection(chat_id)?.test_connection()?;
        self.refresh_chat_connection_metadata(chat_id)
    }

    pub fn list_library_connection_models(
        &self,
        name: Option<&str>,
        values: &Map<String, Value>,
    ) -> Result<Vec<Model>> {
        let config = self.config();
        let mut chat = Chat::with_source(None, self.source.clone());
        let patch = settings_patch!(
            connection_preset: Patch::from(name.map(str::to_owned)),
            connection_overrides: values.clone(),
        );
        chat.update_settings(&mut config.clone(), &patch)?;
        Connection::new(self, &chat, &config)?.list_models()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_unavailable_or_cancelled_endpoint_anywhere_in_the_causes_is_down_or_stopped_and_nothing_else() {
        let label = || "127.0.0.1:5001".to_owned();
        let down = [
            transport::Error::EndpointRefused { label: label(), message: None },
            transport::Error::EndpointUnavailable { label: label(), message: None, seconds: 3 },
            transport::Error::Cancelled,
        ];
        for error in down {
            assert!(endpoint_down_or_stopped(&error), "{error}");
            assert!(endpoint_down_or_stopped(&Error::from(error)), "as a cause");
        }
        let failed = transport::Error::RequestFailed { message: String::new(), status: 500, body: String::new() };
        for error in [transport::Error::Stalled, failed] {
            assert!(!endpoint_down_or_stopped(&Error::from(error)));
        }
    }
}
