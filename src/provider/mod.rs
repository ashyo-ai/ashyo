pub mod codex;
mod fragments;
pub mod koboldcpp;
pub mod llamacpp;
pub mod openai_compatible;
pub mod openrouter;

use std::fmt;

use log::{trace, warn};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::auth::Method as LoginMethod;
use crate::chat::{self, Chat, Message, ModelReply};
use crate::config::{Config, EndpointIntent, Protocol, Provider, ProviderEndpoint, request_sampler_value};
use crate::context::{
    COLD_START_ESTIMATOR_MARGIN, Estimate, Fit, Method, Overhead, Ratio, Snapshot, hash_context_content,
    sum_tokenized_context_items,
};
use crate::json::{non_empty, value};
use crate::prompt::{Candidate, CandidateKind, Inputs, Role};
use crate::runtime::{self, Connection, Notify, Runtime, counted, learned, stored_count};
use crate::tokenizer::find_canonical_vocabulary;
use crate::transport::{self, Event};

pub static ADAPTERS: &[&dyn Adapter] = &[
    &koboldcpp::Koboldcpp,
    &llamacpp::Llamacpp,
    &codex::Codex,
    &openai_compatible::OpenaiCompatible,
    &openrouter::Openrouter,
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderKey(&'static str);

impl ProviderKey {
    pub fn parse(name: &str) -> Option<ProviderKey> {
        ProviderKey::all().find(|key| key.0 == name)
    }

    pub fn all() -> impl Iterator<Item = ProviderKey> {
        ADAPTERS.iter().map(|adapter| adapter.key())
    }

    pub fn adapter(self) -> &'static dyn Adapter {
        *ADAPTERS
            .iter()
            .find(|adapter| adapter.key() == self)
            .expect("a provider key is only made for a registered adapter")
    }

    pub fn label(self) -> &'static str {
        self.adapter().label()
    }

    pub fn name(self) -> &'static str {
        self.0
    }
}

impl fmt::Debug for ProviderKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl Serialize for ProviderKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for ProviderKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        ProviderKey::parse(&name).ok_or_else(|| serde::de::Error::custom(format!("unknown provider {name:?}")))
    }
}

pub trait Adapter: Sync {
    fn key(&self) -> ProviderKey;

    fn label(&self) -> &'static str;

    fn shipped(&self) -> Provider;

    fn connection_fields(&self) -> &'static [&'static str];

    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState;

    fn field_options(&self, _field: &str) -> Option<&'static [&'static str]> {
        None
    }

    fn supported_samplers(&self, protocol: Protocol) -> &'static [(&'static str, &'static str)];

    fn encode_request(&self, snapshot: &Snapshot) -> String;

    fn parse_error(&self, json: &Value) -> String;

    fn assemble_routing(&self, _chat: &Chat, _config: &Config) -> chat::Result<Vec<(String, Value)>> {
        Ok(Vec::new())
    }

    fn headers(&self, connection: &Connection) -> runtime::Result<Vec<(String, String)>> {
        Ok(bearer(&connection.api_key()?))
    }

    fn decode_event(&self, event: Option<&str>) -> transport::Result<Event> {
        transport::decode(event)
    }

    fn recover(&self, _connection: &Connection, _error: &transport::Error, _snapshot: &Snapshot) -> Recovery {
        Recovery::No
    }

    fn login(&self, _runtime: &Runtime, _account: &str, _method: LoginMethod, _notify: &Notify) -> runtime::Result<()> {
        Err(runtime::Error::NoLogin(self.key()))
    }

    fn logout(&self, _runtime: &Runtime, _account: &str) -> runtime::Result<()> {
        Err(runtime::Error::NoLogin(self.key()))
    }

    fn revoke(&self, _runtime: &Runtime, _entry: &Value) -> runtime::Result<()> {
        Ok(())
    }

    fn takes_typed_model(&self) -> bool {
        false
    }

    fn offers_loaded_model(&self) -> bool {
        false
    }

    fn estimator_margin(&self, _protocol: Protocol) -> i64 {
        COLD_START_ESTIMATOR_MARGIN
    }

    fn canonicalize_model_name(&self, _runtime: &Runtime, _model: &str) -> Option<&'static str> {
        None
    }

    fn estimate_overhead(&self, _runtime: &Runtime, _snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        None
    }

    fn decode_model_list(&self, _runtime: &Runtime, _body: &str) -> Vec<Model> {
        Vec::new()
    }

    fn decode_model_provider_list(&self, _body: &str) -> Vec<ModelProvider> {
        Vec::new()
    }

    fn provider_model(&self, connection: &Connection) -> runtime::Result<Option<String>> {
        Ok(connection.model())
    }

    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let model = connection.model()?;
        let url = connection.url(EndpointIntent::ModelList).ok()??;
        let body = learned(connection.http_get(&url, "Context window detection failed."), "Fetching the context size")?;
        let models = self.decode_model_list(connection.runtime, &body);
        models.into_iter().find(|entry| entry.id == model)?.context_length
    }

    fn count_content_tokens(&self, _connection: &Connection, _text: &str) -> Option<i64> {
        None
    }

    fn count_item(
        &self,
        _connection: &Connection,
        _inputs: &Inputs,
        _items: &[Candidate],
        _index: usize,
    ) -> Option<i64> {
        None
    }

    fn count_envelope(&self, _connection: &Connection, _inputs: &Inputs, _item: &Candidate) -> Option<i64> {
        None
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)>;

    fn abort_generation(&self, _connection: &Connection) {}

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut Message,
        reasoning_tokens_base: u32,
        snapshot: &Snapshot,
    ) -> runtime::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    No,
    Replan,
    Resend,
}

