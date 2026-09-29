
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use log::warn;
use serde_json::{Map, Value, json};

use crate::chat::{self, Chat, Message, ModelMessage, SettingsPatch};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderKey};
use crate::context::{
    Calibration, Collector, Estimate, Estimator, Fit, Method, Overhead, ParityDeltas, Plan,
    ProviderCounts, Ratio, RequestType, Snapshot, collect_system_prompt_candidate,
    fetch_chat_connection_context_size, freeze_context_budget, hash_context_content,
    sum_tokenized_context_items,
};
use crate::prompt::{Candidate, CandidateKind, Inputs, Role};
use crate::provider::{
    self, Model, ModelProvider, decode_count, decode_current_model, decode_model_list,
    decode_model_provider_list, encode_token_count, envelope_candidate_providers,
    render_proxy_prompt,
};
use crate::report::Chain;
use crate::tokenizer::{ModelSlugs, select_tokenizer_vocabulary};
use crate::transport::{self, Request};

use super::{Error, Result, Runtime};

/// The message the connection test sends.
const CONNECTION_TEST_MESSAGE: &str = "Reply with OK.";

/// What the adapters learn from the backends, kept for the session.
#[derive(Debug, Default)]
pub(super) struct ProviderState {
    /// The canonical slug of each model OpenRouter lists.
    model_slugs: ModelSlugs,
    /// The name of each provider OpenRouter routes to, by slug.
    model_provider_names: HashMap<String, String>,
    /// The envelopes sampled from OpenRouter's reported usage.
    calibration: Calibration,
    /// How far each prompt shape's backend count came out from its measured count.
    parity: ParityDeltas,
    /// What koboldcpp counts for empty text, the count its text counts include, by token-count
    /// URL.
    count_offsets: HashMap<String, i64>,
    /// What koboldcpp counts for each text, by token-count URL and content hash.
    fragment_counts: HashMap<(String, String), i64>,
}

/// The endpoint a request speaking `protocol` posts to.
fn protocol_intent(protocol: Protocol) -> EndpointIntent {
    match protocol {
        Protocol::ChatCompletions => EndpointIntent::ChatCompletions,
        Protocol::TextCompletions => EndpointIntent::TextCompletions,
    }
}

/// `result`'s value; none when it failed, the failure logged at `warn` as `what` learning
/// nothing.
pub(super) fn learned<T, E: std::error::Error + 'static>(
    result: Result<T, E>,
    what: &str,
) -> Option<T> {
    result
        .inspect_err(|error| warn!("{what} learned nothing: {}", Chain(error)))
        .ok()
}

/// `result`'s value; none when it failed, the failure logged at `warn` as `what` falling back
/// a rung.
fn counted<T, E: std::error::Error + 'static>(result: Result<T, E>, what: &str) -> Option<T> {
    result
        .inspect_err(|error| warn!("{what} fell back a rung: {}", Chain(error)))
        .ok()
}

/// A count as a message keeps it, none below zero.
pub(super) fn stored_count(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

/// A chat's connection and the provider it names, as they were when the adapter was made,
/// reaching the provider's backend through the runtime. It is the [`ProviderCounts`] of the
/// chat's generations.
pub struct Adapter<'a> {
    pub(super) runtime: &'a Runtime,
    pub(super) chat: Chat,
    pub(super) config: Config,
    pub(super) provider: ProviderKey,
    /// The content token counts this adapter stamped, by message id, each with the hash of the
    /// content it counted.
    stamps: RefCell<HashMap<String, (i64, String)>>,
}

