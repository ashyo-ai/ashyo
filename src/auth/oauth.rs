//! OAuth login and tokens, pinned to a vendor CLI's own login: the browser and device grants, the code
//! exchange, the refresh one at a time with conditional writes, and the revoke. Every value an issuer
//! needs is its client's [`OauthClient`], so this names no provider.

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

/// The path the browser flow's redirect names on the loopback callback.
pub(super) const CALLBACK_PATH: &str = "/auth/callback";

/// How often a wait looks at its request's stop flag.
pub(super) const WAIT_INTERVAL: Duration = Duration::from_millis(100);

/// One year, the longest `expires_in` taken.
const EXPIRES_IN_LIMIT: i64 = 365 * 24 * 60 * 60;

/// What a form value keeps unescaped: the unreserved characters.
const FORM: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Everything one provider's issuer needs of a login, as its client registered it.
#[derive(Debug, Clone, Copy)]
pub struct OauthClient {
    pub client_id: &'static str,
    pub scope: &'static str,
    /// Sent on the authorize URL after the standard parameters.
    pub authorize_parameters: &'static [(&'static str, &'static str)],
    /// Tried in order for the browser flow's loopback callback; 0 binds any free port.
    pub callback_ports: &'static [u16],
    /// Where the device flow's notice sends the user.
    pub device_verification_url: &'static str,
    /// The redirect the device flow's code exchange names.
    pub device_redirect: &'static str,
    /// The id token's claim holding the account id: the object's key, then the field's.
    pub account_claim: (&'static str, &'static str),
    /// How long before its expiry a token is refreshed.
    pub refresh_window: Duration,
    /// Bounds each login call.
    pub request_timeout: Duration,
    pub refresh_timeout: Duration,
    pub revoke_timeout: Duration,
    /// How long the device flow polls before giving up.
    pub device_deadline: Duration,
    /// The shortest wait between device polls, whatever the issuer asks.
    pub device_poll_floor: Duration,
}

/// The issuer's endpoints, as the provider's descriptor resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub device_user_code: String,
    pub device_token: String,
}

/// How a login proves the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// PKCE through the system browser and a loopback callback.
    Browser,
    /// A code the user enters on the issuer's page, for a machine without a browser.
    Device,
}

/// The calls the engine makes: every status is an answer with its body, never logged.
pub trait Http {
    fn post(
        &self,
        url: &str,
        body: (ContentType, &str),
        timeout: Duration,
    ) -> transport::Result<(u16, String)>;
}

/// A login's tokens, as an account's entry holds them.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    /// The issuer's account id, from the id token; not the account's name.
    pub account_id: String,
    pub expires_at: Timestamp,
}

impl Tokens {
    /// As `auth.json` keeps it, the expiry in RFC 3339.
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

    /// None unless `entry` is a login with an access token; an expiry that does not parse has
    /// passed.
    pub fn from_entry(entry: &Value) -> Option<Tokens> {
        if entry["type"] != OAUTH {
            return None;
        }
        let text = |key: &str| entry[key].as_str().unwrap_or_default().to_owned();
        let access_token = text("access_token");
        if access_token.is_empty() {
            return None;
        }
        let expires_at = (entry["expires_at"].as_str())
            .and_then(|text| text.parse().ok())
            .unwrap_or(Timestamp::UNIX_EPOCH);
        Some(Tokens {
            access_token,
            refresh_token: text("refresh_token"),
            id_token: text("id_token"),
            account_id: text("account_id"),
            expires_at,
        })
    }
}

/// Opens `url` in the desktop's browser through `xdg-open`, never waited on; a failure to start
/// it is the caller's to report.
pub fn open_browser(url: &str) -> io::Result<()> {
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::Builder::new()
        .name("ashyo-browser".to_owned())
        .spawn(move || child.wait())?;
    Ok(())
}

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst)
}