pub fn bearer(key: &str) -> Vec<(String, String)> {
    if key.trim().is_empty() {
        return Vec::new();
    }
    vec![("Authorization".to_owned(), format!("Bearer {key}"))]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialState {
    Key { present: bool },
    Login { logged_in: bool },
}

fn key_credential_state(key: ProviderKey, runtime: &Runtime, account: &str) -> CredentialState {
    let api_key = learned(runtime.api_key(key, account), "Reading the account's API key");
    CredentialState::Key { present: api_key.flatten().is_some() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub context_length: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProvider {
    pub id: String,
    pub name: String,
}

fn endpoint(intent: EndpointIntent, path: &str) -> ProviderEndpoint {
    ProviderEndpoint { intent, path: path.to_owned(), host: None }
}

fn maybe_parse(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn parse_answer(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|error| {
        warn!("A backend answer is not JSON, so it taught nothing: {error}");
        Value::Null
    })
}

fn request_samplers(inputs: &Inputs) -> Map<String, Value> {
    let supported = inputs.provider.adapter().supported_samplers(inputs.protocol);
    inputs
        .samplers
        .iter()
        .map(|(name, value)| {
            let value = match supported.iter().find(|(_, taken)| taken == name) {
                Some((key, _)) => request_sampler_value(inputs.protocol, key, value),
                None => value.clone(),
            };
            (name.clone(), value)
        })
        .collect()
}

fn place_samplers(body: &mut Map<String, Value>, inputs: &Inputs) {
    for (name, value) in request_samplers(inputs) {
        let Some((object, key)) = name.split_once('.') else {
            body.insert(name, value);
            continue;
        };
        let object = body.entry(object).or_insert_with(|| Value::Object(Map::new()));
        if let Some(object) = object.as_object_mut() {
            object.insert(key.to_owned(), value);
        }
    }
}

fn names_overflow(text: &str, phrases: &[&str]) -> bool {
    let text = text.to_lowercase();
    phrases.iter().any(|phrase| text.contains(phrase))
}

fn chat_messages(snapshot: &Snapshot) -> Value {
    let messages = snapshot.inputs.build_chat_completions_messages(&snapshot.plan.selected_items());
    let messages = messages.into_iter().map(|message| json!({"role": message.role, "content": message.content}));
    Value::Array(messages.collect())
}

pub(crate) fn render_text_completions_prompt(snapshot: &Snapshot) -> String {
    snapshot
        .inputs
        .render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type)
        .unwrap_or_default()
}

fn count_fragment_tokens(connection: &Connection, text: &str) -> Option<i64> {
    if text.is_empty() {
        return Some(0);
    }
    let url = connection.url(EndpointIntent::TokenCount).ok()??;
    let key = (url, connection.model(), hash_context_content(text));
    let runtime = connection.runtime;
    if let Some(count) = runtime.providers(|state| state.fragment_counts.get(&key).copied()) {
        return Some(count);
    }
    let count = connection.adapter().count_content_tokens(connection, text)?;
    runtime.providers(|state| state.fragment_counts.insert(key, count));
    Some(count)
}

fn count_instruct_item(connection: &Connection, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
    let instruct = inputs.instruct.as_ref()?;
    let item = &items[index];
    if item.kind == CandidateKind::ChatMessage {
        let content = match item.rewritten() {
            true => count_fragment_tokens(connection, &item.content)?,
            false => connection.resolve_content_tokens(item)?,
        };
        Some(content + count_instruct_envelope(connection, inputs, item)?)
    } else if item.is_context_row() {
        count_fragment_tokens(connection, &inputs.render_context_row_item(items, index)?)
    } else {
        count_fragment_tokens(connection, &instruct.render_message(inputs, item))
    }
}

fn count_instruct_envelope(connection: &Connection, inputs: &Inputs, item: &Candidate) -> Option<i64> {
    let (prefix, suffix) = inputs.instruct.as_ref()?.render_message_parts(inputs, item);
    Some(count_fragment_tokens(connection, &prefix)? + count_fragment_tokens(connection, &suffix)?)
}

fn count_reply(message: &mut Message, count: impl Fn(&str) -> runtime::Result<Option<i64>>) -> runtime::Result<()> {
    let count = |text: &str| -> runtime::Result<u32> { Ok(stored_count(count(text)?.unwrap_or(0))) };
    if !message.content.is_empty() {
        message.reply_mut().completion_tokens = count(&message.content)?;
    }
    let model = message.reply_mut();
    if !model.reasoning.is_empty() {
        model.reasoning_tokens = count(&model.reasoning)?;
    }
    Ok(())
}

pub(crate) fn select_tokenizer_vocabulary(
    adapter: &dyn Adapter,
    runtime: &Runtime,
    inputs: &Inputs,
) -> Option<&'static str> {
    let model = inputs.model.as_deref()?;
    adapter.canonicalize_model_name(runtime, model).and_then(find_canonical_vocabulary)
}

pub fn render_proxy_prompt(snapshot: &Snapshot) -> String {
    let messages = snapshot.inputs.build_chat_completions_messages(&snapshot.plan.selected_items());
    let mut prompt = String::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        prompt.push_str(&format!("<|im_start|>{role}\n{}<|im_end|>\n", message.content));
    }
    prompt.push_str("<|im_start|>assistant\n");
    trace!("Rendered the proxy prompt: {prompt}");
    prompt
}

