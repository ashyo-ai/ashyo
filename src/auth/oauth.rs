use std::io;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::provider::ProviderKey;
use crate::transport::{self, ContentType};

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
    fn post(&self, url: &str, body: (ContentType, &str), timeout: Duration) -> transport::Result<(u16, String)>;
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

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst)
}

fn form(pairs: &[(&str, &str)]) -> String {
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
}

struct DeviceCode {
    device_auth_id: String,
    user_code: String,
    interval: Duration,
}

impl Oauth<'_> {
    fn post(
        &self,
        call: &str,
        url: &str,
        body: (ContentType, &str),
        timeout: Duration,
        stop: Option<&AtomicBool>,
    ) -> Result<(u16, String)> {
        self.http.post(url, body, timeout).map_err(|error| {
            if stop.is_some_and(stopped) {
                Error::Cancelled
            } else {
                Error::Oauth(format!("{call} failed at {url}: {error}"))
            }
        })
    }

    fn decode(&self, call: &str, body: &str, previous: Option<&Tokens>) -> Result<Tokens> {
        decode_tokens(body, previous, Timestamp::now(), self.client.account_claim)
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
        let soon = Timestamp::now().checked_add(window).unwrap_or(Timestamp::MAX);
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
        let refreshed = (self.post(call, url, (ContentType::Form, &body), self.client.refresh_timeout, None)).and_then(
            |(status, body)| match is_success(status) {
                true => self.decode(call, &body, Some(old)),
                false => Err(failure(call, url, status)),
            },
        );
        match refreshed {
            Err(error) if old.account_id.is_empty() => Err(Error::Oauth(format!(
                "The login carries no account id, and refreshing it produced none; log in \
                 again. {error}"
            ))),
            result => result,
        }
    }

    fn exchange(&self, code: &str, verifier: &str, redirect: &str, stop: &AtomicBool) -> Result<Tokens> {
        let call = "The authorization code exchange";
        let url = &self.issuer.token;
        let body = form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", self.client.client_id),
            ("code_verifier", verifier),
        ]);
        let body = (ContentType::Form, body.as_str());
        let (status, answer) = self.post(call, url, body, self.client.request_timeout, Some(stop))?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        self.decode(call, &answer, None)
    }

    fn complete(&self, code: &str, verifier: &str, redirect: &str, stop: &AtomicBool) -> Result<()> {
        if stopped(stop) {
            return Err(Error::Cancelled);
        }
        let tokens = self.exchange(code, verifier, redirect, stop)?;
        if stopped(stop) {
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
        stop: &AtomicBool,
        notify: &dyn Fn(String),
        open: &dyn Fn(&str) -> io::Result<()>,
    ) -> Result<()> {
        let callback = Callback::bind(self.client.callback_ports)?;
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

    fn request_device_code(&self, stop: &AtomicBool) -> Result<DeviceCode> {
        let call = "The device code request";
        let url = &self.issuer.device_user_code;
        let body = json!({"client_id": self.client.client_id}).to_string();
        let body = (ContentType::Json, body.as_str());
        let (status, answer) = self.post(call, url, body, self.client.request_timeout, Some(stop))?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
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

    fn poll_device(&self, device: &DeviceCode, stop: &AtomicBool) -> Result<Option<(String, String)>> {
        let call = "The device login";
        let url = &self.issuer.device_token;
        let body = json!({
            "device_auth_id": device.device_auth_id,
            "user_code": device.user_code,
        })
        .to_string();
        let answered = self.http.post(url, (ContentType::Json, &body), self.client.request_timeout);
        let (status, answer) = match answered {
            Ok(answer) => answer,
            Err(_) if stopped(stop) => return Err(Error::Cancelled),
            Err(transport::Error::Timeout { .. } | transport::Error::Stalled) => return Ok(None),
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

    fn wait(&self, interval: Duration, deadline: Instant, stop: &AtomicBool) -> Result<()> {
        let until = Instant::now() + interval;
        loop {
            if stopped(stop) {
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

    pub fn device_login(&self, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<()> {
        let device = self.request_device_code(stop)?;
        notify(format!("Open {} and enter code {}", self.client.device_verification_url, device.user_code));
        let deadline = Instant::now() + self.client.device_deadline;
        loop {
            if stopped(stop) {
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
        let body = (ContentType::Form, body.as_str());
        let (status, _) = self.post(call, url, body, self.client.revoke_timeout, None)?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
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
    use super::*;

    const CLAIM: (&str, &str) = ("https://example.test/auth", "account");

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
}
