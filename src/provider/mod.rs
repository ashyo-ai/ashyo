//! The provider methods and the adapters specializing them: one [`Adapter`] per provider, in [`ADAPTERS`].

pub mod codex;
mod fragments;
pub mod koboldcpp;
pub mod openrouter;

use std::fmt;

use log::{trace, warn};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::auth::Method as LoginMethod;
use crate::chat::{self, Chat, ModelMessage};
use crate::config::{
    Config, EndpointIntent, Protocol, Provider, ProviderEndpoint, request_sampler_value,
};
use crate::context::{
    COLD_START_ESTIMATOR_MARGIN, Estimate, Fit, Method, Overhead, Ratio, RequestType, Snapshot,
    sum_tokenized_context_items,
};
use crate::json::{non_empty, value};
use crate::prompt::{Candidate, Inputs, Role};
use crate::runtime::{self, Connection, Notify, Runtime, counted, learned};
use crate::tokenizer::find_canonical_vocabulary;
use crate::transport::{self, Event};

/// Every provider, in the order a picker offers them; the only list of providers there is.
pub static ADAPTERS: &[&dyn Adapter] = &[
    &koboldcpp::Koboldcpp,
    &codex::Codex,
    &openrouter::Openrouter,
];

/// A registered provider's name, as the config and the chat bundles write it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderKey(&'static str);

impl ProviderKey {
    /// The registered provider named `name`.
    pub fn parse(name: &str) -> Option<ProviderKey> {
        ProviderKey::all().find(|key| key.0 == name)
    }

    /// In registry order.
    pub fn all() -> impl Iterator<Item = ProviderKey> {
        ADAPTERS.iter().map(|adapter| adapter.key())
    }

    pub fn adapter(self) -> &'static dyn Adapter {
        *ADAPTERS
            .iter()
            .find(|adapter| adapter.key() == self)
            .expect("a provider key is only made for a registered adapter")
    }

    /// The provider's name as its errors and the messages it generates show it.
    pub fn label(self) -> &'static str {
        self.adapter().label()
    }

    /// As the config writes it.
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
    /// An unregistered name is refused.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        ProviderKey::parse(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown provider {name:?}")))
    }
}

/// The provider methods; a method a provider lacks answers with its default.
///
/// A method reaching the backend takes the [`Connection`], one reading only what was learned takes
/// the [`Runtime`], and a pure one takes neither.
pub trait Adapter: Sync {
    fn key(&self) -> ProviderKey;

    /// The provider's name as its errors and the messages it generates show it.
    fn label(&self) -> &'static str;

    /// The provider's descriptor as shipped: its category, address, and endpoints.
    fn shipped(&self) -> Provider;

    /// The connection-preset fields this provider adds beyond its category's.
    fn connection_fields(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether `account`, one of this provider's, holds what a request needs; a store that cannot
    /// be read counts as holding nothing.
    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState;

    /// The values a connection field of this provider takes, when it takes a closed set.
    fn field_options(&self, _field: &str) -> Option<&'static [&'static str]> {
        None
    }

    /// Each as its sampler key and the name the provider takes it under; none for a protocol it
    /// does not speak.
    fn supported_samplers(&self, protocol: Protocol) -> &'static [(&'static str, &'static str)];

    fn encode_request(&self, snapshot: &Snapshot) -> String;

    /// The provider's message in a JSON error body.
    fn parse_error(&self, json: &Value) -> String;

    /// Each entry as the request sends it.
    fn assemble_routing(
        &self,
        _chat: &Chat,
        _config: &Config,
    ) -> chat::Result<Vec<(String, Value)>> {
        Ok(Vec::new())
    }

    /// The headers every call to the backend sends, the credential among them; the account's
    /// API key as a bearer by default, none when it is blank.
    fn headers(&self, connection: &Connection) -> runtime::Result<Vec<(String, String)>> {
        Ok(bearer(&connection.api_key()?))
    }

    /// One streamed event's data, none once the stream ended; the transport's chat- and
    /// text-completions reading by default.
    fn decode_event(&self, event: Option<&str>) -> transport::Result<Event> {
        transport::decode(event)
    }

