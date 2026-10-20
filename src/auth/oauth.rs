use std::io;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use log::{info, warn};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use super::callback::Callback;
use super::{Error, OAUTH, Result, Store};
use crate::chat::Source;
use crate::provider::ProviderKey;
use crate::transport::{self, ContentType, Listener, Stop};

pub(super) const CALLBACK_PATH: &str = "/auth/callback";

pub(super) const WAIT_INTERVAL: Duration = Duration::from_millis(100);

const EXPIRES_IN_LIMIT: i64 = 365 * 24 * 60 * 60;

const FORM: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

#[derive(Debug, Clone, Copy)]
pub struct OauthClient {
    pub client_id: &'static str,
    pub scope: &'static str,
    pub authorize_parameters: &'static [(&'static str, &'static str)],
    pub callback_ports: &'static [u16],
    pub device_verification_url: &'static str,
    pub device_redirect: &'static str,
    pub account_claim: (&'static str, &'static str),
    pub refresh_window: Duration,
    pub request_timeout: Duration,
    pub refresh_timeout: Duration,
    pub revoke_timeout: Duration,
    pub device_deadline: Duration,
    pub device_poll_floor: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub device_user_code: String,
    pub device_token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Browser,
    Device,
}

pub trait Http {
    fn post(
        &self,
        url: &str,
        body: (ContentType, &str),
        timeout: Duration,
        stop: &Stop,
    ) -> transport::Result<(u16, String)>;

    fn listen(&self, ports: &[u16]) -> io::Result<Box<dyn Listener>>;
}

#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    pub account_id: String,
    pub expires_at: Timestamp,
}

impl Tokens {
    pub fn entry(&self) -> Value {
        json!({
            "type": OAUTH,
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "id_token": self.id_token,
            "account_id": self.account_id,
            "expires_at": self.expires_at.to_string(),
        })
    }

    pub fn from_entry(entry: &Value) -> Option<Tokens> {
        if entry["type"] != OAUTH {
            return None;
        }
        let text = |key: &str| entry[key].as_str().unwrap_or_default().to_owned();
        let access_token = text("access_token");
        if access_token.is_empty() {
            return None;
        }
        let expires_at =
            (entry["expires_at"].as_str()).and_then(|text| text.parse().ok()).unwrap_or(Timestamp::UNIX_EPOCH);
        Some(Tokens {
            access_token,
            refresh_token: text("refresh_token"),
            id_token: text("id_token"),
            account_id: text("account_id"),
            expires_at,
        })
    }
}

pub fn open_browser(url: &str) -> io::Result<()> {
    let mut child =
        Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    thread::Builder::new().name("ashyo-browser".to_owned()).spawn(move || child.wait())?;
    Ok(())
}