/// `pairs` as a form body or a query string, in order.
fn form(pairs: &[(&str, &str)]) -> String {
    (pairs.iter())
        .map(|(key, value)| {
            let key = utf8_percent_encode(key, FORM);
            format!("{key}={}", utf8_percent_encode(value, FORM))
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `size` random bytes, base64url without padding.
fn random_token(size: usize) -> Result<String> {
    let mut bytes = vec![0; size];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Oauth("The system could not supply random bytes.".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The PKCE S256 challenge of `verifier`.
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()))
}

fn failure(call: &str, url: &str, status: u16) -> Error {
    Error::Oauth(format!("{call} failed at {url}: HTTP {status}."))
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// The account id `claim` of the id token's payload; why not, when it has none.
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
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|error| format!("the id token's payload is not base64url: {error}"))?;
    let claims: Value = serde_json::from_slice(&payload)
        .map_err(|error| format!("the id token's payload is not JSON: {error}"))?;
    (claims[object][field].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("the id token carries no {object:?} {field} claim"))
}

/// The refresh and id tokens fall back to `previous`'s, and so does
/// the account id when the id token carries none.
fn decode_tokens(
    body: &str,
    previous: Option<&Tokens>,
    now: Timestamp,
    claim: (&str, &str),
) -> Result<Tokens, String> {
    let payload: Value = serde_json::from_str(body)
        .map_err(|error| format!("the token response is not JSON: {error}"))?;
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
        return Err(format!(
            "the token response's expires_in of {expires_in} seconds exceeds a year"
        ));
    }
    let expires_at = now
        .checked_add(SignedDuration::from_secs(expires_in))
        .map_err(|error| format!("the token's expiry is out of range: {error}"))?;
    let account_id = match account_id(&id_token, claim) {
        Ok(id) => id,
        Err(_) if previous.is_some_and(|p| !p.account_id.is_empty()) => {
            previous.expect("checked").account_id.clone()
        }
        Err(reason) => {
            return Err(format!(
                "the token response carries no account id: {reason}"
            ));
        }
    };
    Ok(Tokens {
        access_token,
        refresh_token,
        id_token,
        account_id,
        expires_at,
    })
}

/// A login of one account of one provider, at its issuer.
pub struct Oauth<'a> {
    pub client: &'a OauthClient,
    pub issuer: Issuer,
    pub http: &'a dyn Http,
    pub store: &'a Store,
    pub provider: ProviderKey,
    pub account: &'a str,
}

/// What the device flow's first call hands out.
struct DeviceCode {
    device_auth_id: String,
    user_code: String,
    interval: Duration,
}