impl<'a> Adapter<'a> {
    /// An adapter for the connection of a copy of `chat` under a copy of `config`, reaching its
    /// backend through `runtime`. The connection needs a provider.
    pub fn new(runtime: &'a Runtime, chat: &Chat, config: &Config) -> Result<Adapter<'a>> {
        let provider = chat.provider(config).ok_or(chat::Error::NoProvider)?;
        Ok(Adapter {
            runtime,
            chat: chat.clone(),
            config: config.clone(),
            provider,
            stamps: RefCell::new(HashMap::new()),
        })
    }

    /// The ids of the messages whose content count this adapter stamped.
    pub(super) fn stamped(&self) -> HashSet<String> {
        self.stamps.borrow().keys().cloned().collect()
    }

    /// The URL of the connection's endpoint with `intent`, if the provider has one.
    fn url(&self, intent: EndpointIntent) -> Result<Option<String>> {
        Ok(self.chat.endpoint_url(&self.config, intent)?)
    }

    /// The connection's text setting `key`, empty when it has none.
    fn connection_text(&self, key: &str) -> String {
        self.chat
            .setting(&self.config, Kind::Connection, key)
            .ok()
            .and_then(|setting| setting.value.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    fn api_key(&self) -> String {
        self.connection_text("api_key")
    }

    /// The connection's model, if it names one.
    fn model(&self) -> Option<String> {
        let model = self.connection_text("model");
        (!model.is_empty()).then_some(model)
    }

    /// A request posting `prompt` to the endpoint of the connection's protocol, reading an
    /// error body as the provider does.
    fn request(&self, prompt: String) -> Result<Request> {
        let protocol = self
            .chat
            .protocol(&self.config)
            .ok_or(chat::Error::NoProvider)?;
        let url = self
            .url(protocol_intent(protocol))?
            .expect("a provider has an endpoint for each protocol it speaks");
        Ok(Request::new(
            &self.config.backend,
            &url,
            &self.api_key(),
            prompt,
            provider::parse_error(self.provider),
        ))
    }

    /// Freeze the prompt snapshot of a generation of `request_type`: the inputs and budget from
    /// the chat's settings, its candidates collected, leaving out `source_turn` for a swipe,
    /// then estimated and planned, within one margin less as `overflow_retry` asks.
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
        let (parity, slugs) = {
            let shared = self.runtime.lock();
            let state = &shared.providers;
            (state.parity.clone(), state.model_slugs.clone())
        };
        let budget = freeze_context_budget(chat, config, &inputs, &parity)?;
        let mut snapshot = Snapshot::new(chat, config, inputs, budget, request_type, skipped_turn)?;
        let estimator = Estimator {
            provider: self,
            vocabularies: &self.runtime.vocabularies,
            slugs: &slugs,
        };
        estimator.estimate_prompt_snapshot(&mut snapshot);
        estimator.plan_prompt_snapshot(&mut snapshot, overflow_retry)?;
        Ok(snapshot)
    }

    /// The request of a generation of `request_type` and the prompt snapshot it encodes, as
    /// [`Adapter::freeze_prompt_snapshot`] freezes it.
    pub fn build_provider_request(
        &self,
        request_type: RequestType,
        source_turn: Option<&str>,
        overflow_retry: bool,
    ) -> Result<(Request, Snapshot)> {
        let snapshot = self.freeze_prompt_snapshot(request_type, source_turn, overflow_retry)?;
        let request = self.request(provider::encode_request(&snapshot))?;
        Ok((request, snapshot))
    }

    /// When `error` refused the prompt of `snapshot` as an overflow a smaller prompt may
    /// recover from, the request of the same generation planned again within one margin less,
    /// its snapshot recording why; none otherwise.
    pub fn recover_overflow(
        &self,
        error: &transport::Error,
        snapshot: &Snapshot,
        source_turn: Option<&str>,
    ) -> Result<Option<(Request, Snapshot)>> {
        if !provider::recoverable_overflow(error, snapshot) {
            return Ok(None);
        }
        let (request, mut retry) =
            self.build_provider_request(snapshot.request_type, source_turn, true)?;
        retry.overflow_retry = Some(error.to_string());
        Ok(Some((request, retry)))
    }

    /// The prompt snapshot of the connection test: for text completions the system prompt, then
    /// a user message asking for a reply, all selected, under the chat's inputs with the
    /// sampler overrides of its protocol replaced by one allowing a single token.
    pub fn connection_test_snapshot(&self) -> Result<Snapshot> {
        let protocol = self
            .chat
            .protocol(&self.config)
            .ok_or(chat::Error::NoProvider)?;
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
        Ok(Snapshot::from_plan(
            Plan::new(candidates),
            inputs,
            None,
            RequestType::Completion,
            None,
        ))
    }

    /// Send the connection test's request and close its response. A provider that needs an API
    /// key refuses to without one.
    pub fn test_connection(&self) -> Result<()> {
        let category = self.config.provider(self.provider).category;
        if category.auth_required() && self.api_key().trim().is_empty() {
            return Err(Error::ApiKeyRequired);
        }
        let snapshot = self.connection_test_snapshot()?;
        let request = self.request(provider::encode_request(&snapshot))?;
        drop(self.runtime.send_request(&request)?);
        Ok(())
    }

    /// The model the provider serves: the one koboldcpp reports it loaded, or the connection's.
    pub fn provider_model(&self) -> Result<Option<String>> {
        match self.provider {
            ProviderKey::Koboldcpp => {
                let Some(url) = self.url(EndpointIntent::CurrentModel)? else {
                    return Ok(None);
                };
                let error = "Model detection failed.";
                let body = self.runtime.http_get(&url, &self.api_key(), error)?;
                Ok(decode_current_model(&body))
            }
            ProviderKey::Openrouter => Ok(self.model()),
        }
    }

    /// Ask the backend to stop generating: koboldcpp's abort endpoint; a failure is ignored.
    pub fn abort_generation(&self) {
        if self.provider == ProviderKey::Koboldcpp
            && let Ok(Some(url)) = self.url(EndpointIntent::Abort)
        {
            let aborted = self
                .runtime
                .http_post(&url, &self.api_key(), "{}", "Abort failed.");
            if let Err(error) = aborted {
                warn!("Asking KoboldCPP to abort failed: {}", Chain(&error));
            }
        }
    }

    /// Settle the usage of `message`, generated from `snapshot`: koboldcpp counts its content
    /// and reasoning; OpenRouter's completion count, which includes the reasoning generated
    /// beyond `reasoning_tokens_base`, has that taken out, and the backend's count of the
    /// prompt is sampled for calibration and parity.
    pub fn finalize_request(
        &self,
        message: &mut ModelMessage,
        reasoning_tokens_base: u64,
        snapshot: &Snapshot,
    ) -> Result<()> {
        match self.provider {
            ProviderKey::Koboldcpp => {
                let count = |text: &str| -> Result<u64> {
                    if text.is_empty() {
                        return Ok(0);
                    }
                    Ok(stored_count(self.token_count(text)?.unwrap_or(0)))
                };
                if !message.content.is_empty() {
                    message.completion_tokens = count(&message.content)?;
                }
                if !message.reasoning.is_empty() {
                    message.reasoning_tokens = count(&message.reasoning)?;
                }
            }
            ProviderKey::Openrouter => {
                let reasoning = message
                    .reasoning_tokens
                    .saturating_sub(reasoning_tokens_base);
                message.completion_tokens = message.completion_tokens.saturating_sub(reasoning);
                let mut shared = self.runtime.lock();
                let state = &mut shared.providers;
                state.calibration.record_prompt_envelope_sample(snapshot);
                state.parity.reconcile_prompt_parity(snapshot);
            }
        }
        Ok(())
    }

    /// The models the connection's provider lists, recording what the listing teaches.
    pub fn list_models(&self) -> Result<Vec<Model>> {
        let unavailable = Error::ModelPickerUnavailable(self.provider);
        let url = self.url(EndpointIntent::ModelList)?.ok_or(unavailable)?;
        let error = "Model listing failed.";
        let body = self.runtime.http_get(&url, &self.api_key(), error)?;
        self.decode_model_list(&body)
    }

    /// The models a model-list answer holds, their canonical slugs recorded.
    fn decode_model_list(&self, body: &str) -> Result<Vec<Model>> {
        match self.provider {
            ProviderKey::Openrouter => {
                let mut shared = self.runtime.lock();
                Ok(decode_model_list(body, &mut shared.providers.model_slugs))
            }
            ProviderKey::Koboldcpp => Err(Error::ModelPickerUnavailable(self.provider)),
        }
    }

    /// The tokens koboldcpp counts for `text`, none when it answers without a count.
    fn token_count(&self, text: &str) -> Result<Option<i64>> {
        let Some(url) = self.url(EndpointIntent::TokenCount)? else {
            return Ok(None);
        };
        let content = encode_token_count(text);
        let error = "Token count failed.";
        let body = self
            .runtime
            .http_post(&url, &self.api_key(), &content, error)?;
        Ok(decode_count(&body))
    }

    /// What koboldcpp counts for empty text at `url`, asked once and kept.
    fn count_offset(&self, url: &str) -> Result<Option<i64>> {
        if let Some(&offset) = self.runtime.lock().providers.count_offsets.get(url) {
            return Ok(Some(offset));
        }
        let probe = self.token_count("")?;
        if let Some(offset) = probe {
            let mut shared = self.runtime.lock();
            shared
                .providers
                .count_offsets
                .insert(url.to_owned(), offset);
        }
        Ok(probe)
    }

    /// The tokens of `text` alone: koboldcpp's count less what it counts for empty text, never
    /// below none. None for empty text, from a provider that cannot count, or when counting
    /// fails.
    pub fn count_content_tokens(&self, text: &str) -> Option<i64> {
        if self.provider != ProviderKey::Koboldcpp || text.is_empty() {
            return None;
        }
        let count = || -> Result<Option<i64>> {
            let Some(url) = self.url(EndpointIntent::TokenCount)? else {
                return Ok(None);
            };
            let Some(offset) = self.count_offset(&url)? else {
                return Ok(None);
            };
            Ok(self.token_count(text)?.map(|count| (count - offset).max(0)))
        };
        counted(count(), "Counting content with KoboldCPP").flatten()
    }

    /// The tokens of `text` as a fragment of the prompt: its content count, kept per token-count
    /// URL and content; nothing for empty text.
    fn count_fragment_tokens(&self, text: &str) -> Option<i64> {
        if text.is_empty() {
            return Some(0);
        }
        let url = self.url(EndpointIntent::TokenCount).ok()??;
        let key = (url, hash_context_content(text));
        if let Some(&count) = self.runtime.lock().providers.fragment_counts.get(&key) {
            return Some(count);
        }
        let count = self.count_content_tokens(text)?;
        let mut shared = self.runtime.lock();
        shared.providers.fragment_counts.insert(key, count);
        Some(count)
    }

    /// The tokens of `message`'s content: its cached count if the content has not changed since
    /// it was counted, else koboldcpp's count, stamped on the message in the open chat.
    fn resolve_content_tokens(&self, message: &Message) -> Option<i64> {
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
        let count = self.count_content_tokens(content)?;
        self.stamps
            .borrow_mut()
            .insert(id.to_owned(), (count, hash.clone()));
        self.runtime
            .stamp_content_tokens(&self.chat.id, id, stored_count(count), hash);
        Some(count)
    }

    /// Koboldcpp's count of the candidate at `index` in `items` as the text-completions prompt
    /// renders it: a chat message's content and the fragments around it; what the rows render
    /// of a candidate a row renders; any other as its whole message.
    fn count_koboldcpp_item(
        &self,
        inputs: &Inputs,
        items: &[Candidate],
        index: usize,
    ) -> Option<i64> {
        let instruct = inputs.instruct.as_ref()?;
        let item = &items[index];
        if item.kind == CandidateKind::ChatMessage {
            let content = self.resolve_content_tokens(item.source_message.as_ref()?)?;
            let (prefix, suffix) = instruct.render_message_parts(inputs, item);
            let prefix = self.count_fragment_tokens(&prefix)?;
            let suffix = self.count_fragment_tokens(&suffix)?;
            Some(prefix + content + suffix)
        } else if item.kind.is_context_row() {
            self.count_fragment_tokens(&inputs.render_context_row_item(items, index)?)
        } else {
            self.count_fragment_tokens(&instruct.render_message(inputs, item))
        }
    }

    /// OpenRouter's count of the snapshot's prompt through the vocabulary its model selects:
    /// the tokenized items and the overhead a fit predicts, else the proxy prompt's count.
    fn count_openrouter_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let model = snapshot.inputs.model.as_deref()?;
        let slugs = self.runtime.lock().providers.model_slugs.clone();
        let name = select_tokenizer_vocabulary(self.provider, model, &slugs)?;
        let vocabulary = counted(self.runtime.vocabulary(name), "Counting the prompt")?;
        let count = match self.runtime.envelope_fit(snapshot) {
            Some(fit) => {
                let messages = snapshot.plan.selected.len() as i64;
                let items = Ratio::from(sum_tokenized_context_items(snapshot));
                (items + fit.predict(messages)).ceil()
            }
            None => {
                let prompt = render_proxy_prompt(snapshot);
                let count = counted(vocabulary.count(&prompt), "Counting the prompt")?;
                i64::try_from(count).ok()?
            }
        };
        Some((count, Method::Tokenizer))
    }
}

impl ProviderCounts for Adapter<'_> {
    /// Koboldcpp's reported context window; the size OpenRouter lists for the connection's
    /// model. None when the backend cannot say.
    fn max_context_size(&self) -> Option<i64> {
        let error = "Context window detection failed.";
        match self.provider {
            ProviderKey::Koboldcpp => {
                let url = self.url(EndpointIntent::MaxContext).ok()??;
                let body = self.runtime.http_get(&url, &self.api_key(), error);
                decode_count(&learned(body, "Fetching the context size")?)
            }
            ProviderKey::Openrouter => {
                let model = self.model()?;
                let url = self.url(EndpointIntent::ModelList).ok()??;
                let body = self.runtime.http_get(&url, &self.api_key(), error);
                let body = learned(body, "Fetching the context size")?;
                let models = self.decode_model_list(&body).ok()?;
                models
                    .into_iter()
                    .find(|entry| entry.id == model)?
                    .context_length
            }
        }
    }

