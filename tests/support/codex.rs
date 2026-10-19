#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ashyo::auth::OauthClient;
use ashyo::config::{Config, Provider};
use ashyo::provider::codex;
use ashyo::runtime::Runtime;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use super::http::serve;
use super::port::point_at_loopback;

pub const ACCOUNT: &str = "Work";

pub const ACCOUNT_ID: &str = "acct-123";

pub const CLIENT: OauthClient =
    OauthClient { callback_ports: &[0], device_poll_floor: Duration::from_millis(10), ..codex::OAUTH_CLIENT };

pub fn id_token(account_id: &str) -> String {
    let payload = json!({"https://api.openai.com/auth": {"chatgpt_account_id": account_id}});
    let payload = URL_SAFE_NO_PAD.encode(payload.to_string());
    format!("eyJhbGciOiJub25lIn0.{payload}.signature")
}

pub fn issued(access: &str, refresh: &str) -> String {
    json!({
        "access_token": access,
        "refresh_token": refresh,
        "id_token": id_token(ACCOUNT_ID),
        "expires_in": 3600,
    })
    .to_string()
}

pub fn login_entry(access: &str, expires_in: i64) -> Value {
    let expires_at = Timestamp::now().checked_add(SignedDuration::from_secs(expires_in)).unwrap();
    json!({
        "type": "oauth",
        "access_token": access,
        "refresh_token": "refresh-1",
        "id_token": id_token(ACCOUNT_ID),
        "account_id": ACCOUNT_ID,
        "expires_at": expires_at.to_string(),
    })
}

pub fn stage_login(runtime: &Runtime, account: &str, expires_in: i64) {
    let entry = login_entry("access-1", expires_in);
    runtime.set_credential(codex::KEY, account, entry).unwrap();
}

pub fn loopback_provider(runtime: &Runtime, backend: u16, issuer: u16) -> Provider {
    let mut provider = runtime.config().provider(codex::KEY).clone();
    point_at_loopback(&mut provider, backend, Some(issuer));
    provider
}

pub fn issuer() -> (u16, Receiver<(String, String)>) {
    serve(|path, _| match path {
        "/oauth/token" => (200, issued("access-2", "refresh-2")),
        "/oauth/revoke" => (200, "{}".to_owned()),
        _ => (404, String::new()),
    })
}

pub fn loopback_codex_config(runtime: &Runtime, backend: u16, issuer: u16) -> Config {
    let provider = loopback_provider(runtime, backend, issuer);
    let mut config = runtime.config();
    let shipped = (config.providers.iter_mut()).find(|shipped| shipped.key == codex::KEY).unwrap();
    *shipped = provider;
    config
}

pub fn point_codex(runtime: &Runtime, backend: u16, issuer: u16) {
    runtime.set_provider(loopback_provider(runtime, backend, issuer));
}

pub fn query(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_encoding::percent_decode_str(value).decode_utf8_lossy().into_owned())
    })
}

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
