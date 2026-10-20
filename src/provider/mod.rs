pub mod codex;
mod fragments;
pub mod koboldcpp;
pub mod llamacpp;
pub mod openai_compatible;
pub mod openrouter;

use std::fmt::{self, Write};

use log::{trace, warn};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::auth::Method as LoginMethod;
use crate::chat::{self, Chat, Message, ModelReply};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderEndpoint, request_sampler_value};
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
pub struct ProviderKey {
    name: &'static str,
    label: &'static str,
}

impl ProviderKey {
    pub fn parse(name: &str) -> Option<ProviderKey> {
        ProviderKey::all().find(|key| key.name == name)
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
        self.label
    }

    pub fn name(self) -> &'static str {
        self.name
    }
}

impl fmt::Debug for ProviderKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl Serialize for ProviderKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name)
    }
}

impl<'de> Deserialize<'de> for ProviderKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        ProviderKey::parse(&name).ok_or_else(|| serde::de::Error::custom(format!("unknown provider {name:?}")))
    }
}

pub type ServerTokens = fn(&Connection, &str, bool) -> runtime::Result<Option<i64>>;

#[derive(Debug, Clone, Copy)]
pub struct Wire {
    pub renamed: &'static [(&'static str, &'static str)],
    pub skipped: &'static [&'static str],
}

impl Wire {
    pub const ALL: Wire = Wire { renamed: &[], skipped: &[] };
}

pub trait Adapter: Sync {
    fn key(&self) -> ProviderKey;

    fn shipped(&self) -> Provider;

