use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use log::{Level, debug, log, warn};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chat::{self, Chat, Message, Named, Naming, Patch, token_count};
use crate::config::{Config, EndpointIntent, GenerationType, Kind, Protocol, Provider, ProviderKey};
use crate::context::{
    Estimator, Plan, ProviderCounts, Replan, Snapshot, collect_system_prompt_candidate,
    fetch_chat_connection_context_size, stamped_content_tokens, wants_context_size,
};
use crate::prompt::{Candidate, CandidateKind, Inputs, Macros, Role};
use crate::provider::{Adapter, Model, ModelProvider, bearer};
use crate::report::Chain;
use crate::settings_patch;
use crate::storage::Name;
use crate::transport::{self, Request, Stop};

use super::{Error, Result, Runtime};

const CONNECTION_TEST_MESSAGE: &str = "Reply with OK.";

const LOADED_MODEL: &str = "Loaded model";

#[derive(Default)]
pub(crate) struct ProviderState {
    pub(crate) fragment_counts: HashMap<(String, Option<String>, String), i64>,
    pub(crate) count_offsets: HashMap<String, i64>,
}

fn protocol_intent(protocol: Protocol) -> EndpointIntent {
    match protocol {
        Protocol::ChatCompletions => EndpointIntent::ChatCompletions,
        Protocol::TextCompletions => EndpointIntent::TextCompletions,
    }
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

struct Landing<'a> {
    runtime: &'a Runtime,
    chat_id: &'a str,
    ask: Option<u64>,
    fetched: Option<(Naming, Named)>,
}

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        if let Some(ask) = self.ask {
            self.runtime.lock().land_name(self.chat_id, ask, self.fetched.take());
        }
    }
}

pub struct Connection<'a> {
    pub(crate) runtime: &'a Runtime,
    pub(crate) chat: Chat,
    pub(crate) config: Config,
    pub(crate) key: ProviderKey,
    pub(super) stop: Stop,
    stamps: RefCell<HashMap<(Uuid, Uuid), (u32, chat::Hash)>>,
    urls: RefCell<HashMap<EndpointIntent, Option<String>>>,
    bodies: RefCell<HashMap<String, String>>,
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
            bodies: RefCell::new(HashMap::new()),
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

    pub(crate) fn api_key(&self) -> Result<String> {
        let account = self.setting("account");
        let key = if account.is_empty() { None } else { self.runtime.api_key(self.key, &account)? };
        match key {
            Some(key) => Ok(key),
            None if self.config.provider(self.key).category.auth_required() => Err(Error::ApiKeyRequired),
            None => Ok(String::new()),
        }
    }

    pub fn headers(&self) -> Result<Vec<(String, String)>> {
        Ok(bearer(&self.api_key()?))
    }

    pub(crate) fn model(&self) -> Option<String> {
        let model = self.setting("model");
        (!model.is_empty()).then_some(model)
    }

    pub(crate) fn http_get(&self, url: &str, error_message: &str) -> Result<String> {
        if let Some(body) = self.bodies.borrow().get(url) {
            return Ok(body.clone());
        }
        let body = self.runtime.http_get(url, &self.headers()?, error_message, &self.stop)?;
        self.bodies.borrow_mut().insert(url.to_owned(), body.clone());
        Ok(body)
    }

    pub(crate) fn http_post(&self, url: &str, content: &str, error_message: &str) -> Result<String> {
        Ok(self.runtime.http_post(url, &self.headers()?, content, error_message, &self.stop)?)
    }

    pub(super) fn request_url(&self) -> Result<String> {
        let protocol = self.chat.state.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        Ok(self.url(protocol_intent(protocol))?.expect("a provider has an endpoint for each protocol it speaks"))
    }

    pub fn freeze_prompt_snapshot(
        &self,
        chat: &Chat,
        request_type: GenerationType,
        source_turn: Option<Uuid>,
        replan: Option<Replan>,
    ) -> Result<Snapshot> {
        let estimator = Estimator { provider: self };
        let records = self.runtime.chat_records(&chat.id)?;
        let generation = (request_type, source_turn);
        Ok(estimator.freeze_prompt_snapshot((chat, None), &self.config, generation, replan, records.as_ref())?)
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
        request_type: GenerationType,
        source_turn: Option<Uuid>,
        replan: Option<Replan>,
    ) -> Result<(Request, Snapshot)> {
        let snapshot = self.freeze_prompt_snapshot(chat, request_type, source_turn, replan)?;
        self.encode_snapshot(snapshot)
    }

    pub(super) fn encode_snapshot(&self, snapshot: Snapshot) -> Result<(Request, Snapshot)> {
        let (url, adapter) = (self.request_url()?, self.adapter());
        let (label, prompt) = (adapter.key().label(), adapter.encode_request(&snapshot));
        let parse_error = move |json: &Value| adapter.parse_error(json);
        Ok((Request::new(&self.config.backend, label, &url, self.headers()?, prompt, parse_error), snapshot))
    }

    pub fn recover_overflow(
        &self,
        chat: &Chat,
        error: &transport::Error,
        snapshot: &Snapshot,
    ) -> Result<Option<(Request, Snapshot)>> {
        if snapshot.overflow_retry.is_some() || !self.adapter().recoverable_overflow(error, snapshot) {
            return Ok(None);
        }
        let replan = Some(Replan::Overflowed(snapshot));
        let (request, mut retry) =
            self.build_provider_request(chat, snapshot.request_type, snapshot.skipped_turn_id, replan)?;
        retry.overflow_retry = Some(error.to_string());
        Ok(Some((request, retry)))
    }

    pub fn connection_test_snapshot(&self) -> Result<Snapshot> {
        let protocol = self.chat.state.protocol(&self.config).ok_or(chat::Error::NoProvider)?;
        let mut chat = self.chat.clone();
        *chat.state.overrides_mut(Kind::samplers(protocol))? = Map::from_iter([("max_tokens".to_owned(), json!(1))]);
        let mut inputs = Inputs::freeze(&chat, &self.config)?;
        let macros = Macros::new(&inputs.persona, &inputs.character);
        inputs.expand_row_prefixes(&macros);
        let mut candidates = Vec::new();
        if protocol == Protocol::TextCompletions {
            collect_system_prompt_candidate(&mut candidates, &self.chat, &self.config, &macros)?;
        }
        candidates.push(Candidate {
            source_id: Some(self.chat.id.clone()),
            ..Candidate::new(CandidateKind::ChatMessage, Role::User, CONNECTION_TEST_MESSAGE.to_owned())
        });
        let plan = Plan::new(candidates);
        Ok(Snapshot::with_source(plan, inputs, None, GenerationType::Send, None, &self.chat.source))
    }

    pub fn test_connection(&self) -> Result<()> {
        self.headers()?;
        let request = self.encode_snapshot(self.connection_test_snapshot()?)?.0;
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
            price: None,
        });
        Ok(loaded.into_iter().chain(self.adapter().decode_model_list(&body)).collect())
    }

    pub(crate) fn listed_model(&self) -> Result<Option<Model>> {
        let (Some(model), Ok(Some(url))) = (self.model(), self.url(EndpointIntent::ModelList)) else {
            return Ok(None);
        };
        let body = self.http_get(&url, "Model listing failed.")?;
        Ok(self.adapter().decode_model_list(&body).into_iter().find(|entry| entry.id == model))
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
            && stamped_content_tokens(message).map(i64::from) != Some(count)
        {
            self.stamp(item, message, count);
        }
    }

    fn count_prompt(&self, snapshot: &Snapshot) -> Option<i64> {
        self.adapter().count_prompt(self, snapshot)
    }
}

