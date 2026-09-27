//! Provider, sampler, and connection-field rules.

use serde_json::Value;

use super::Config;
use super::node::fields;
use super::schema::*;

impl Provider {
    /// The connection-preset fields beyond the universal ones that apply to a preset of this
    /// provider: its category's, then its own.
    pub fn connection_fields(&self) -> Vec<&'static str> {
        let mut fields = self.category.connection_fields().to_vec();
        fields.extend(self.key.connection_fields());
        fields
    }

    /// The endpoint with `intent`.
    pub fn endpoint(&self, intent: EndpointIntent) -> Option<&ProviderEndpoint> {
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.intent == intent)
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
        requested
            .filter(|protocol| protocols.contains(protocol))
            .or_else(|| protocols.first().copied())
    }

    /// The provider's value for a connection-preset field it also has, `address` or `port`;
    /// null for any other field.
    pub fn field(&self, key: &str) -> Value {
        match key {
            "address" => Value::String(self.address.clone()),
            "port" => self.port.map_or(Value::Null, Value::from),
            _ => Value::Null,
        }
    }
}

impl Config {
    /// The shipped provider with `key`.
    pub fn provider(&self, key: ProviderKey) -> &Provider {
        self.providers
            .iter()
            .find(|provider| provider.key == key)
            .expect("every provider key is shipped")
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

/// Whether a sampler with `key` holding `value` is sent: not when `banned_tokens` or `stop` is an
/// empty list, `grammar_string` an empty string, `logit_bias` an empty object, or `seed` a negative
/// integer; always otherwise.
pub fn sampler_active(key: &str, value: &Value) -> bool {
    match (key, value) {
        ("banned_tokens" | "stop", Value::Array(items)) => !items.is_empty(),
        ("grammar_string", Value::String(text)) => !text.is_empty(),
        ("logit_bias", Value::Object(biases)) => !biases.is_empty(),
        ("seed", Value::Number(seed)) => seed.as_i64().is_none_or(|seed| seed >= 0),
        _ => true,
    }
}