fn envelope_fit(runtime: &Runtime, snapshot: &Snapshot, providers: &[String]) -> Option<Fit> {
    runtime.providers(|state| (state.calibration).select_prompt_envelope_fit(snapshot, providers).copied())
}

pub(crate) fn calibrated_overhead(
    runtime: &Runtime,
    snapshot: &Snapshot,
    providers: &[String],
) -> Option<Vec<(Overhead, Estimate)>> {
    let fit = envelope_fit(runtime, snapshot, providers)?;
    let messages = Ratio::from(snapshot.plan.selected.len() as i64);
    Some(vec![
        (Overhead::MessageEnvelope, Estimate::measured((fit.envelope * messages).ceil(), Method::Calibrated)),
        (Overhead::RequestOverhead, Estimate::measured(fit.fixed.ceil(), Method::Calibrated)),
    ])
}

pub(crate) fn count_chat_prompt(
    connection: &Connection,
    snapshot: &Snapshot,
    providers: &[String],
) -> Option<(i64, Method)> {
    let runtime = connection.runtime;
    let name = select_tokenizer_vocabulary(connection.adapter(), runtime, &snapshot.inputs)?;
    let vocabulary = counted(runtime.vocabulary(name), "Counting the prompt")?;
    let count = match envelope_fit(runtime, snapshot, providers) {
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

pub(crate) fn finalize_from_usage(
    runtime: &Runtime,
    model: &mut ModelReply,
    reasoning_tokens_base: u32,
    snapshot: &Snapshot,
) {
    let reasoning = model.reasoning_tokens.saturating_sub(reasoning_tokens_base);
    model.completion_tokens = model.completion_tokens.saturating_sub(reasoning);
    runtime.providers(|state| {
        state.calibration.record_prompt_envelope_sample(snapshot);
        state.parity.reconcile_prompt_parity(snapshot);
    });
}
