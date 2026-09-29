//! Codex over loopback: its logins staged in `auth.json`, its backend and issuer pointed at
//! loopback servers, and the browser flow's callback fetched as a browser would.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use ashyo::auth::OauthClient;
use ashyo::config::{Config, Provider};
use ashyo::provider::codex;
use ashyo::runtime::Runtime;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

/// The Codex account the tests log in.
pub const ACCOUNT: &str = "Work";

/// The ChatGPT account id every staged id token carries.
pub const ACCOUNT_ID: &str = "acct-123";

/// Codex's client on any free callback port, polling a device login without waiting.
pub const CLIENT: OauthClient = OauthClient {
    callback_ports: &[0],
    device_poll_floor: Duration::from_millis(10),
    ..codex::OAUTH_CLIENT
};

/// A JWT whose payload carries `account_id` where Codex issues it; unsigned, as nothing checks.
pub fn id_token(account_id: &str) -> String {
    let payload = json!({"https://api.openai.com/auth": {"chatgpt_account_id": account_id}});
    let payload = URL_SAFE_NO_PAD.encode(payload.to_string());
    format!("eyJhbGciOiJub25lIn0.{payload}.signature")
}

/// A token endpoint's answer issuing `access` and `refresh` for an hour.
pub fn issued(access: &str, refresh: &str) -> String {
    json!({
        "access_token": access,
        "refresh_token": refresh,
        "id_token": id_token(ACCOUNT_ID),
        "expires_in": 3600,
    })
    .to_string()
}

/// A login's entry holding `access`, expiring `expires_in` seconds from now.
pub fn login_entry(access: &str, expires_in: i64) -> Value {
    let expires_at = Timestamp::now()
        .checked_add(SignedDuration::from_secs(expires_in))
        .unwrap();
    json!({
        "type": "oauth",
        "access_token": access,
        "refresh_token": "refresh-1",
        "id_token": id_token(ACCOUNT_ID),
        "account_id": ACCOUNT_ID,
        "expires_at": expires_at.to_string(),
    })
}

/// Codex's `account` holds a login with the access token `access-1`, expiring as said.
pub fn stage_login(runtime: &Runtime, account: &str, expires_in: i64) {
    let entry = login_entry("access-1", expires_in);
    runtime.set_credential(codex::KEY, account, entry).unwrap();
}

/// Codex's descriptor with its backend on the loopback `backend` and its issuer on `issuer`.
pub fn loopback_provider(runtime: &Runtime, backend: u16, issuer: u16) -> Provider {
    let mut provider = runtime.config().provider(codex::KEY).clone();
    provider.address = "127.0.0.1".to_owned();
    provider.port = Some(backend.into());
    provider.ssl = false;
    for endpoint in &mut provider.endpoints {
        if endpoint.host.is_some() {
            endpoint.host = Some(format!("127.0.0.1:{issuer}"));
        }
    }
    provider
}

/// The config of `runtime` with Codex on loopback.
pub fn loopback_codex_config(runtime: &Runtime, backend: u16, issuer: u16) -> Config {
    let provider = loopback_provider(runtime, backend, issuer);
    let mut config = runtime.config();
    let shipped = (config.providers.iter_mut())
        .find(|shipped| shipped.key == codex::KEY)
        .unwrap();
    *shipped = provider;
    config
}

/// The runtime's own Codex descriptor on loopback, for what reads it: logins and removals.
pub fn point_codex(runtime: &Runtime, backend: u16, issuer: u16) {
    runtime.set_provider(loopback_provider(runtime, backend, issuer));
}

/// The query parameter `key` of `url`, percent-decoded.
pub fn query(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// A browser's GET of a loopback `http://localhost:<port>/…` URL: its status and body.
pub fn fetch(url: &str) -> (u16, String) {
    let rest = url.strip_prefix("http://localhost:").unwrap();
    let (port, target) = rest.split_at(rest.find('/').unwrap());
    let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
    let request = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1.to_owned();
    (status, body)
}