impl Runtime {
    pub(crate) fn providers<R>(&self, f: impl FnOnce(&mut ProviderState) -> R) -> R {
        f(&mut self.lock().providers)
    }

    pub fn connection(&self, chat_id: &str) -> Result<Connection<'_>> {
        let shared = self.lock();
        Connection::new(self, shared.chat(chat_id).ok_or(Error::ChatNotLoaded)?, &shared.config)
    }

    pub fn default_connection(&self) -> Result<Connection<'_>> {
        let config = self.config();
        let mut chat = Chat::with_source(None, self.source.clone());
        chat.state = config.defaults.clone();
        Connection::new(self, &chat, &config)
    }

    pub fn list_model_providers(&self, provider: &Provider) -> Result<Vec<ModelProvider>> {
        let unavailable = Error::ModelProvidersUnavailable(provider.key);
        let endpoint = provider.endpoint(EndpointIntent::ModelProviderList).ok_or(unavailable)?;
        let url = provider.url(&provider.field("address"), &provider.field("port"), endpoint);
        let body = self.http_get(&url, &[], "Model provider listing failed.", &Stop::never())?;
        Ok(provider.key.adapter().decode_model_provider_list(&body))
    }

    pub(super) fn refresh_opening(
        &self,
        chat_id: &str,
        opening: Option<u64>,
        sizing: bool,
        ask: Option<u64>,
    ) -> Result<bool> {
        let mut landing = Landing { runtime: self, chat_id, ask, fetched: None };
        let connection = match self.connection(chat_id) {
            Err(Error::Chat(chat::Error::NoProvider)) => return Ok(false),
            Err(Error::ChatNotLoaded) if opening.is_some() => return Ok(false),
            connection => connection?,
        };
        let opening = opening.unwrap_or(connection.chat.opening);
        if connection.chat.opening != opening {
            return Ok(false);
        }
        let (chat, config) = (&connection.chat, &connection.config);
        let size = sizing.then(|| fetch_chat_connection_context_size(chat, config, &connection)).flatten();
        landing.fetched = ask.map(|_| {
            let (adapter, auth) = (connection.adapter(), self.storage.stamp(Name::Credentials));
            let name = if adapter.names_models() {
                connection.listed_model().map(|model| model.map(|model| model.name))
            } else {
                adapter.provider_model(&connection)
            };
            let named = learned(name, "Fetching the model name").map_or(Named::Failed(auth), Named::Answered);
            (chat.state.naming(config), named)
        });
        let mut shared = self.lock();
        let shared = &mut *shared;
        let open = match shared.open_chats.get_mut(chat_id) {
            Some(open) if open.opening == opening => open,
            None => {
                debug!("Dropped chat {chat_id}'s connection metadata: the chat was closed while it was fetched");
                return Ok(false);
            }
            Some(_) => {
                if size.is_some() || matches!(landing.fetched, Some((_, Named::Answered(_)))) {
                    warn!(
                        "Fetching chat {chat_id}'s connection metadata learned nothing: the chat \
                         was reopened while it was fetched"
                    );
                }
                return Ok(false);
            }
        };
        if let Some(size) = size.filter(|_| wants_context_size(open, &shared.config) == Some(true)) {
            open.set_setting(&shared.config, Kind::Connection, "context_size", &json!(size))?;
            shared.revise();
        }
        Ok(true)
    }

    pub fn test_chat_connection(&self, chat_id: &str) -> Result<()> {
        self.connection(chat_id)?.test_connection()?;
        let ask = self.lock().ask_name(chat_id, None).and_then(|(_, ask)| ask);
        self.refresh_opening(chat_id, None, true, ask).map(drop)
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
        let down = [
            transport::Error::EndpointRefused { message: None },
            transport::Error::EndpointUnavailable { label: "127.0.0.1:5001".to_owned(), seconds: 3 },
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
