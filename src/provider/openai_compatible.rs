use serde_json::{Map, Value, json};

use super::{
    Adapter, Model, ProviderKey, Recovery, Wire, calibrated_overhead, chat_messages, count_chat_prompt, endpoint,
    finalize_from_usage, first_text, fragments::canonical_fragment, names_overflow, non_empty, parse_answer,
    place_samplers, render_text_completions_prompt, request_samplers, rows, select_tokenizer_vocabulary, value,
};
use crate::chat::{Message, token_count};
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::{Estimate, Method, Overhead, Snapshot};
use crate::prompt::Inputs;
use crate::runtime::{Connection, Result, Runtime, counted};
use crate::transport::{self, Error};

pub const KEY: ProviderKey = ProviderKey { name: "openai-compatible", label: "OpenAI-compatible" };

const FIELDS: &[&str] = &["base_url", "model", "extra_request_fields"];

const TEXT: Wire = Wire {
    renamed: &[
        ("banned_tokens", "banned_strings"),
        ("dynamic_temperature_exponent", "dynatemp_exponent"),
        ("dynamic_temperature_range", "dynatemp_range"),
        ("grammar_string", "grammar"),
        ("ignore_eos_token", "ignore_eos"),
    ],
    skipped: &["grammar_retain_state", "render_special", "repetition_penalty_slope", "sampler_order", "trim_stop"],
};

const TEXT_ALIASES: &[(&str, &str)] = &[
    ("grammar", "grammar_string"),
    ("mirostat_mode", "mirostat"),
    ("repetition_penalty", "repeat_penalty"),
    ("repetition_penalty_range", "repeat_last_n"),
];

const CONTEXT_KEYS: &[&str] = &["context_length", "max_model_len", "context_window", "max_context_length"];

const OVERFLOW_PHRASES: &[&str] = &["context length", "maximum context", "context size", "too long"];

pub struct OpenaiCompatible;

fn text_samplers(inputs: &Inputs) -> Map<String, Value> {
    let samplers = request_samplers(inputs);
    let number = |name: &str| samplers.get(name).and_then(Value::as_f64).unwrap_or_default();
    let on = |name: &str| samplers.get(name).and_then(Value::as_bool) == Some(true);
    let (range, temperature) = (number("dynatemp_range"), number("temperature"));
    let mut body = Map::new();
    for (name, value) in &samplers {
        let value = match name.as_str() {
            "dry_sequence_breakers" if number("dry_multiplier") <= 0.0 => continue,
            "adaptive_target" | "adaptive_decay" if number("adaptive_target") < 0.0 => continue,
            "ignore_eos" => Value::Bool(on("ban_eos_token") || on("ignore_eos")),
            _ => value.clone(),
        };
        body.insert(name.clone(), value.clone());
        if let Some((_, alias)) = TEXT_ALIASES.iter().find(|(primary, _)| primary == name) {
            body.insert((*alias).to_owned(), value);
        }
        if name == "dynatemp_range" && range > 0.0 {
            body.insert("dynamic_temperature".to_owned(), Value::Bool(true));
            body.insert("dynatemp_low".to_owned(), json!((temperature - range).max(0.0)));
            body.insert("dynatemp_high".to_owned(), json!(temperature + range));
        }
    }
    body
}

fn served(snapshot: &Snapshot) -> [String; 1] {
    let address = snapshot.inputs.base_url.as_deref().and_then(|base| transport::address(base).ok());
    [address.map(|(host, port)| transport::label(&host, port)).unwrap_or_default()]
}

fn count_tokens(connection: &Connection, inputs: &Inputs, text: &str, what: &str) -> Option<usize> {
    let name = select_tokenizer_vocabulary(&OpenaiCompatible, connection.runtime, inputs)?;
    let vocabulary = counted(connection.runtime.vocabulary(name), what)?;
    counted(vocabulary.count(text), what)
}

fn reply_tokens(connection: &Connection, snapshot: &Snapshot, text: &str) -> Option<u32> {
    if text.is_empty() {
        return Some(0);
    }
    let count = count_tokens(connection, &snapshot.inputs, text, "Counting the reply")?;
    Some(token_count(count as u64))
}