    fn connection_fields(&self) -> &'static [&'static str];

    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState {
        let api_key = learned(runtime.api_key(self.key(), account), "Reading the account's API key");
        CredentialState::Key { present: api_key.flatten().is_some() }
    }

    fn field_options(&self, _field: &str) -> Option<&'static [&'static str]> {
        None
    }

    fn wire(&self, _protocol: Protocol) -> Option<Wire> {
        None
    }

    fn supported_samplers(&self, protocol: Protocol) -> Vec<(&'static str, &'static str)> {
        let Some(wire) = self.wire(protocol) else {
            return Vec::new();
        };
        let name = |key: &'static str| wire.renamed.iter().find(|(from, _)| *from == key).map_or(key, |&(_, to)| to);
        (Kind::samplers(protocol).fields().iter())
            .filter(|field| !wire.skipped.contains(&field.key))
            .map(|field| (field.key, name(field.key)))
            .collect()
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String;

    fn parse_error(&self, json: &Value) -> String;

    fn assemble_routing(&self, _chat: &Chat, _config: &Config) -> chat::Result<Map<String, Value>> {
        Ok(Map::new())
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

    fn server_tokens(&self) -> Option<ServerTokens> {
        None
    }

    fn count_content_tokens(&self, connection: &Connection, text: &str) -> Option<i64> {
        let tokens = self.server_tokens()?;
        counted(tokens(connection, text, false), &format!("Counting content with {}", self.key().label())).flatten()
    }

    fn count_item(&self, connection: &Connection, inputs: &Inputs, items: &[Candidate], index: usize) -> Option<i64> {
        self.server_tokens()?;
        count_instruct_item(connection, inputs, items, index)
    }

    fn count_envelope(&self, connection: &Connection, inputs: &Inputs, item: &Candidate) -> Option<i64> {
        self.server_tokens()?;
        count_instruct_envelope(connection, inputs, item)
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let tokens = self.server_tokens()?;
        let prompt = render_text_completions_prompt(snapshot);
        if prompt.is_empty() {
            return None;
        }
        let count = counted(tokens(connection, &prompt, true), "Counting the prompt")??;
        Some((count, Method::TokenCount))
    }

    fn abort_generation(&self, _connection: &Connection) {}

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut Message,
        reasoning_tokens_base: u32,
        snapshot: &Snapshot,
    ) -> runtime::Result<()> {
        if let Some(tokens) = self.server_tokens() {
            count_reply(message, |text| tokens(connection, text, false))
        } else {
            finalize_from_usage(connection.runtime, message.reply_mut(), reasoning_tokens_base, snapshot);
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    No,
    Replan,
    Resend,
}

pub fn bearer(key: &str) -> Vec<(String, String)> {
    if key.is_empty() {
        return Vec::new();
    }
    vec![("Authorization".to_owned(), format!("Bearer {key}"))]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialState {
    Key { present: bool },
    Login { logged_in: bool },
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

fn first_text<'a>(json: &'a Value, paths: &[&[&str]]) -> Option<&'a str> {
    paths.iter().find_map(|path| {
        let found = path.iter().try_fold(json, |json, key| value(json, key))?;
        found.as_str().filter(|text| !text.is_empty())
    })
}

fn rows<'a>(body: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value(body, key).and_then(Value::as_array).into_iter().flatten()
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
        let content = if item.rewritten() {
            count_fragment_tokens(connection, &item.content)?
        } else {
            connection.resolve_content_tokens(item)?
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
        write!(prompt, "<|im_start|>{role}\n{}<|im_end|>\n", message.content).unwrap();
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
        (Overhead::Request, Estimate::measured(fit.fixed.ceil(), Method::Calibrated)),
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
    let count = if let Some(fit) = envelope_fit(runtime, snapshot, providers) {
        let messages = snapshot.plan.selected.len() as i64;
        let items = Ratio::from(sum_tokenized_context_items(snapshot));
        (items + fit.predict(messages)).ceil()
    } else {
        let prompt = render_proxy_prompt(snapshot);
        let count = counted(vocabulary.count(&prompt), "Counting the prompt")?;
        i64::try_from(count).ok()?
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::context::RequestType;
    use crate::support::staging::{
        LLAMA, add_user_turn, live_chat, openrouter_chat, populate, staged, test_model_chat,
    };
    use crate::support::transcript::{SYSTEM_PROMPT, populate_standard_transcript};

    fn freeze(connection: &Connection, chat: &Chat) -> Snapshot {
        connection.freeze_prompt_snapshot(chat, RequestType::Completion, None, None, None).unwrap()
    }

    #[test]
    fn a_reply_counts_its_content_and_its_reasoning() {
        let mut message = Message::model(&Chat::new(None), &Config::default());
        message.content = Arc::new("Hi.".into());
        message.reply_mut().reasoning = Arc::new("Greet.".into());
        count_reply(&mut message, |text| Ok(Some(text.chars().count() as i64 + 1))).unwrap();
        let model = message.reply_mut();
        assert_eq!((model.completion_tokens, model.reasoning_tokens), (4, 7));
    }

    #[test]
    fn usage_reasoning_past_its_base_is_taken_out_of_the_completion_count() {
        let runtime = staged("provider-usage-reasoning");
        let id = test_model_chat(&runtime, Some("Be brief."), json!({}));
        add_user_turn(&runtime, &id, "Hello there.");
        let snapshot = freeze(&runtime.connection(&id).unwrap(), &live_chat(&runtime, &id));
        let mut model = ModelReply { completion_tokens: 142, reasoning_tokens: 30, ..ModelReply::default() };
        finalize_from_usage(&runtime, &mut model, 0, &snapshot);
        assert_eq!((model.completion_tokens, model.reasoning_tokens), (112, 30));
        model.completion_tokens = 142;
        finalize_from_usage(&runtime, &mut model, 30, &snapshot);
        assert_eq!(model.completion_tokens, 142);
    }

    #[test]
    fn a_chat_prompt_counts_through_its_models_vocabulary_and_not_without_one() {
        let runtime = staged("provider-chat-prompt-count");
        let id = openrouter_chat(&runtime, LLAMA, Some(SYSTEM_PROMPT), json!({}));
        populate(&runtime, &id, populate_standard_transcript);
        let connection = runtime.connection(&id).unwrap();
        let snapshot = freeze(&connection, &live_chat(&runtime, &id));
        let count = runtime.vocabulary("llama3").unwrap().count(&render_proxy_prompt(&snapshot)).unwrap();
        let counted = Some((i64::try_from(count).unwrap(), Method::Tokenizer));
        assert_eq!(count_chat_prompt(&connection, &snapshot, &[]), counted);
        let inputs = Inputs { model: Some("anthropic/claude-sonnet-5".to_owned()), ..snapshot.inputs.clone() };
        assert_eq!(count_chat_prompt(&connection, &Snapshot { inputs, ..snapshot }, &[]), None);
    }
}
