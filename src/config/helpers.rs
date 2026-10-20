use serde_json::{Map, Value};

use super::node::{check_keys, exact_field, fields, is_known, load_fields};
use super::schema::{
    ChatCompletionsSamplers, ConnectionPreset, EndpointIntent, Protocol, Provider, ProviderCategory, ProviderEndpoint,
    TextCompletionsSamplers, Ui,
};
use super::{Config, Field, ProviderKey, Result};
use crate::json::plain;

impl Ui {
    pub fn values(&self) -> Map<String, Value> {
        fields(self)
    }
}

impl Provider {
    pub fn connection_fields(&self) -> &'static [&'static str] {
        self.key.adapter().connection_fields()
    }

    pub fn endpoint(&self, intent: EndpointIntent) -> Option<&ProviderEndpoint> {
        self.endpoints.iter().find(|endpoint| endpoint.intent == intent)
    }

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

    pub fn protocol(&self, requested: Option<Protocol>) -> Option<Protocol> {
        let protocols = self.protocols();
        requested.filter(|protocol| protocols.contains(protocol)).or_else(|| protocols.first().copied())
    }

    pub fn url(&self, address: &Value, port: &Value, endpoint: &ProviderEndpoint) -> String {
        let scheme = if self.ssl { "https" } else { "http" };
        let base = match (&endpoint.host, port) {
            (Some(host), _) => format!("{scheme}://{host}"),
            (None, Value::Null) => format!("{scheme}://{}", plain(address)),
            (None, port) => format!("{scheme}://{}:{}", plain(address), plain(port)),
        };
        format!("{base}/{}", endpoint.path)
    }

    pub fn endpoint_url(&self, intent: EndpointIntent) -> Option<String> {
        let endpoint = self.endpoint(intent)?;
        Some(self.url(&self.field("address"), &self.field("port"), endpoint))
    }

    pub fn field(&self, key: &str) -> Value {
        match key {
            "address" => Value::String(self.address.clone()),
            "port" => self.port.map_or(Value::Null, Value::from),
            _ => Value::Null,
        }
    }
}

impl ProviderEndpoint {
    pub fn under(&self, base: &str) -> String {
        let (base, query) = base.split_at(base.find('?').unwrap_or(base.len()));
        format!("{}/{}{query}", base.trim_end_matches('/'), self.path)
    }
}

impl Config {
    pub fn provider(&self, key: ProviderKey) -> &Provider {
        self.providers.iter().find(|provider| provider.key == key).expect("every provider key is shipped")
    }

    pub fn update_ui(&mut self, values: &Map<String, Value>) -> Result<()> {
        const PATH: &str = "config.ui";
        check_keys(values, PATH, is_known::<Ui>)?;
        let mut object = fields(&self.ui);
        object.extend(values.clone());
        self.ui = load_fields::<Ui>(&object, None, PATH).map_err(|error| {
            let key = error.path().and_then(|path| path.strip_prefix("config.ui.")).map(str::to_owned);
            match key {
                Some(key) => error.at_field(Field::Ui(key)),
                None => error,
            }
        })?;
        Ok(())
    }

    pub(crate) fn rename_account(&mut self, provider: ProviderKey, from: &str, to: &str) {
        for preset in self.account_holders(provider, from) {
            preset.account = Some(to.to_owned());
        }
    }

    pub(crate) fn clear_account(&mut self, provider: ProviderKey, name: &str) {
        for preset in self.account_holders(provider, name) {
            preset.account = None;
        }
    }

    fn account_holders(&mut self, provider: ProviderKey, name: &str) -> impl Iterator<Item = &mut ConnectionPreset> {
        (self.connection_presets.iter_mut())
            .filter(move |preset| preset.provider == provider && preset.account.as_deref() == Some(name))
    }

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
    pub fn auth_required(self) -> bool {
        match self {
            ProviderCategory::SelfHosted | ProviderCategory::OauthSubscription | ProviderCategory::Compatible => false,
            ProviderCategory::Subscription => true,
        }
    }
}

pub fn request_sampler_value(protocol: Protocol, key: &str, value: &Value) -> Value {
    let exact = match protocol {
        Protocol::TextCompletions => exact_field::<TextCompletionsSamplers>(key, value),
        Protocol::ChatCompletions => exact_field::<ChatCompletionsSamplers>(key, value),
    };
    exact.unwrap_or_else(|| value.clone())
}

pub fn sampler_active(key: &str, value: &Value) -> bool {
    match (key, value) {
        (_, Value::Null) => false,
        ("banned_tokens" | "stop", Value::Array(items)) => !items.is_empty(),
        ("grammar_string", Value::String(text)) => !text.is_empty(),
        ("logit_bias", Value::Object(biases)) => !biases.is_empty(),
        ("seed", Value::Number(seed)) => seed.as_i64().is_none_or(|seed| seed >= 0),
        _ => true,
    }
}
