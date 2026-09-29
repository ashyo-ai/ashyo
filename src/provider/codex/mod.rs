//! The Codex provider: the ChatGPT subscription's model backend, spoken as the OpenAI Responses wire
//! format and reached through an OAuth login; counted with a vocabulary and its reported usage.

mod stream;

use std::time::Duration;

use log::warn;
use serde_json::{Map, Value, json};

use super::{
    Adapter, CredentialState, Model, ProviderKey, Recovery, calibrated_overhead, count_chat_prompt,
    finalize_from_usage, fragments::canonical_fragment, non_empty, parse_answer, request_samplers,
    value,
};
use crate::auth::{self, Issuer, Method, Oauth, OauthClient, Tokens};
use crate::chat::ModelMessage;
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory, ProviderEndpoint};
use crate::context::{Estimate, Method as CountMethod, Overhead, Snapshot};
use crate::prompt::Role;
use crate::runtime::{Connection, Error, Notify, Result, Runtime, learned};
use crate::transport::{self, Event};

pub use stream::decode_event;

pub const KEY: ProviderKey = ProviderKey("openai-codex");

/// The issuer's host, a second one beside the backend's.
const ISSUER: &str = "auth.openai.com";

/// Whose models the backend serves, the provider every calibration envelope is sampled under.
pub const SERVED_PROVIDER: &str = "openai";

/// The client Codex's requests and login name themselves as.
const ORIGINATOR: &str = "ashyo";

/// The chat-completions samplers the Codex CLI's own request carries, under their dotted places
/// in the Responses body.
const SAMPLERS: &[(&str, &str)] = &[
    ("reasoning_effort", "reasoning.effort"),
    ("verbosity", "text.verbosity"),
];

/// The phrases an overflow's 400 names: OpenAI's code, then the prose its upstreams use.
const OVERFLOW_PHRASES: &[&str] = &[
    "context_length_exceeded",
    "maximum context length",
    "context length exceeded",
];

/// The Codex CLI's login, pinned at `openai/codex@f60dfe80b5c97be25e7c69b3792c0bf4bfcd3c50`
/// (`codex-rs/login/src/server.rs`, `device_code_auth.rs`).
pub const OAUTH_CLIENT: OauthClient = OauthClient {
    client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
    scope: "openid profile email offline_access api.connectors.read api.connectors.invoke",
    authorize_parameters: &[
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", ORIGINATOR),
    ],
    // The second is in the client's Hydra redirect URI allow-list too.
    callback_ports: &[1455, 1457],
    device_verification_url: "https://auth.openai.com/codex/device",
    device_redirect: "https://auth.openai.com/deviceauth/callback",
    account_claim: ("https://api.openai.com/auth", "chatgpt_account_id"),
    refresh_window: Duration::from_secs(5 * 60),
    request_timeout: Duration::from_secs(30),
    refresh_timeout: Duration::from_secs(15),
    revoke_timeout: Duration::from_secs(10),
    device_deadline: Duration::from_secs(15 * 60),
    device_poll_floor: Duration::from_secs(5),
};

pub struct Codex;

fn issuer_endpoint(intent: EndpointIntent, path: &str) -> ProviderEndpoint {
    ProviderEndpoint {
        intent,
        path: path.to_owned(),
        host: Some(ISSUER.to_owned()),
    }
}

/// The issuer's endpoints as `provider` places them.
fn issuer(provider: &Provider) -> Issuer {
    let url = |intent| provider.endpoint_url(intent).unwrap_or_default();
    Issuer {
        authorize: url(EndpointIntent::Authorize),
        token: url(EndpointIntent::Token),
        revoke: url(EndpointIntent::Revoke),
        device_user_code: url(EndpointIntent::DeviceUserCode),
        device_token: url(EndpointIntent::DeviceToken),
    }
}

/// The login of `account`, at the issuer `provider` names.
pub fn oauth<'a>(runtime: &'a Runtime, provider: &Provider, account: &'a str) -> Oauth<'a> {
    Oauth {
        client: &OAUTH_CLIENT,
        issuer: issuer(provider),
        http: runtime,
        store: runtime.credentials(),
        provider: KEY,
        account,
    }
}

/// The connection's account's tokens, refreshed as due or when forced; refused without a login.
fn tokens(connection: &Connection, force: bool) -> Result<Tokens> {
    let account = connection.account().ok_or(Error::NotLoggedIn(KEY))?;
    let provider = connection.config.provider(KEY);
    let oauth = oauth(connection.runtime, provider, &account);
    oauth.tokens(force)?.ok_or(Error::NotLoggedIn(KEY))
}

