#![allow(dead_code)]

use std::time::Duration;

use ashyo::auth::OauthClient;
use ashyo::provider::codex;
use ashyo::runtime::Runtime;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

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

pub fn query(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_encoding::percent_decode_str(value).decode_utf8_lossy().into_owned())
    })
}