impl Adapter for OpenaiCompatible {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::{ChatCompletions, ModelList, TextCompletions};
        Provider {
            key: KEY,
            category: ProviderCategory::Compatible,
            address: String::new(),
            port: None,
            ssl: false,
            endpoints: vec![
                endpoint(ChatCompletions, "chat/completions"),
                endpoint(TextCompletions, "completions"),
                endpoint(ModelList, "models"),
            ],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        FIELDS
    }

    fn wire(&self, protocol: Protocol) -> Option<Wire> {
        Some(match protocol {
            Protocol::ChatCompletions => Wire::ALL,
            Protocol::TextCompletions => TEXT,
        })
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        let inputs = &snapshot.inputs;
        let mut body = Map::new();
        body.insert("stream".to_owned(), Value::Bool(true));
        body.insert("stream_options".to_owned(), json!({"include_usage": true}));
        if let Some(model) = &inputs.model {
            body.insert("model".to_owned(), json!(model));
        }
        match inputs.protocol {
            Protocol::ChatCompletions => {
                body.insert("messages".to_owned(), chat_messages(snapshot));
                place_samplers(&mut body, inputs);
            }
            Protocol::TextCompletions => {
                body.insert("prompt".to_owned(), Value::String(render_text_completions_prompt(snapshot)));
                body.extend(text_samplers(inputs));
            }
        }
        for (key, extra) in &inputs.extra_fields {
            if extra.is_null() {
                body.shift_remove(key);
            } else {
                body.insert(key.clone(), extra.clone());
            }
        }
        Value::Object(body).to_string()
    }

    fn parse_error(&self, json: &Value) -> String {
        let paths: &[&[&str]] = &[&["error", "message"], &["error"], &["message"], &["detail"]];
        first_text(json, paths).map_or_else(|| json.to_string(), str::to_owned)
    }

    fn recover(&self, _connection: &Connection, error: &Error, _snapshot: &Snapshot) -> Recovery {
        match error {
            Error::RequestFailed { body, .. } if names_overflow(body, OVERFLOW_PHRASES) => Recovery::Replan,
            _ => Recovery::No,
        }
    }

    fn takes_typed_model(&self) -> bool {
        true
    }

    fn canonicalize_model_name(&self, _runtime: &Runtime, model: &str) -> Option<&'static str> {
        canonical_fragment(&model.to_lowercase())
    }

    fn estimate_overhead(&self, runtime: &Runtime, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        match snapshot.inputs.protocol {
            Protocol::ChatCompletions => calibrated_overhead(runtime, snapshot, &served(snapshot)),
            Protocol::TextCompletions => None,
        }
    }

    fn decode_model_list(&self, _runtime: &Runtime, body: &str) -> Vec<Model> {
        rows(&parse_answer(body), "data")
            .filter_map(|row| {
                let id = non_empty(row, "id")?;
                let window = |key: &&str| value(row, key).and_then(Value::as_i64).filter(|length| *length > 0);
                Some(Model {
                    id: id.to_owned(),
                    name: id.to_owned(),
                    context_length: CONTEXT_KEYS.iter().find_map(window),
                })
            })
            .collect()
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        match snapshot.inputs.protocol {
            Protocol::ChatCompletions => count_chat_prompt(connection, snapshot, &served(snapshot)),
            Protocol::TextCompletions => {
                let prompt = render_text_completions_prompt(snapshot);
                let count = count_tokens(connection, &snapshot.inputs, &prompt, "Counting the prompt")?;
                Some((i64::try_from(count).ok()?, Method::Tokenizer))
            }
        }
    }

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut Message,
        reasoning_tokens_base: u32,
        snapshot: &Snapshot,
    ) -> Result<()> {
        let count = |text: &str| reply_tokens(connection, snapshot, text);
        let model = message.reply_mut();
        if snapshot.streamed_reasoning
            && model.reasoning_tokens <= reasoning_tokens_base
            && let Some(reasoning) = count(&model.reasoning)
        {
            model.reasoning_tokens = reasoning;
        }
        let [host] = served(snapshot);
        let calibrated = snapshot.inputs.protocol == Protocol::ChatCompletions;
        let served = Snapshot { served_provider: calibrated.then_some(host), ..snapshot.clone() };
        finalize_from_usage(connection.runtime, model, reasoning_tokens_base, &served);
        if snapshot.backend_count.is_none()
            && let Some(content) = count(&message.content)
        {
            message.reply_mut().completion_tokens = content;
        }
        Ok(())
    }
}