pub(crate) fn form(pairs: &[(&str, &str)]) -> String {
    (pairs.iter())
        .map(|(key, value)| {
            let key = utf8_percent_encode(key, FORM);
            format!("{key}={}", utf8_percent_encode(value, FORM))
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn random_token(size: usize) -> Result<String> {
    let mut bytes = vec![0; size];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Oauth("The system could not supply random bytes.".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()))
}

fn failure(call: &str, url: &str, status: u16) -> Error {
    Error::Oauth(format!("{call} failed at {url}: HTTP {status}."))
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

fn account_id(id_token: &str, (object, field): (&str, &str)) -> Result<String, String> {
    if id_token.is_empty() {
        return Err("there is no id token to read the account id from".to_owned());
    }
    let parts: Vec<&str> = id_token.split('.').collect();
    let [_, payload, _] = parts[..] else {
        return Err("the id token is not a three-part JWT".to_owned());
    };
    if parts.iter().any(|part| part.is_empty()) {
        return Err("the id token is not a three-part JWT".to_owned());
    }
    let payload =
        URL_SAFE_NO_PAD.decode(payload).map_err(|error| format!("the id token's payload is not base64url: {error}"))?;
    let claims: Value =
        serde_json::from_slice(&payload).map_err(|error| format!("the id token's payload is not JSON: {error}"))?;
    (claims[object][field].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("the id token carries no {object:?} {field} claim"))
}

fn decode_tokens(body: &str, previous: Option<&Tokens>, now: Timestamp, claim: (&str, &str)) -> Result<Tokens, String> {
    let payload: Value =
        serde_json::from_str(body).map_err(|error| format!("the token response is not JSON: {error}"))?;
    let text = |key: &str, fallback: Option<&String>| {
        (payload[key].as_str())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .or_else(|| fallback.cloned())
            .unwrap_or_default()
    };
    let access_token = text("access_token", None);
    if access_token.is_empty() {
        return Err("the token response omitted access_token".to_owned());
    }
    let refresh_token = text("refresh_token", previous.map(|p| &p.refresh_token));
    let id_token = text("id_token", previous.map(|p| &p.id_token));
    if refresh_token.is_empty() || id_token.is_empty() {
        return Err("the token response omitted the refresh or id token".to_owned());
    }
    let expires_in = payload["expires_in"].as_i64().unwrap_or(0);
    if expires_in <= 0 {
        return Err("the token response omitted a valid expires_in".to_owned());
    }
    if expires_in > EXPIRES_IN_LIMIT {
        return Err(format!("the token response's expires_in of {expires_in} seconds exceeds a year"));
    }
    let expires_at = now
        .checked_add(SignedDuration::from_secs(expires_in))
        .map_err(|error| format!("the token's expiry is out of range: {error}"))?;
    let account_id = match account_id(&id_token, claim) {
        Ok(id) => id,
        Err(_) if previous.is_some_and(|p| !p.account_id.is_empty()) => previous.expect("checked").account_id.clone(),
        Err(reason) => {
            return Err(format!("the token response carries no account id: {reason}"));
        }
    };
    Ok(Tokens { access_token, refresh_token, id_token, account_id, expires_at })
}

pub struct Oauth<'a> {
    pub client: &'a OauthClient,
    pub issuer: Issuer,
    pub http: &'a dyn Http,
    pub store: &'a Store,
    pub provider: ProviderKey,
    pub account: &'a str,
    pub source: &'a Source,
}

struct DeviceCode {
    device_auth_id: String,
    user_code: String,
    interval: Duration,
}

impl Oauth<'_> {
    fn post(&self, call: &str, url: &str, body: (ContentType, &str), timeout: Duration, stop: &Stop) -> Result<String> {
        let (status, answer) = self.http.post(url, body, timeout, stop).map_err(|error| {
            if stop.stopped() { Error::Cancelled } else { Error::Oauth(format!("{call} failed at {url}: {error}")) }
        })?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        Ok(answer)
    }

    fn decode(&self, call: &str, body: &str, previous: Option<&Tokens>) -> Result<Tokens> {
        decode_tokens(body, previous, self.source.now().jiff(), self.client.account_claim)
            .map_err(|reason| Error::Oauth(format!("{call} failed: {reason}.")))
    }

    fn stored(&self) -> Result<Option<(Tokens, u64)>> {
        let (entry, generation) = (self.store).credential_generation(self.provider, self.account)?;
        let entry =
            entry.ok_or_else(|| Error::UnknownAccount { provider: self.provider, account: self.account.to_owned() })?;
        Ok(Tokens::from_entry(&entry).map(|tokens| (tokens, generation)))
    }

    fn needs_refresh(&self, tokens: &Tokens, force: bool) -> bool {
        let window = SignedDuration::try_from(self.client.refresh_window).unwrap_or_default();
        let soon = self.source.now().jiff().checked_add(window).unwrap_or(Timestamp::MAX);
        force || tokens.account_id.is_empty() || tokens.expires_at <= soon
    }

    pub fn tokens(&self, force: bool) -> Result<Option<Tokens>> {
        let Some((tokens, _)) = self.stored()? else {
            return Ok(None);
        };
        if !self.needs_refresh(&tokens, force) {
            return Ok(Some(tokens));
        }
        let _slot = self.store.refresh_slot();
        let Some((tokens, generation)) = self.stored()? else {
            return Ok(None);
        };
        if !self.needs_refresh(&tokens, force) {
            return Ok(Some(tokens));
        }
        match self.refresh_stored(&tokens, generation) {
            Err(Error::Superseded) => self.after_supersede(),
            result => result.map(Some),
        }
    }

    fn after_supersede(&self) -> Result<Option<Tokens>> {
        let Some((tokens, generation)) = self.stored()? else {
            return Ok(None);
        };
        if !self.needs_refresh(&tokens, false) {
            return Ok(Some(tokens));
        }
        match self.refresh_stored(&tokens, generation) {
            Err(Error::Superseded) => {}
            result => return result.map(Some),
        }
        let Some((tokens, _)) = self.stored()? else {
            return Ok(None);
        };
        if tokens.account_id.is_empty() || self.needs_refresh(&tokens, false) {
            return Err(Error::Oauth(
                "The login was replaced twice while it was being refreshed, and the one now \
                 stored is already due; log in again."
                    .to_owned(),
            ));
        }
        Ok(Some(tokens))
    }

    fn refresh_stored(&self, tokens: &Tokens, generation: u64) -> Result<Tokens> {
        let refreshed = self.refresh(tokens)?;
        let entry = refreshed.entry();
        (self.store).set_credential(self.provider, self.account, entry, Some(generation))?;
        info!("Refreshed the login of {:?} account {:?}", self.provider.label(), self.account);
        Ok(refreshed)
    }

    fn refresh(&self, old: &Tokens) -> Result<Tokens> {
        let call = "Refreshing the token";
        let url = &self.issuer.token;
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &old.refresh_token),
            ("client_id", self.client.client_id),
        ]);
        let refreshed = (self.post(call, url, (ContentType::Form, &body), self.client.refresh_timeout, &Stop::never()))
            .and_then(|answer| self.decode(call, &answer, Some(old)));
        match refreshed {
            Err(error) if old.account_id.is_empty() => Err(Error::Oauth(format!(
                "The login carries no account id, and refreshing it produced none; log in \
                 again. {error}"
            ))),
            result => result,
        }
    }

    fn exchange(&self, code: &str, verifier: &str, redirect: &str, stop: &Stop) -> Result<Tokens> {
        let call = "The authorization code exchange";
        let url = &self.issuer.token;
        let body = form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", self.client.client_id),
            ("code_verifier", verifier),
        ]);
        let answer = self.post(call, url, (ContentType::Form, &body), self.client.request_timeout, stop)?;
        self.decode(call, &answer, None)
    }

    fn complete(&self, code: &str, verifier: &str, redirect: &str, stop: &Stop) -> Result<()> {
        if stop.stopped() {
            return Err(Error::Cancelled);
        }
        let tokens = self.exchange(code, verifier, redirect, stop)?;
        if stop.stopped() {
            return Err(Error::Cancelled);
        }
        (self.store).set_credential(self.provider, self.account, tokens.entry(), None)?;
        info!("Logged {:?} account {:?} in", self.provider.label(), self.account);
        Ok(())
    }

    fn authorize_url(&self, redirect: &str, challenge: &str, state: &str) -> String {
        let mut pairs = vec![
            ("response_type", "code"),
            ("client_id", self.client.client_id),
            ("redirect_uri", redirect),
            ("scope", self.client.scope),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
        ];
        pairs.extend(self.client.authorize_parameters.iter().copied());
        format!("{}?{}", self.issuer.authorize, form(&pairs))
    }

    pub fn browser_login(
        &self,
        stop: &Stop,
        notify: &dyn Fn(String),
        open: &dyn Fn(&str) -> io::Result<()>,
    ) -> Result<()> {
        let callback = Callback::bind(self.http, self.client.callback_ports)?;
        let state = random_token(32)?;
        let verifier = random_token(32)?;
        let redirect = format!("http://localhost:{}{CALLBACK_PATH}", callback.port());
        let url = self.authorize_url(&redirect, &challenge(&verifier), &state);
        if let Err(error) = open(&url) {
            warn!("Opening the browser for the login failed: {error}");
            notify(format!("Open this URL to log in: {url}"));
        }
        callback.serve(stop, &state, |code| self.complete(code, &verifier, &redirect, stop))
    }

    fn request_device_code(&self, stop: &Stop) -> Result<DeviceCode> {
        let call = "The device code request";
        let url = &self.issuer.device_user_code;
        let body = json!({"client_id": self.client.client_id}).to_string();
        let answer = self.post(call, url, (ContentType::Json, &body), self.client.request_timeout, stop)?;
        let malformed = |reason: &str| Error::Oauth(format!("{call} failed at {url}: {reason}."));
        let payload: Value =
            serde_json::from_str(&answer).map_err(|error| malformed(&format!("the answer is not JSON: {error}")))?;
        let text = |key: &str| (payload[key].as_str()).filter(|text| !text.is_empty());
        let (Some(device_auth_id), Some(user_code)) =
            (text("device_auth_id"), text("user_code").or_else(|| text("usercode")))
        else {
            return Err(malformed("the answer omitted the device id or the user code"));
        };
        let seconds = match &payload["interval"] {
            Value::Null => 0,
            Value::String(text) => (text.trim().parse::<u64>())
                .map_err(|error| malformed(&format!("the interval is not a number: {error}")))?,
            value => value.as_u64().ok_or_else(|| malformed("the interval is not a number"))?,
        };
        Ok(DeviceCode {
            device_auth_id: device_auth_id.to_owned(),
            user_code: user_code.to_owned(),
            interval: Duration::from_secs(seconds).max(self.client.device_poll_floor),
        })
    }

    fn poll_device(&self, device: &DeviceCode, stop: &Stop) -> Result<Option<(String, String)>> {
        let call = "The device login";
        let url = &self.issuer.device_token;
        let body = json!({
            "device_auth_id": device.device_auth_id,
            "user_code": device.user_code,
        })
        .to_string();
        let answered = self.http.post(url, (ContentType::Json, &body), self.client.request_timeout, stop);
        let (status, answer) = match answered {
            Ok(answer) => answer,
            Err(_) if stop.stopped() => return Err(Error::Cancelled),
            Err(transport::Error::Stalled) => return Ok(None),
            Err(error) => return Err(Error::Oauth(format!("{call} failed at {url}: {error}"))),
        };
        if status == 403 || status == 404 {
            return Ok(None);
        }
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        let payload: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
        let text = |key: &str| (payload[key].as_str()).filter(|text| !text.is_empty());
        match (text("authorization_code"), text("code_verifier"), text("code_challenge")) {
            (Some(code), Some(verifier), Some(_)) => Ok(Some((code.to_owned(), verifier.to_owned()))),
            _ => Err(Error::Oauth(format!("{call} failed at {url}: the answer omitted the PKCE fields."))),
        }
    }

    fn wait(&self, interval: Duration, deadline: Instant, stop: &Stop) -> Result<()> {
        let until = Instant::now() + interval;
        loop {
            if stop.stopped() {
                return Err(Error::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                let minutes = self.client.device_deadline.as_secs() / 60;
                return Err(Error::Oauth(format!("The device login timed out after {minutes} minutes.")));
            }
            if now >= until {
                return Ok(());
            }
            thread::sleep(WAIT_INTERVAL.min(until - now));
        }
    }

    pub fn device_login(&self, stop: &Stop, notify: &dyn Fn(String)) -> Result<()> {
        let device = self.request_device_code(stop)?;
        notify(format!("Open {} and enter code {}", self.client.device_verification_url, device.user_code));
        let deadline = Instant::now() + self.client.device_deadline;
        loop {
            if stop.stopped() {
                return Err(Error::Cancelled);
            }
            if let Some((code, verifier)) = self.poll_device(&device, stop)? {
                return self.complete(&code, &verifier, self.client.device_redirect, stop);
            }
            self.wait(device.interval, deadline, stop)?;
        }
    }

    pub fn revoke(&self, entry: &Value) -> Result<()> {
        let Some(tokens) = Tokens::from_entry(entry) else {
            return Ok(());
        };
        let call = "Revoking the token";
        let url = &self.issuer.revoke;
        let body = form(&[("token", &tokens.refresh_token), ("client_id", self.client.client_id)]);
        self.post(call, url, (ContentType::Form, &body), self.client.revoke_timeout, &Stop::never())?;
        Ok(())
    }

    pub fn logout(&self) -> Result<()> {
        let (entry, generation) = (self.store).credential_generation(self.provider, self.account)?;
        let entry =
            entry.ok_or_else(|| Error::UnknownAccount { provider: self.provider, account: self.account.to_owned() })?;
        if Tokens::from_entry(&entry).is_none() {
            return Ok(());
        }
        let revoked = self.revoke(&entry);
        let removed = (self.store).remove_credential(self.provider, self.account, generation);
        if removed.is_ok() {
            info!("Logged {:?} account {:?} out", self.provider.label(), self.account);
        }
        match (revoked, removed) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(Error::Oauth(format!("{error} The account is logged out regardless."))),
            (revoked, Err(Error::Superseded)) => {
                let revoked = revoked.err().map(|e| format!("{e} ")).unwrap_or_default();
                Err(Error::Oauth(format!("{revoked}The login changed while logging out, so it was left in place.")))
            }
            (_, Err(error)) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};

    use percent_encoding::percent_decode_str;

    use super::*;
    use crate::provider::codex;
    use crate::support::codex_support::{ACCOUNT, ACCOUNT_ID, issued, login_entry};
    use crate::support::http::{self, Gate, Routes, received};
    use crate::support::oauth::oauth;
    use crate::support::scratch;

    const CLAIM: (&str, &str) = ("https://example.test/auth", "account");

    const ISSUER: &str = "auth.openai.com";

    fn id_token(payload: &Value) -> String {
        let payload = URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("header.{payload}.signature")
    }

    #[test]
    fn a_form_escapes_all_but_the_unreserved_characters() {
        let body = form(&[("scope", "openid profile"), ("redirect_uri", "http://x/a?b=c")]);
        assert_eq!(body, "scope=openid%20profile&redirect_uri=http%3A%2F%2Fx%2Fa%3Fb%3Dc");
    }

    #[test]
    fn the_challenge_is_the_verifiers_sha256_in_base64url() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(challenge(verifier), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn the_account_id_is_the_id_tokens_claim() {
        let token = id_token(&json!({"https://example.test/auth": {"account": "acct-1"}}));
        assert_eq!(account_id(&token, CLAIM), Ok("acct-1".to_owned()));
        let elsewhere = id_token(&json!({"account": "acct-1"}));
        assert!(account_id(&elsewhere, CLAIM).is_err());
        assert!(account_id("two.parts", CLAIM).is_err());
        assert!(account_id("", CLAIM).is_err());
    }

    #[test]
    fn a_token_response_falls_back_to_the_previous_tokens() {
        let now = Timestamp::UNIX_EPOCH;
        let token = id_token(&json!({"https://example.test/auth": {"account": "acct-1"}}));
        let body = json!({"access_token": "a", "refresh_token": "r", "id_token": token, "expires_in": 60});
        let first = decode_tokens(&body.to_string(), None, now, CLAIM).unwrap();
        assert_eq!(first.account_id, "acct-1");
        assert_eq!(first.expires_at, now.checked_add(SignedDuration::from_secs(60)).unwrap());
        let refreshed = json!({"access_token": "b", "id_token": "not.a.jwt", "expires_in": 60});
        let second = decode_tokens(&refreshed.to_string(), Some(&first), now, CLAIM).unwrap();
        assert_eq!(second.refresh_token, "r");
        assert_eq!(second.account_id, "acct-1");
        for bad in [
            json!({"refresh_token": "r", "id_token": token, "expires_in": 60}),
            json!({"access_token": "a", "refresh_token": "r", "id_token": token, "expires_in": 0}),
            json!({"access_token": "a", "refresh_token": "r", "id_token": token, "expires_in": EXPIRES_IN_LIMIT + 1}),
            json!({"access_token": "a", "refresh_token": "r", "id_token": "x.y.z", "expires_in": 60}),
        ] {
            assert!(decode_tokens(&bad.to_string(), None, now, CLAIM).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_entry_round_trips_its_tokens() {
        let tokens = Tokens {
            access_token: "a".to_owned(),
            refresh_token: "r".to_owned(),
            id_token: "i".to_owned(),
            account_id: "acct".to_owned(),
            expires_at: Timestamp::from_second(1_800_000_000).unwrap(),
        };
        let entry = tokens.entry();
        assert_eq!(entry["expires_at"], "2027-01-15T08:00:00Z");
        assert!(Tokens::from_entry(&entry) == Some(tokens));
        assert!(Tokens::from_entry(&json!({"type": "none"})).is_none());
    }

    fn store(name: &str) -> Store {
        let store = Store::new(scratch::made(name).join("auth.json"));
        store.add_account(codex::KEY, ACCOUNT).unwrap();
        store
    }

    fn stage(store: &Store, access: &str, expires_in: i64) {
        store.set_credential(codex::KEY, ACCOUNT, login_entry(access, expires_in), None).unwrap();
    }

    fn issuer(path: &str, _: &str) -> (u16, String) {
        match path {
            "/oauth/token" => (200, issued("access-2", "refresh-2")),
            "/oauth/revoke" => (200, "{}".to_owned()),
            _ => (404, String::new()),
        }
    }

    fn held_issuer(routes: &Routes, gate: &Gate) -> (Receiver<()>, Receiver<http::Request>) {
        let (held, (arrive, arrivals)) = (gate.clone(), mpsc::channel());
        let requests = routes.route(ISSUER, move |path, body| {
            let _ = arrive.send(());
            held.wait();
            issuer(path, body)
        });
        (arrivals, requests)
    }

    fn fields(form: &str) -> Vec<(String, String)> {
        (form.split('&'))
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                (key.to_owned(), percent_decode_str(value).decode_utf8_lossy().into_owned())
            })
            .collect()
    }

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        (pairs.iter()).map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    }

    fn query(url: &str, key: &str) -> Option<String> {
        let (_, query) = url.split_once('?')?;
        fields(query).into_iter().find_map(|(name, value)| (name == key).then_some(value))
    }

    fn code(url: &str, code: &str) -> String {
        format!("{CALLBACK_PATH}?code={code}&state={}", query(url, "state").unwrap())
    }

    fn browser_login(routes: &Routes, store: &Store, run: impl FnOnce(&str, &http::Callback, &Stop)) -> Result<()> {
        let (sender, urls) = mpsc::channel();
        let stop = &Stop::cancellable();
        thread::scope(|scope| {
            let login = scope.spawn(move || {
                let open = |url: &str| {
                    sender.send(url.to_owned()).unwrap();
                    Ok(())
                };
                oauth(routes, store, &Source::default()).browser_login(stop, &|_| {}, &open)
            });
            let url = urls.recv_timeout(Duration::from_secs(10)).unwrap();
            let redirect = query(&url, "redirect_uri").unwrap();
            let port = redirect.strip_prefix("http://localhost:").and_then(|rest| rest.strip_suffix(CALLBACK_PATH));
            run(&url, &routes.listening(port.unwrap().parse().unwrap()).unwrap(), stop);
            login.join().unwrap()
        })
    }

    #[test]
    fn the_authorize_url_asks_the_issuer_for_a_code_under_the_clients_parameters() {
        let (routes, store, source) = (Routes::default(), Store::new(PathBuf::new()), Source::default());
        let login = oauth(&routes, &store, &source);
        let url = login.authorize_url("http://localhost:1455/auth/callback", "challenge-1", "state-1");
        let expected = concat!(
            "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann",
            "&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
            "&scope=openid%20profile%20email%20offline_access%20api.connectors.read%20api.connectors.invoke",
            "&code_challenge=challenge-1&code_challenge_method=S256&state=state-1",
            "&id_token_add_organizations=true&codex_cli_simplified_flow=true&originator=ashyo",
        );
        assert_eq!(url, expected);
    }

    #[test]
    fn a_browser_login_saves_the_tokens_for_its_callback_code_and_refuses_an_arrival_during_the_exchange_at_once() {
        let store = store("browser");
        let routes = Routes::default();
        let gate = Gate::default();
        let (arrivals, requests) = held_issuer(&routes, &gate);
        let mut authorize = String::new();
        let mut late = (0, String::new());
        let logged_in = browser_login(&routes, &store, |url, callback, _| {
            authorize = url.to_owned();
            thread::scope(|scope| {
                let claiming = scope.spawn(|| callback.get(&code(url, "code-1")).unwrap());
                arrivals.recv_timeout(Duration::from_secs(10)).unwrap();
                let (status, page) = callback.get(&code(url, "code-2")).unwrap();
                assert_eq!(status, 409, "{page}");
                assert!(page.contains("already received"), "{page}");
                gate.open();
                let (status, page) = claiming.join().unwrap();
                assert_eq!((status, page.trim()), (200, "Ashyo authentication complete. You may close this tab."));
            });
            late = callback.get(&code(url, "code-2")).unwrap();
        });
        logged_in.unwrap();
        assert_eq!(late.0, 409, "a late arrival is refused");
        assert!(late.1.contains("already received"), "{}", late.1);
        let redirect = query(&authorize, "redirect_uri").unwrap();
        let sent = received(&requests);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].path, "/oauth/token");
        let exchange = fields(&sent[0].body);
        let verifier = exchange.last().unwrap().1.clone();
        assert_eq!(
            exchange,
            pairs(&[
                ("grant_type", "authorization_code"),
                ("code", "code-1"),
                ("redirect_uri", &redirect),
                ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
                ("code_verifier", &verifier),
            ])
        );
        assert_eq!(query(&authorize, "code_challenge"), Some(challenge(&verifier)));
        let entry = store.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
        assert_eq!(entry["access_token"], "access-2");
        assert_eq!(entry["account_id"], ACCOUNT_ID);
    }

    #[test]
    fn a_stopped_browser_login_ends_and_refuses_what_arrives_after() {
        let store = store("browser-stop");
        let routes = Routes::default();
        let mut after = None;
        let stopped = browser_login(&routes, &store, |url, callback, stop| {
            after = Some((code(url, "code-1"), callback.clone()));
            stop.cancel();
        });
        assert!(matches!(stopped, Err(Error::Cancelled)));
        let (target, callback) = after.unwrap();
        let (status, page) = callback.get(&target).unwrap();
        assert_eq!(status, 409);
        assert!(page.contains("ended before this callback"), "{page}");
    }

    #[test]
    fn a_silent_connection_does_not_delay_the_callback() {
        let store = store("browser-silent");
        let routes = Routes::default();
        let _requests = routes.route(ISSUER, issuer);
        let mut silent = None;
        let logged_in = browser_login(&routes, &store, |url, callback, _| {
            silent = callback.silent();
            assert_eq!(callback.get(&code(url, "code-1")).unwrap().0, 200);
            assert!(silent.as_ref().unwrap().unanswered(), "not held behind the silent one");
        });
        logged_in.unwrap();
    }

    #[test]
    fn a_device_login_polls_until_the_user_finishes() {
        let store = store("device");
        let routes = Routes::default();
        let polls = AtomicUsize::new(0);
        let requests = routes.route(ISSUER, move |path, _| match path {
            "/api/accounts/deviceauth/usercode" => {
                (200, json!({"device_auth_id": "device-1", "usercode": "ABCD-1234", "interval": "0"}).to_string())
            }
            "/api/accounts/deviceauth/token" => match polls.fetch_add(1, Ordering::SeqCst) {
                0 => (403, String::new()),
                1 => (404, String::new()),
                _ => (
                    200,
                    json!({
                        "authorization_code": "code-9",
                        "code_verifier": "verifier-9",
                        "code_challenge": "challenge-9",
                    })
                    .to_string(),
                ),
            },
            "/oauth/token" => (200, issued("access-2", "refresh-2")),
            _ => (404, String::new()),
        });
        let notices = Mutex::new(Vec::new());
        let notify = |text: String| notices.lock().unwrap().push(text);
        let source = Source::default();
        oauth(&routes, &store, &source).device_login(&Stop::cancellable(), &notify).unwrap();
        assert_eq!(*notices.lock().unwrap(), ["Open https://auth.openai.com/codex/device and enter code ABCD-1234"]);
        let sent = received(&requests);
        let paths: Vec<&str> = sent.iter().map(|request| request.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/api/accounts/deviceauth/usercode",
                "/api/accounts/deviceauth/token",
                "/api/accounts/deviceauth/token",
                "/api/accounts/deviceauth/token",
                "/oauth/token",
            ]
        );
        let body = |index: usize| serde_json::from_str::<Value>(&sent[index].body).unwrap();
        assert_eq!(body(0), json!({"client_id": "app_EMoamEEZ73f0CkXaXp7hrann"}));
        assert_eq!(body(1), json!({"device_auth_id": "device-1", "user_code": "ABCD-1234"}));
        assert_eq!(
            fields(&sent[4].body),
            pairs(&[
                ("grant_type", "authorization_code"),
                ("code", "code-9"),
                ("redirect_uri", "https://auth.openai.com/deviceauth/callback"),
                ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
                ("code_verifier", "verifier-9"),
            ])
        );
        let entry = store.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
        assert_eq!(entry["access_token"], "access-2");
    }

    #[test]
    fn a_login_is_refreshed_only_once_it_is_due() {
        let store = store("refresh");
        let routes = Routes::default();
        let requests = routes.route(ISSUER, issuer);
        let source = Source::stepping(crate::chat::Timestamp::now(), Duration::from_secs(1));
        let login = oauth(&routes, &store, &source);
        stage(&store, "access-1", 3600);
        assert_eq!(login.tokens(false).unwrap().unwrap().access_token, "access-1");
        assert!(received(&requests).is_empty(), "not yet due");
        stage(&store, "access-1", 60);
        let tokens = login.tokens(false).unwrap().unwrap();
        assert_eq!(tokens.access_token, "access-2");
        assert_eq!(tokens.refresh_token, "refresh-2");
        assert_eq!(tokens.account_id, ACCOUNT_ID);
        let sent = received(&requests);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            fields(&sent[0].body),
            pairs(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", "refresh-1"),
                ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
            ])
        );
        let entry = store.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
        assert_eq!(entry["access_token"], "access-2");
        login.tokens(false).unwrap();
        assert!(received(&requests).is_empty(), "refreshed for an hour");
        store.add_account(codex::KEY, "Empty").unwrap();
        let empty = Oauth { account: "Empty", ..login };
        assert!(empty.tokens(false).unwrap().is_none(), "no login, no tokens");
    }

    #[test]
    fn a_refresh_superseded_by_a_newer_login_answers_the_newer() {
        let store = store("superseded");
        let routes = Routes::default();
        let gate = Gate::default();
        let (arrivals, _requests) = held_issuer(&routes, &gate);
        stage(&store, "access-1", 60);
        let source = Source::default();
        let tokens = thread::scope(|scope| {
            let refresh = scope.spawn(|| oauth(&routes, &store, &source).tokens(false));
            arrivals.recv_timeout(Duration::from_secs(10)).unwrap();
            stage(&store, "access-newer", 3600);
            gate.open();
            refresh.join().unwrap()
        });
        assert_eq!(tokens.unwrap().unwrap().access_token, "access-newer");
        let entry = store.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
        assert_eq!(entry["access_token"], "access-newer");
    }

    #[test]
    fn a_logout_logs_out_even_when_the_revoke_fails() {
        let store = store("logout");
        let routes = Routes::default();
        let requests = routes.route(ISSUER, issuer);
        let source = Source::default();
        let login = oauth(&routes, &store, &source);
        stage(&store, "access-1", 3600);
        login.logout().unwrap();
        let sent = received(&requests);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].path, "/oauth/revoke");
        assert_eq!(
            fields(&sent[0].body),
            pairs(&[("token", "refresh-1"), ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann")])
        );
        let logged_out = Some(json!({"type": "none"}));
        assert_eq!(store.credential(codex::KEY, ACCOUNT).unwrap(), logged_out);
        let _refusing = routes.route(ISSUER, |_, _| (503, String::new()));
        stage(&store, "access-1", 3600);
        let failed = login.logout().unwrap_err().to_string();
        assert!(failed.contains("HTTP 503"), "{failed}");
        assert!(failed.contains("logged out regardless"), "{failed}");
        assert_eq!(store.credential(codex::KEY, ACCOUNT).unwrap(), logged_out);
    }
}
