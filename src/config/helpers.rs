//! Provider, sampler, and connection-field rules.

use serde_json::{Map, Value};

use super::node::{check_keys, exact_field, fields, is_known, load_fields};
use super::schema::*;
use super::{Config, Error, Field, ProviderKey, Result};
use crate::json::plain;

impl Ui {
    /// Every preference and its value, in its JSON form, as a frontend reads them.
    pub fn values(&self) -> Map<String, Value> {
        fields(self)
    }
}

impl Provider {
    /// Beyond the universal fields: the provider category's, then its own.
    pub fn connection_fields(&self) -> Vec<&'static str> {
        let mut fields = self.category.connection_fields().to_vec();
        fields.extend(self.key.adapter().connection_fields());
        fields
    }

    pub fn endpoint(&self, intent: EndpointIntent) -> Option<&ProviderEndpoint> {
        self.endpoints.iter().find(|endpoint| endpoint.intent == intent)
    }

    /// The protocols the provider has an endpoint for, in endpoint order.
    pub fn protocols(&self) -> Vec<Protocol> {
        self.endpoints
            .iter()
            .filter_map(|endpoint| match endpoint.intent {
                EndpointIntent::ChatCompletions => Some(Protocol::ChatCompletions),
                EndpointIntent::TextCompletions => Some(Protocol::TextCompletions),
                _ => None,
            })
            .collect()
    }

    /// `requested` if the provider speaks it, else the first protocol it speaks.
    pub fn protocol(&self, requested: Option<Protocol>) -> Option<Protocol> {
        let protocols = self.protocols();
        requested.filter(|protocol| protocols.contains(protocol)).or_else(|| protocols.first().copied())
    }

    /// A null port is left out: the provider's scheme, then the endpoint's path; an endpoint with
    /// a host of its own is at that host instead of `address` and `port`.
    pub fn url(&self, address: &Value, port: &Value, endpoint: &ProviderEndpoint) -> String {
        let scheme = if self.ssl { "https" } else { "http" };
        let base = match (&endpoint.host, port) {
            (Some(host), _) => format!("{scheme}://{host}"),
            (None, Value::Null) => format!("{scheme}://{}", plain(address)),
            (None, port) => format!("{scheme}://{}:{}", plain(address), plain(port)),
        };
        format!("{base}/{}", endpoint.path)
    }

    /// At the provider's own address and port, without a chat.
    pub fn endpoint_url(&self, intent: EndpointIntent) -> Option<String> {
        let endpoint = self.endpoint(intent)?;
        Some(self.url(&self.field("address"), &self.field("port"), endpoint))
    }

    /// Only `address` and `port` come from the provider; null for any other field.
    pub fn field(&self, key: &str) -> Value {
        match key {
            "address" => Value::String(self.address.clone()),
            "port" => self.port.map_or(Value::Null, Value::from),
            _ => Value::Null,
        }
    }
}

impl Config {
    pub fn provider(&self, key: ProviderKey) -> &Provider {
        self.providers.iter().find(|provider| provider.key == key).expect("every provider key is shipped")
    }

    /// An unknown key or invalid value is refused with its path, e.g. `config.ui.color_scheme`.
    pub fn update_ui(&mut self, values: &Map<String, Value>) -> Result<()> {
        const PATH: &str = "config.ui";
        check_keys(values, PATH, is_known::<Ui>)?;
        let mut object = fields(&self.ui);
        object.extend(values.clone());
        self.ui = load_fields::<Ui>(&object, None, PATH).map_err(|error| match &error {
            Error::InvalidValue { path, .. } => match path.strip_prefix("config.ui.") {
                Some(key) => {
                    let field = Field::Ui(key.to_owned());
                    error.at_field(field)
                }
                None => error,
            },
            _ => error,
        })?;
        Ok(())
    }

    /// Every connection preset of `provider` naming the account `from` names `to` instead.
    pub(crate) fn rename_account(&mut self, provider: ProviderKey, from: &str, to: &str) {
        for preset in self.account_holders(provider, from) {
            preset.account = Some(to.to_owned());
        }
    }

    /// Every connection preset of `provider` naming the account `name` names none.
    pub(crate) fn clear_account(&mut self, provider: ProviderKey, name: &str) {
        for preset in self.account_holders(provider, name) {
            preset.account = None;
        }
    }

    fn account_holders(&mut self, provider: ProviderKey, name: &str) -> impl Iterator<Item = &mut ConnectionPreset> {
        (self.connection_presets.iter_mut())
            .filter(move |preset| preset.provider == provider && preset.account.as_deref() == Some(name))
    }

    /// The sampler keys of `protocol`, in schema order.
    pub fn sampler_keys(&self, protocol: Protocol) -> Vec<String> {
        let defaults = &self.sampler_defaults;
        let fields = match protocol {
            Protocol::ChatCompletions => fields(&defaults.chat_completions),
            Protocol::TextCompletions => fields(&defaults.text_completions),
        };
        fields.into_iter().map(|(key, _)| key).collect()
    }
}

impl ProviderCategory {
    /// A subscription's needs an API key; a self-hosted one's does not, nor does one logged
    /// into, whose credential is its login.
    pub fn auth_required(self) -> bool {
        match self {
            ProviderCategory::SelfHosted | ProviderCategory::OauthSubscription => false,
            ProviderCategory::Subscription => true,
        }
    }
}

/// A real keeps its fractional part, so a whole temperature is `1.0`; other types pass as is.
pub fn request_sampler_value(protocol: Protocol, key: &str, value: &Value) -> Value {
    let exact = match protocol {
        Protocol::TextCompletions => exact_field::<TextCompletionsSamplers>(key, value),
        Protocol::ChatCompletions => exact_field::<ChatCompletionsSamplers>(key, value),
    };
    exact.unwrap_or_else(|| value.clone())
}

/// Empty `banned_tokens`/`stop`/`grammar_string`/`logit_bias` and negative `seed` are not sent.
pub fn sampler_active(key: &str, value: &Value) -> bool {
    match (key, value) {
        ("banned_tokens" | "stop", Value::Array(items)) => !items.is_empty(),
        ("grammar_string", Value::String(text)) => !text.is_empty(),
        ("logit_bias", Value::Object(biases)) => !biases.is_empty(),
        ("seed", Value::Number(seed)) => seed.as_i64().is_none_or(|seed| seed >= 0),
        _ => true,
    }
}