    /// What to do about the refusal `error` of the request `snapshot` planned: send it again,
    /// plan it again smaller, or fail.
    fn recover(
        &self,
        _connection: &Connection,
        _error: &transport::Error,
        _snapshot: &Snapshot,
    ) -> Recovery {
        Recovery::No
    }

    /// Logs `account` in by `method`, telling the user what to do through `notify`, whose stop
    /// flag cancels it; a provider without a login refuses.
    fn login(
        &self,
        _runtime: &Runtime,
        _account: &str,
        _method: LoginMethod,
        _notify: &Notify,
    ) -> runtime::Result<()> {
        Err(runtime::Error::NoLogin(self.key()))
    }

    /// Logs `account` out, leaving it holding nothing; a provider without a login refuses.
    fn logout(&self, _runtime: &Runtime, _account: &str) -> runtime::Result<()> {
        Err(runtime::Error::NoLogin(self.key()))
    }

    /// Revokes what the account's `entry`, read before it goes, grants at the provider; nothing by
    /// default.
    fn revoke(&self, _runtime: &Runtime, _entry: &Value) -> runtime::Result<()> {
        Ok(())
    }

    /// How far a prompt's estimate may fall short of the backend's count before any is learned.
    fn estimator_margin(&self, _protocol: Protocol) -> i64 {
        COLD_START_ESTIMATOR_MARGIN
    }

    /// The canonical name of the generation `model` belongs to, which selects a vocabulary.
    fn canonicalize_model_name(&self, _runtime: &Runtime, _model: &str) -> Option<&'static str> {
        None
    }

    /// The prompt's overhead as the provider prices it.
    fn estimate_overhead(
        &self,
        _runtime: &Runtime,
        _snapshot: &Snapshot,
    ) -> Option<Vec<(Overhead, Estimate)>> {
        None
    }

    /// Records what the listing teaches.
    fn decode_model_list(&self, _runtime: &Runtime, _body: &str) -> Vec<Model> {
        Vec::new()
    }

    fn decode_model_provider_list(&self, _body: &str) -> Vec<ModelProvider> {
        Vec::new()
    }

    /// The model the backend serves the connection with.
    fn provider_model(&self, connection: &Connection) -> runtime::Result<Option<String>> {
        Ok(connection.model())
    }

    fn max_context_size(&self, _connection: &Connection) -> Option<i64> {
        None
    }

    /// The backend's count of `text` alone; none for empty text or when it cannot count.
    fn count_content_tokens(&self, _connection: &Connection, _text: &str) -> Option<i64> {
        None
    }

    /// The backend's count of the candidate at `index` in `items` as the prompt renders it.
    fn count_item(
        &self,
        _connection: &Connection,
        _inputs: &Inputs,
        _items: &[Candidate],
        _index: usize,
    ) -> Option<i64> {
        None
    }

    /// The whole prompt's count, and the method that counted it.
    fn count_prompt(
        &self,
        _connection: &Connection,
        _snapshot: &Snapshot,
    ) -> Option<(i64, Method)> {
        None
    }

    /// Asks the backend to stop generating; a failure is ignored.
    fn abort_generation(&self, _connection: &Connection) {}

    /// Settles the finished message's counts, learning what the reply taught.
    fn finalize(
        &self,
        _connection: &Connection,
        _message: &mut ModelMessage,
        _reasoning_tokens_base: u64,
        _snapshot: &Snapshot,
    ) -> runtime::Result<()> {
        Ok(())
    }
}

/// What a refused request does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Fail with the refusal.
    No,
    /// Plan the prompt again within one margin less and send that.
    Replan,
    /// Send the same body again with fresh headers.
    Resend,
}

/// A bearer authorization of `key`; none when it is blank.
pub fn bearer(key: &str) -> Vec<(String, String)> {
    if key.trim().is_empty() {
        return Vec::new();
    }
    vec![("Authorization".to_owned(), format!("Bearer {key}"))]
}

/// What an account of a provider holds, in the provider's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialState {
    /// A provider authenticating with an API key, and whether the account holds one.
    Key { present: bool },
    /// A provider authenticating with a login, and whether the account is logged in.
    Login { logged_in: bool },
}