    fn count_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        match self.provider {
            ProviderKey::Koboldcpp => self.count_koboldcpp_item(inputs, items, index),
            ProviderKey::Openrouter => None,
        }
    }

    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        match self.provider {
            ProviderKey::Koboldcpp => {
                let prompt = provider::render_text_completions_prompt(snapshot);
                if prompt.is_empty() {
                    return None;
                }
                let count = counted(self.token_count(&prompt), "Counting the prompt")??;
                Some((count, Method::TokenCount))
            }
            ProviderKey::Openrouter => self.count_openrouter_prompt(snapshot),
        }
    }

    /// OpenRouter's overhead as a calibrated fit predicts it, when there is a fit.
    fn estimate_overhead(&self, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        self.runtime.calibrated_overhead(snapshot)
    }
}

impl Runtime {
    /// A copy of the canonical slugs of the models OpenRouter lists.
    pub(super) fn model_slugs(&self) -> ModelSlugs {
        self.lock().providers.model_slugs.clone()
    }

    /// The envelope fit for the snapshot's prompt among the providers its routing allows.
    fn envelope_fit(&self, snapshot: &Snapshot) -> Option<Fit> {
        let shared = self.lock();
        let state = &shared.providers;
        let providers = envelope_candidate_providers(&snapshot.inputs, &state.model_provider_names);
        state
            .calibration
            .select_prompt_envelope_fit(snapshot, &providers)
            .copied()
    }

