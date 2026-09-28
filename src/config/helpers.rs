
use serde_json::{Map, Value};

use super::node::{Node, check_keys, fields};
use super::schema::*;
use super::{Config, Result};

impl Ui {
    /// Every preference and its value, in its JSON form, as a frontend reads them.
    pub fn values(&self) -> Map<String, Value> {
        fields(self)
    }
}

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

    /// The URL of `endpoint` at `address` and `port`, a null port leaving it out: the
    /// provider's scheme, then the endpoint's path.
    pub fn url(&self, address: &Value, port: &Value, endpoint: &ProviderEndpoint) -> String {
        let scheme = if self.ssl { "https" } else { "http" };
        let address = url_part(address);
        let base = match port {
            Value::Null => format!("{scheme}://{address}"),
            port => format!("{scheme}://{address}:{}", url_part(port)),
        };
        format!("{base}/{}", endpoint.path)
    }

    pub fn endpoint_url(&self, intent: EndpointIntent) -> Option<String> {
        let endpoint = self.endpoint(intent)?;
        Some(self.url(&self.field("address"), &self.field("port"), endpoint))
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

/// Text in a URL: a string as itself, any other value as its JSON.
fn url_part(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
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

    /// Set each preference in `values` on [`Config::ui`], as a load reads it. An unknown key or an
    /// invalid value is refused with its path, such as `config.ui.color_scheme`, and changes
    /// nothing.
    pub fn update_ui(&mut self, values: &Map<String, Value>) -> Result<()> {
        const PATH: &str = "config.ui";
        check_keys(values, PATH, Ui::is_known)?;
        let mut object = fields(&self.ui);
        object.extend(values.clone());
        self.ui = Ui::load_fields(&object, None, PATH)?;
        Ok(())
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
    /// Whether a connection to a provider of this category needs an API key: a subscription's
    /// does, a self-hosted one's does not.
    pub fn auth_required(self) -> bool {
        match self {
            ProviderCategory::SelfHosted => false,
            ProviderCategory::Subscription => true,
        }
    }
}

/// `value`, the JSON form of the sampler `key` of `protocol`, as a request writes it: a real
/// keeps its fractional part, so that a whole temperature is `1.0` rather than `1`. A value that
/// is not the sampler's type is left as it is.
pub fn request_sampler_value(protocol: Protocol, key: &str, value: &Value) -> Value {
    let exact = match protocol {
        Protocol::TextCompletions => TextCompletionsSamplers::exact_field(key, value),
        Protocol::ChatCompletions => ChatCompletionsSamplers::exact_field(key, value),
    };
    exact.unwrap_or_else(|| value.clone())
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

/// The text-completions samplers koboldcpp takes, each as its sampler key and the name koboldcpp
/// takes it under.
const KOBOLDCPP_SAMPLERS: &[(&str, &str)] = &[
    ("adaptive_decay", "adaptive_decay"),
    ("adaptive_target", "adaptive_target"),
    ("add_bos_token", "add_bos_token"),
    ("ban_eos_token", "ban_eos_token"),
    ("banned_tokens", "banned_tokens"),
    ("do_sample", "do_sample"),
    ("dry_allowed_length", "dry_allowed_length"),
    ("dry_base", "dry_base"),
    ("dry_multiplier", "dry_multiplier"),
    ("dry_penalty_last_n", "dry_penalty_last_n"),
    ("dry_sequence_breakers", "dry_sequence_breakers"),
    ("dynamic_temperature", "dynatemp"),
    ("dynamic_temperature_exponent", "dynatemp_exponent"),
    ("dynamic_temperature_max", "temp_max"),
    ("dynamic_temperature_min", "temp_min"),
    ("epsilon_cutoff", "epsilon_cutoff"),
    ("eta_cutoff", "eta_cutoff"),
    ("frequency_penalty", "frequency_penalty"),
    ("grammar_string", "grammar"),
    ("grammar_retain_state", "grammar_retain_state"),
    ("ignore_eos_token", "ignore_eos_token"),
    ("logit_bias", "logit_biases"),
    ("max_tokens", "max_length"),
    ("min_keep", "min_keep"),
    ("min_p", "min_p"),
    ("mirostat_mode", "mirostat"),
    ("mirostat_eta", "mirostat_eta"),
    ("mirostat_tau", "mirostat_tau"),
    ("num_beams", "num_beams"),
    ("presence_penalty", "presence_penalty"),
    ("render_special", "render_special"),
    ("repetition_penalty", "rep_pen"),
    ("repetition_penalty_decay", "rep_pen_decay"),
    ("repetition_penalty_range", "rep_pen_range"),
    ("repetition_penalty_size", "rep_pen_size"),
    ("repetition_penalty_slope", "rep_pen_slope"),
    ("sampler_order", "sampler_order"),
    ("seed", "sampler_seed"),
    ("skip_special_tokens", "skip_special_tokens"),
    ("skew", "skew"),
    ("smoothing_curve", "smoothing_curve"),
    ("smoothing_factor", "smoothing_factor"),
    (
        "spaces_between_special_tokens",
        "spaces_between_special_tokens",
    ),
    ("stop", "stop_sequence"),
    ("temperature", "temperature"),
    ("tfs", "tfs"),
    ("top_a", "top_a"),
    ("top_k", "top_k"),
    ("top_n_sigma", "nsigma"),
    ("top_p", "top_p"),
    ("trim_stop", "trim_stop"),
    ("typical_p", "typical"),
    ("xtc_probability", "xtc_probability"),
    ("xtc_threshold", "xtc_threshold"),
];

/// The chat-completions samplers OpenRouter takes, each under its own sampler key.
const OPENROUTER_SAMPLERS: &[(&str, &str)] = &[
    ("frequency_penalty", "frequency_penalty"),
    ("logit_bias", "logit_bias"),
    ("max_tokens", "max_tokens"),
    ("min_p", "min_p"),
    ("presence_penalty", "presence_penalty"),
    ("repetition_penalty", "repetition_penalty"),
    ("seed", "seed"),
    ("stop", "stop"),
    ("temperature", "temperature"),
    ("top_a", "top_a"),
    ("top_k", "top_k"),
    ("top_p", "top_p"),
    ("verbosity", "verbosity"),
];

impl ProviderKey {
    /// The provider's name as its errors and the messages it generates show it.
    pub fn label(self) -> &'static str {
        match self {
            ProviderKey::Koboldcpp => "KoboldCPP",
            ProviderKey::Openrouter => "OpenRouter",
        }
    }

    /// The samplers of the protocol the provider speaks that it takes, each as its sampler key
    /// and the name the provider takes it under.
    pub fn supported_samplers(self) -> &'static [(&'static str, &'static str)] {
        match self {
            ProviderKey::Koboldcpp => KOBOLDCPP_SAMPLERS,
            ProviderKey::Openrouter => OPENROUTER_SAMPLERS,
        }
    }
}