/// The state of an account holding an API key, as every key provider reads it.
fn key_credential_state(key: ProviderKey, runtime: &Runtime, account: &str) -> CredentialState {
    let api_key = learned(
        runtime.api_key(key, account),
        "Reading the account's API key",
    );
    CredentialState::Key {
        present: api_key.flatten().is_some(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: String,
    /// Its name, else its id.
    pub name: String,
    pub context_length: Option<i64>,
}

/// A provider a provider routes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelProvider {
    /// Its slug.
    pub id: String,
    /// Its name, else its slug.
    pub name: String,
}

fn endpoint(intent: EndpointIntent, path: &str) -> ProviderEndpoint {
    ProviderEndpoint {
        intent,
        path: path.to_owned(),
        host: None,
    }
}

fn maybe_parse(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// An endpoint's answer `body` parsed as JSON, or null, logged at `warn`, when it is not JSON.
fn parse_answer(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|error| {
        warn!("A backend answer is not JSON, so it taught nothing: {error}");
        Value::Null
    })
}

/// Each sampler under the provider's name for it; a real keeps its fractional part.
fn request_samplers(inputs: &Inputs) -> Map<String, Value> {
    let supported = inputs
        .provider
        .adapter()
        .supported_samplers(inputs.protocol);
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

/// The last message is left open when continuing.
pub(crate) fn render_text_completions_prompt(snapshot: &Snapshot) -> String {
    let continuing = snapshot.request_type == RequestType::CompletionContinue;
    snapshot
        .inputs
        .render_text_completions_prompt(&snapshot.plan.selected_items(), continuing)
        .unwrap_or_default()
}

/// The vocabulary `adapter` selects for the inputs' model, by its canonical name.
pub(crate) fn select_tokenizer_vocabulary(
    adapter: &dyn Adapter,
    runtime: &Runtime,
    inputs: &Inputs,
) -> Option<&'static str> {
    let model = inputs.model.as_deref()?;
    adapter
        .canonicalize_model_name(runtime, model)
        .and_then(find_canonical_vocabulary)
}

// The chat-completions counting a provider without a count endpoint opts into: the vocabulary
// count, the envelopes calibrated from reported usage, and the finalize from that usage.

/// The ChatML proxy template a vocabulary counts it in, ending with an open assistant turn.
pub fn render_proxy_prompt(snapshot: &Snapshot) -> String {
    let messages = snapshot
        .inputs
        .build_chat_completions_messages(&snapshot.plan.selected_items());
    let mut prompt = String::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        prompt.push_str(&format!(
            "<|im_start|>{role}\n{}<|im_end|>\n",
            message.content
        ));
    }
    prompt.push_str("<|im_start|>assistant\n");
    trace!("Rendered the proxy prompt: {prompt}");
    prompt
}

/// Among the fits of the served providers named `providers`, or of any when it is empty.
fn envelope_fit(runtime: &Runtime, snapshot: &Snapshot, providers: &[String]) -> Option<Fit> {
    runtime.providers(|state| {
        (state.calibration)
            .select_prompt_envelope_fit(snapshot, providers)
            .copied()
    })
}

/// An envelope per selected item plus the fixed overhead, when a fit of `providers`, the served
/// providers that may answer, or of any when it is empty, prices it.
pub(crate) fn calibrated_overhead(
    runtime: &Runtime,
    snapshot: &Snapshot,
    providers: &[String],
) -> Option<Vec<(Overhead, Estimate)>> {
    let fit = envelope_fit(runtime, snapshot, providers)?;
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

/// Tokenized items plus the fit's overhead, else the proxy prompt's count by the vocabulary.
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

/// The reported completion count drops reasoning past `reasoning_tokens_base`; the reported
/// prompt count teaches the envelope calibration and the parity.
pub(crate) fn finalize_from_usage(
    runtime: &Runtime,
    message: &mut ModelMessage,
    reasoning_tokens_base: u64,
    snapshot: &Snapshot,
) {
    let reasoning = message
        .reasoning_tokens
        .saturating_sub(reasoning_tokens_base);
    message.completion_tokens = message.completion_tokens.saturating_sub(reasoning);
    runtime.providers(|state| {
        state.calibration.record_prompt_envelope_sample(snapshot);
        state.parity.reconcile_prompt_parity(snapshot);
    });
}