/// Every request's: the bearer, the ChatGPT account, the client, and the chat as the session.
pub fn request_headers(tokens: &Tokens, session: &str) -> Vec<(String, String)> {
    [
        ("Authorization", format!("Bearer {}", tokens.access_token)),
        ("chatgpt-account-id", tokens.account_id.clone()),
        ("originator", ORIGINATOR.to_owned()),
        ("x-client-version", env!("CARGO_PKG_VERSION").to_owned()),
        ("session-id", session.to_owned()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// `error.message`, else `message`, else the body.
fn parse_error(json: &Value) -> String {
    (value(json, "error").and_then(|error| non_empty(error, "message")))
        .or_else(|| non_empty(json, "message"))
        .map_or_else(|| json.to_string(), str::to_owned)
}

/// Whether a refusal's body names the context window.
fn names_overflow(body: &str) -> bool {
    let body = body.to_lowercase();
    OVERFLOW_PHRASES.iter().any(|phrase| body.contains(phrase))
}

/// A message item of `role` with one text part of `kind`.
fn item(role: &str, kind: &str, text: String) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

/// The Responses body less the tool machinery: the system messages as the instructions, the
/// rest as input items, and each sampler set at its dotted place.
fn encode_responses_request(snapshot: &Snapshot) -> String {
    let inputs = &snapshot.inputs;
    let messages = inputs.build_chat_completions_messages(&snapshot.plan.selected_items());
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    for message in messages {
        match message.role {
            Role::System => instructions.push(message.content),
            Role::User => input.push(item("user", "input_text", message.content)),
            Role::Assistant => input.push(item("assistant", "output_text", message.content)),
        }
    }
    let mut body = Map::new();
    body.insert("model".to_owned(), json!(inputs.model));
    if !instructions.is_empty() {
        body.insert("instructions".to_owned(), json!(instructions.join("\n\n")));
    }
    body.insert("input".to_owned(), Value::Array(input));
    body.insert("stream".to_owned(), Value::Bool(true));
    body.insert("store".to_owned(), Value::Bool(false));
    body.insert("reasoning".to_owned(), Value::Object(Map::new()));
    for (name, value) in request_samplers(inputs)
        .into_iter()
        .filter(|(_, v)| !v.is_null())
    {
        let (object, key) = name.split_once('.').unwrap_or((&name, ""));
        let object = body
            .entry(object)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(object) = object.as_object_mut() {
            object.insert(key.to_owned(), value);
        }
    }
    body["reasoning"]["summary"] = json!("auto");
    Value::Object(body).to_string()
}

/// Each listed model the account may run: `slug` else `id`, `display_name` with its dashes as
/// spaces, and `context_window` else `max_context_window`; hidden rows left out.
pub fn decode_model_list(body: &str) -> Vec<Model> {
    let body = parse_answer(body);
    let rows = value(&body, "models").and_then(Value::as_array);
    let text = |row: &Value, key| non_empty(row, key).map(str::to_owned);
    let window = |row: &Value, key| value(row, key).and_then(Value::as_i64).filter(|n| *n > 0);
    (rows.into_iter().flatten())
        .filter(|row| value(row, "visibility").and_then(Value::as_str) != Some("hide"))
        .filter_map(|row| {
            let id = text(row, "slug").or_else(|| text(row, "id"))?;
            let name =
                text(row, "display_name").map_or_else(|| id.clone(), |n| n.replace('-', " "));
            Some(Model {
                context_length: window(row, "context_window")
                    .or_else(|| window(row, "max_context_window")),
                id,
                name,
            })
        })
        .collect()
}

impl Adapter for Codex {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn label(&self) -> &'static str {
        "OpenAI Codex"
    }

    /// Logged in when the account holds a login's tokens; read without asking the issuer.
    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState {
        let entry = learned(
            runtime.credential(KEY, account),
            "Reading the account's login",
        );
        CredentialState::Login {
            logged_in: (entry.flatten().as_ref())
                .and_then(Tokens::from_entry)
                .is_some(),
        }
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::*;
        Provider {
            key: KEY,
            category: ProviderCategory::OauthSubscription,
            address: "chatgpt.com".to_owned(),
            port: None,
            ssl: true,
            endpoints: vec![
                super::endpoint(ChatCompletions, "backend-api/codex/responses"),
                super::endpoint(ModelList, "backend-api/codex/models?client_version=99.0.0"),
                issuer_endpoint(Authorize, "oauth/authorize"),
                issuer_endpoint(Token, "oauth/token"),
                issuer_endpoint(Revoke, "oauth/revoke"),
                issuer_endpoint(DeviceUserCode, "api/accounts/deviceauth/usercode"),
                issuer_endpoint(DeviceToken, "api/accounts/deviceauth/token"),
            ],
        }
    }

    fn supported_samplers(&self, protocol: Protocol) -> &'static [(&'static str, &'static str)] {
        match protocol {
            Protocol::ChatCompletions => SAMPLERS,
            Protocol::TextCompletions => &[],
        }
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        encode_responses_request(snapshot)
    }

    fn parse_error(&self, json: &Value) -> String {
        parse_error(json)
    }

    /// The login's, refreshed when due.
    fn headers(&self, connection: &Connection) -> Result<Vec<(String, String)>> {
        Ok(request_headers(
            &tokens(connection, false)?,
            &connection.chat.id,
        ))
    }

    fn decode_event(&self, event: Option<&str>) -> transport::Result<Event> {
        decode_event(event)
    }

    /// A 401 not yet resent refreshes the login and resends; a 400 naming the window replans.
    fn recover(
        &self,
        connection: &Connection,
        error: &transport::Error,
        snapshot: &Snapshot,
    ) -> Recovery {
        match error {
            transport::Error::RequestFailed { status: 401, .. } if !snapshot.resent => {
                match tokens(connection, true) {
                    Ok(_) => Recovery::Resend,
                    Err(failure) => {
                        warn!("Refreshing the login after a 401 failed: {failure}");
                        Recovery::No
                    }
                }
            }
            transport::Error::RequestFailed {
                status: 400, body, ..
            } if names_overflow(body) => Recovery::Replan,
            _ => Recovery::No,
        }
    }

    fn login(
        &self,
        runtime: &Runtime,
        account: &str,
        method: Method,
        notify: &Notify,
    ) -> Result<()> {
        let provider = runtime.config().provider(KEY).clone();
        let oauth = oauth(runtime, &provider, account);
        let notice = |text: String| notify.notice(text);
        match method {
            Method::Browser => oauth.browser_login(notify.stop(), &notice, &auth::open_browser)?,
            Method::Device => oauth.device_login(notify.stop(), &notice)?,
        }
        Ok(())
    }

    fn logout(&self, runtime: &Runtime, account: &str) -> Result<()> {
        let provider = runtime.config().provider(KEY).clone();
        Ok(oauth(runtime, &provider, account).logout()?)
    }

    fn revoke(&self, runtime: &Runtime, entry: &Value) -> Result<()> {
        let provider = runtime.config().provider(KEY).clone();
        Ok(oauth(runtime, &provider, "").revoke(entry)?)
    }

    /// Through the shared fragment table, so `gpt-5.3-codex` is a `gpt-5`.
    fn canonicalize_model_name(&self, _runtime: &Runtime, model: &str) -> Option<&'static str> {
        canonical_fragment(&model.to_lowercase())
    }

    fn estimate_overhead(
        &self,
        runtime: &Runtime,
        snapshot: &Snapshot,
    ) -> Option<Vec<(Overhead, Estimate)>> {
        calibrated_overhead(runtime, snapshot, &[SERVED_PROVIDER.to_owned()])
    }

    fn decode_model_list(&self, _runtime: &Runtime, body: &str) -> Vec<Model> {
        decode_model_list(body)
    }

    /// The listed window of the connection's model.
    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let model = connection.model()?;
        let url = connection.url(EndpointIntent::ModelList).ok()??;
        let body = connection.http_get(&url, "Context window detection failed.");
        let body = learned(body, "Fetching the context size")?;
        (decode_model_list(&body).into_iter())
            .find(|entry| entry.id == model)?
            .context_length
    }

    fn count_prompt(
        &self,
        connection: &Connection,
        snapshot: &Snapshot,
    ) -> Option<(i64, CountMethod)> {
        count_chat_prompt(connection, snapshot, &[SERVED_PROVIDER.to_owned()])
    }

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut ModelMessage,
        reasoning_tokens_base: u64,
        snapshot: &Snapshot,
    ) -> Result<()> {
        finalize_from_usage(connection.runtime, message, reasoning_tokens_base, snapshot);
        Ok(())
    }
}