    /// The overhead of the snapshot's OpenRouter prompt as a calibrated fit predicts it, an
    /// envelope per selected item and the fixed overhead, when there is a fit.
    pub(super) fn calibrated_overhead(
        &self,
        snapshot: &Snapshot,
    ) -> Option<Vec<(Overhead, Estimate)>> {
        if snapshot.inputs.provider != ProviderKey::Openrouter {
            return None;
        }
        let fit = self.envelope_fit(snapshot)?;
        let messages = Ratio::from(snapshot.plan.selected.len() as i64);
        Some(vec![
            (
                Overhead::MessageEnvelope,
                Estimate::measured((fit.envelope * messages).ceil(), Method::Calibrated),
            ),
            (
                Overhead::RequestOverhead,
                Estimate::measured(fit.fixed.ceil(), Method::Calibrated),
            ),
        ])
    }

    /// An adapter for the connection of the open chat with `chat_id`.
    pub fn adapter(&self, chat_id: &str) -> Result<Adapter<'_>> {
        let mut shared = self.lock();
        let config = shared.config.clone();
        let chat = shared.open_chat(chat_id).ok_or(Error::ChatNotLoaded)?;
        Adapter::new(self, chat, &config)
    }

    /// An adapter for the connection the chat defaults hold, as a new chat would start with it.
    pub fn default_adapter(&self) -> Result<Adapter<'_>> {
        let config = self.config();
        let mut chat = Chat::new(None);
        chat.state = config.defaults.clone();
        Adapter::new(self, &chat, &config)
    }

    /// Cache `tokens` as the count of the content hashing to `hash` of the message with
    /// `message_id` in the open chat with `chat_id`, if its content still hashes so. Returns
    /// whether it did.
    pub(super) fn stamp_content_tokens(
        &self,
        chat_id: &str,
        message_id: &str,
        tokens: u64,
        hash: String,
    ) -> bool {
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

    pub(super) fn fetch_model_provider_list(
        &self,
        provider: &Provider,
    ) -> Result<Option<Vec<ModelProvider>>> {
        let Some(url) = provider.endpoint_url(EndpointIntent::ModelProviderList) else {
            return Ok(None);
        };
        let body = self.http_get(&url, "", "Model provider listing failed.")?;
        match provider.key {
            ProviderKey::Openrouter => Ok(Some(decode_model_provider_list(&body))),
            ProviderKey::Koboldcpp => Err(Error::ModelProvidersUnavailable(provider.key)),
        }
    }

    /// The providers `provider` routes to, their names recorded; no chat needed. A provider
    /// without a model-provider-list endpoint refuses.
    pub fn list_model_providers(&self, provider: &Provider) -> Result<Vec<ModelProvider>> {
        let providers = self
            .fetch_model_provider_list(provider)?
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

    /// Learn what the connection of the open chat with `chat_id` has to report: the context
    /// size its provider reports, set on the chat when it has none or updates it automatically,
    /// and the names of the providers its provider routes to, until they are known; both only
    /// while the chat is still open as the same opening once they are fetched, a chat closed,
    /// reopened, or replaced meanwhile learning nothing. A failed fetch learns nothing; a chat
    /// without a provider has nothing to learn.
    pub fn refresh_chat_connection_metadata(&self, chat_id: &str) -> Result<()> {
        self.refresh_opening(chat_id, None).map(drop)
    }

    /// [`Runtime::refresh_chat_connection_metadata`] for the chat open as the opening numbered
    /// `opening`, or as whichever opening it is with none. Returns whether it applied what it
    /// learned to that opening: false for a chat without a provider, and for one closed,
    /// reopened, or replaced before or while it fetched.
    pub(super) fn refresh_opening(&self, chat_id: &str, opening: Option<u64>) -> Result<bool> {
        let adapter = match self.adapter(chat_id) {
            Err(Error::Chat(chat::Error::NoProvider)) => return Ok(false),
            Err(Error::ChatNotLoaded) if opening.is_some() => return Ok(false),
            adapter => adapter?,
        };
        let opening = opening.unwrap_or(adapter.chat.opening);
        if adapter.chat.opening != opening {
            return Ok(false);
        }
        let size = fetch_chat_connection_context_size(&adapter.chat, &adapter.config, &adapter);
        let providers = if self.model_provider_names_missing() {
            let fetched = self.fetch_model_provider_list(adapter.config.provider(adapter.provider));
            learned(fetched, "Fetching the model providers").flatten()
        } else {
            None
        };
        let mut shared = self.lock();
        let shared = &mut *shared;
        let chat = match shared.open_chat(chat_id) {
            Some(chat) if chat.opening == opening => chat,
            _ => {
                if size.is_some() || providers.is_some() {
                    warn!(
                        "Fetching chat {chat_id}'s connection metadata learned nothing: the chat \
                         was closed or reopened while it was fetched"
                    );
                }
                return Ok(false);
            }
        };
        if let Some(size) = size {
            let config = &adapter.config;
            chat.set_setting(config, Kind::Connection, "context_size", &json!(size))?;
        }
        let names = &mut shared.providers.model_provider_names;
        for provider in providers.into_iter().flatten() {
            names.insert(provider.id, provider.name);
        }
        Ok(true)
    }

    /// Test the connection of the open chat with `chat_id` as [`Adapter::test_connection`]
    /// does, then refresh what it reports.
    pub fn test_chat_connection(&self, chat_id: &str) -> Result<()> {
        self.adapter(chat_id)?.test_connection()?;
        self.refresh_chat_connection_metadata(chat_id)
    }

    /// The models listed for the connection preset named `name`, or the default connection
    /// without one, with each field in `values` set on it.
    pub fn list_library_connection_models(
        &self,
        name: Option<&str>,
        values: &Map<String, Value>,
    ) -> Result<Vec<Model>> {
        let config = self.config();
        let mut chat = Chat::new(None);
        let patch = SettingsPatch {
            connection_preset: Some(name.map(str::to_owned)),
            connection_overrides: values.clone(),
            ..Default::default()
        };
        chat.update_settings(&mut config.clone(), &patch)?;
        Adapter::new(self, &chat, &config)?.list_models()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::runtime::{Paths, StreamEvent};

    const PROVIDERS: &str = r#"{"data":[{"slug":"chutes","name":"Chutes"}]}"#;

    /// A runtime on a fresh data directory named `name`, OpenRouter reached over plain HTTP on
    /// the loopback `port`. Providers are code-owned, so no config file can point one there.
    fn loopback_runtime(name: &str, port: u16) -> Runtime {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/provider")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        let runtime = Runtime::prepare(Paths {
            config_file: root.join("config").join("ashyo.json"),
            chats_dir: root.join("chats"),
            shipped_tokenizers_dir: crate::tokenizer::shipped_tokenizers_dir(),
        })
        .unwrap();
        let mut shared = runtime.lock();
        let provider = (shared.config.providers.iter_mut())
            .find(|provider| provider.key == ProviderKey::Openrouter)
            .unwrap();
        provider.address = "127.0.0.1".to_owned();
        provider.port = Some(port.into());
        provider.ssl = false;
        drop(shared);
        runtime
    }

    /// A saved OpenRouter chat, open.
    fn openrouter_chat(runtime: &Runtime) -> String {
        let id = runtime.create_chat(None);
        let patch = SettingsPatch {
            connection_provider: Some(Some(ProviderKey::Openrouter)),
            connection_overrides: Map::from_iter([("model".to_owned(), json!("test/model-1"))]),
            ..Default::default()
        };
        runtime.update_chat_settings(&id, &patch).unwrap();
        id
    }

    /// Listen on a loopback port, answering each request with the status and body `handler`
    /// gives for its path.
    fn serve(handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    let mut header = String::new();
                    while reader.read_line(&mut header).unwrap() > 0 && header != "\r\n" {
                        header.clear();
                    }
                    let (status, body) = handler(&path);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        port
    }

    #[test]
    fn a_chat_reopened_while_its_metadata_is_fetched_records_no_provider_names() {
        let runtime: Arc<OnceLock<Runtime>> = Arc::default();
        let chat_id: Arc<OnceLock<String>> = Arc::default();
        let (reopener, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
        let listings = AtomicUsize::new(0);
        let port = serve(move |path| {
            if path != "/api/v1/providers" {
                return (500, String::new());
            }
            match listings.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    let (runtime, id) = (reopener.get().unwrap(), id_cell.get().unwrap());
                    runtime.close_chat(id).unwrap();
                    runtime.open_chat(id).unwrap();
                    (200, PROVIDERS.to_owned())
                }
                // The reopening's own refresh, which learns nothing.
                1 => (500, String::new()),
                _ => (200, PROVIDERS.to_owned()),
            }
        });
        let runtime = runtime.get_or_init(|| loopback_runtime("names-reopened", port));
        let id = openrouter_chat(runtime);
        chat_id.set(id.clone()).unwrap();
        let events = runtime.stream_events();
        runtime.refresh_chat_connection_metadata(&id).unwrap();
        let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(event, StreamEvent::Refreshed { chat_id } if chat_id == id));
        assert!(runtime.model_provider_names_missing());
        runtime.refresh_chat_connection_metadata(&id).unwrap();
        let names = runtime.lock().providers.model_provider_names.clone();
        assert_eq!(
            names,
            HashMap::from([("chutes".to_owned(), "Chutes".to_owned())])
        );
    }
}