impl Oauth<'_> {
    /// Posts `body` to `url`; a failure to get an answer names `call`, or is a cancel once `stop`
    /// is set.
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

    /// The entry's tokens and generation; none when the account holds no login.
    fn stored(&self) -> Result<Option<(Tokens, u64)>> {
        let (entry, generation) =
            (self.store).credential_generation(self.provider, self.account)?;
        let entry = entry.ok_or_else(|| Error::UnknownAccount {
            provider: self.provider,
            account: self.account.to_owned(),
        })?;
        Ok(Tokens::from_entry(&entry).map(|tokens| (tokens, generation)))
    }

    /// A token without an account id is refreshed too: the account id is what the backend
    /// refuses every request without.
    fn needs_refresh(&self, tokens: &Tokens, force: bool) -> bool {
        let window = SignedDuration::try_from(self.client.refresh_window).unwrap_or_default();
        let soon = Timestamp::now()
            .checked_add(window)
            .unwrap_or(Timestamp::MAX);
        force || tokens.account_id.is_empty() || tokens.expires_at <= soon
    }

    /// The account's tokens, refreshed first when forced, within the refresh window of expiry, or
    /// lacking an account id; none when it holds no login. One refresh runs at a time, its write
    /// conditional on the entry it read; a refresh finding its entry superseded answers the newer.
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

    /// The write that won is newer and what the user asked for, so it is answered: refreshed once
    /// more if it is due itself, never twice.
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
        info!(
            "Refreshed the login of {:?} account {:?}",
            self.provider.label(),
            self.account
        );
        Ok(refreshed)
    }

    /// A refresh that existed only to prove an account id reports the login to redo.
    fn refresh(&self, old: &Tokens) -> Result<Tokens> {
        let call = "Refreshing the token";
        let url = &self.issuer.token;
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &old.refresh_token),
            ("client_id", self.client.client_id),
        ]);
        let refreshed = (self.post(
            call,
            url,
            (ContentType::Form, &body),
            self.client.refresh_timeout,
            None,
        ))
        .and_then(|(status, body)| match is_success(status) {
            true => self.decode(call, &body, Some(old)),
            false => Err(failure(call, url, status)),
        });
        match refreshed {
            Err(error) if old.account_id.is_empty() => Err(Error::Oauth(format!(
                "The login carries no account id, and refreshing it produced none; log in \
                 again. {error}"
            ))),
            result => result,
        }
    }

    /// Exchanges an authorization `code` and its PKCE `verifier` for tokens.
    fn exchange(
        &self,
        code: &str,
        verifier: &str,
        redirect: &str,
        stop: &AtomicBool,
    ) -> Result<Tokens> {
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
        let (status, answer) =
            self.post(call, url, body, self.client.request_timeout, Some(stop))?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        self.decode(call, &answer, None)
    }

    /// Saves the tokens a code bought, unless the login was cancelled on either side of it.
    fn complete(
        &self,
        code: &str,
        verifier: &str,
        redirect: &str,
        stop: &AtomicBool,
    ) -> Result<()> {
        if stopped(stop) {
            return Err(Error::Cancelled);
        }
        let tokens = self.exchange(code, verifier, redirect, stop)?;
        if stopped(stop) {
            return Err(Error::Cancelled);
        }
        (self.store).set_credential(self.provider, self.account, tokens.entry(), None)?;
        info!(
            "Logged {:?} account {:?} in",
            self.provider.label(),
            self.account
        );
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

    /// The PKCE authorization-code grant: `open` shows the authorize URL, a notice naming it when
    /// that fails; the loopback callback's first arrival bearing the state claims the login.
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
        callback.serve(stop, &state, |code| {
            self.complete(code, &verifier, &redirect, stop)
        })
    }

    fn request_device_code(&self, stop: &AtomicBool) -> Result<DeviceCode> {
        let call = "The device code request";
        let url = &self.issuer.device_user_code;
        let body = json!({"client_id": self.client.client_id}).to_string();
        let body = (ContentType::Json, body.as_str());
        let (status, answer) =
            self.post(call, url, body, self.client.request_timeout, Some(stop))?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        let malformed = |reason: &str| Error::Oauth(format!("{call} failed at {url}: {reason}."));
        let payload: Value = serde_json::from_str(&answer)
            .map_err(|error| malformed(&format!("the answer is not JSON: {error}")))?;
        let text = |key: &str| (payload[key].as_str()).filter(|text| !text.is_empty());
        let (Some(device_auth_id), Some(user_code)) = (
            text("device_auth_id"),
            text("user_code").or_else(|| text("usercode")),
        ) else {
            return Err(malformed(
                "the answer omitted the device id or the user code",
            ));
        };
        let seconds = match &payload["interval"] {
            Value::Null => 0,
            Value::String(text) => (text.trim().parse::<u64>())
                .map_err(|error| malformed(&format!("the interval is not a number: {error}")))?,
            value => value
                .as_u64()
                .ok_or_else(|| malformed("the interval is not a number"))?,
        };
        Ok(DeviceCode {
            device_auth_id: device_auth_id.to_owned(),
            user_code: user_code.to_owned(),
            interval: Duration::from_secs(seconds).max(self.client.device_poll_floor),
        })
    }

    /// The issued code and verifier, or none while the user has not finished: a 403 or 404, or a
    /// poll that timed out.
    fn poll_device(
        &self,
        device: &DeviceCode,
        stop: &AtomicBool,
    ) -> Result<Option<(String, String)>> {
        let call = "The device login";
        let url = &self.issuer.device_token;
        let body = json!({
            "device_auth_id": device.device_auth_id,
            "user_code": device.user_code,
        })
        .to_string();
        let answered = self
            .http
            .post(url, (ContentType::Json, &body), self.client.request_timeout);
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
        match (
            text("authorization_code"),
            text("code_verifier"),
            text("code_challenge"),
        ) {
            (Some(code), Some(verifier), Some(_)) => {
                Ok(Some((code.to_owned(), verifier.to_owned())))
            }
            _ => Err(Error::Oauth(format!(
                "{call} failed at {url}: the answer omitted the PKCE fields."
            ))),
        }
    }

    /// Waits `interval` a slice at a time, refused once stopped or past `deadline`.
    fn wait(&self, interval: Duration, deadline: Instant, stop: &AtomicBool) -> Result<()> {
        let until = Instant::now() + interval;
        loop {
            if stopped(stop) {
                return Err(Error::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                let minutes = self.client.device_deadline.as_secs() / 60;
                return Err(Error::Oauth(format!(
                    "The device login timed out after {minutes} minutes."
                )));
            }
            if now >= until {
                return Ok(());
            }
            thread::sleep(WAIT_INTERVAL.min(until - now));
        }
    }

    /// The device grant: a notice names the verification URL and the code, then the issuer is
    /// polled each interval until the user finishes, the deadline passes, or the login stops.
    pub fn device_login(&self, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<()> {
        let device = self.request_device_code(stop)?;
        notify(format!(
            "Open {} and enter code {}",
            self.client.device_verification_url, device.user_code
        ));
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

    /// Revokes the entry's refresh token at the issuer; an entry holding no login has none.
    pub fn revoke(&self, entry: &Value) -> Result<()> {
        let Some(tokens) = Tokens::from_entry(entry) else {
            return Ok(());
        };
        let call = "Revoking the token";
        let url = &self.issuer.revoke;
        let body = form(&[
            ("token", &tokens.refresh_token),
            ("client_id", self.client.client_id),
        ]);
        let body = (ContentType::Form, body.as_str());
        let (status, _) = self.post(call, url, body, self.client.revoke_timeout, None)?;
        if !is_success(status) {
            return Err(failure(call, url, status));
        }
        Ok(())
    }

    /// Revokes the login and leaves the account logged out, whatever the revoke did; a failed
    /// revoke is reported after. The removal is conditional on the entry still being the one read.
    pub fn logout(&self) -> Result<()> {
        let (entry, generation) =
            (self.store).credential_generation(self.provider, self.account)?;
        let entry = entry.ok_or_else(|| Error::UnknownAccount {
            provider: self.provider,
            account: self.account.to_owned(),
        })?;
        if Tokens::from_entry(&entry).is_none() {
            return Ok(());
        }
        let revoked = self.revoke(&entry);
        let removed = (self.store).remove_credential(self.provider, self.account, generation);
        if removed.is_ok() {
            info!(
                "Logged {:?} account {:?} out",
                self.provider.label(),
                self.account
            );
        }
        match (revoked, removed) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(Error::Oauth(format!(
                "{error} The account is logged out regardless."
            ))),
            (revoked, Err(Error::Superseded)) => {
                let revoked = revoked.err().map(|e| format!("{e} ")).unwrap_or_default();
                Err(Error::Oauth(format!(
                    "{revoked}The login changed while logging out, so it was left in place."
                )))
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
        let body = form(&[
            ("scope", "openid profile"),
            ("redirect_uri", "http://x/a?b=c"),
        ]);
        assert_eq!(
            body,
            "scope=openid%20profile&redirect_uri=http%3A%2F%2Fx%2Fa%3Fb%3Dc"
        );
    }

    #[test]
    fn the_challenge_is_the_verifiers_sha256_in_base64url() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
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
        let body =
            json!({"access_token": "a", "refresh_token": "r", "id_token": token, "expires_in": 60});
        let first = decode_tokens(&body.to_string(), None, now, CLAIM).unwrap();
        assert_eq!(first.account_id, "acct-1");
        assert_eq!(
            first.expires_at,
            now.checked_add(SignedDuration::from_secs(60)).unwrap()
        );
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
            assert!(
                decode_tokens(&bad.to_string(), None, now, CLAIM).is_err(),
                "{bad}"
            );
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
