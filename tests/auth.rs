use std::fs;
use std::net::TcpStream;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::auth::{self, Oauth, Store};
use ashyo::config::Provider;
use ashyo::provider::{codex, koboldcpp, openrouter};
use ashyo::runtime::{Error, Paths, Runtime};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};

#[path = "support/codex.rs"]
mod codex_support;
#[path = "support/http.rs"]
mod http;
#[path = "support/scratch.rs"]
mod scratch;

use codex_support::{
    ACCOUNT, ACCOUNT_ID, CLIENT, fetch, issued, login_entry, loopback_provider, point_codex,
    query as codex_query, stage_login,
};
use http::serve;

/// SHA-256, as `ring` computes it.
struct Sha256;

impl Sha256 {
    fn digest(bytes: &[u8]) -> Vec<u8> {
        digest(&SHA256, bytes).as_ref().to_vec()
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The credentials file holds `value`, owner-only, before the runtime is prepared.
fn seeded(name: &str, value: &Value) -> (Paths, Runtime) {
    let paths = scratch::paths(name);
    let file = &paths.credentials_file;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}

fn refused(runtime: &Runtime) -> auth::Error {
    match runtime.accounts(openrouter::KEY) {
        Err(Error::Auth(error)) => error,
        other => panic!("not refused: {other:?}"),
    }
}

fn key(key: &str) -> Value {
    json!({"type": "api_key", "api_key": key})
}

#[test]
fn the_file_lives_in_the_data_directory_beside_the_chats() {
    let root = scratch::dir("path");
    let data = root.join("data");
    // SAFETY: the only test of this binary reading or writing the environment.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    }
    let paths = Paths::from_env().unwrap();
    assert_eq!(paths.credentials_file, data.join("ashyo").join("auth.json"));
    assert_eq!(
        paths.credentials_file.parent(),
        paths.chats_dir.parent(),
        "beside the chats"
    );
    let paths = scratch::paths("path-scratch");
    assert_eq!(
        paths.credentials_file,
        paths.chats_dir.parent().unwrap().join("auth.json"),
        "a test runtime's under its scratch root"
    );
    assert_eq!(
        Paths::credentials_file(&paths.chats_dir),
        paths.credentials_file
    );
}

#[test]
fn the_file_is_owner_only_in_an_owner_only_directory() {
    let (paths, runtime) = scratch::prepared("modes");
    let file = &paths.credentials_file;
    let dir = file.parent().unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!file.exists());
    runtime.add_account(openrouter::KEY, "Personal").unwrap();
    assert_eq!(mode(file), 0o600);
    assert_eq!(mode(dir), 0o700, "an existing directory chmodded");
    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        !left
            .iter()
            .any(|name| name.to_string_lossy().ends_with(".tmp")),
        "no temporary left: {left:?}"
    );
    let fresh = Store::new(scratch::dir("modes-fresh").join("a").join("auth.json"));
    fresh.write(&auth::Sidecar::default()).unwrap();
    assert_eq!(mode(fresh.path()), 0o600);
    assert_eq!(
        mode(fresh.path().parent().unwrap()),
        0o700,
        "a new directory"
    );
}

#[test]
fn a_symlink_at_the_old_temporary_name_is_neither_followed_nor_in_the_way() {
    let (paths, runtime) = scratch::prepared("temporary-symlink");
    let file = &paths.credentials_file;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let target = file.with_file_name("planted.json");
    fs::write(&target, "planted").unwrap();
    let planted = file.with_extension("tmp");
    symlink(&target, &planted).unwrap();
    runtime
        .set_credential(openrouter::KEY, "Personal", key("sk"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "planted",
        "not followed"
    );
    assert!(
        fs::symlink_metadata(&planted)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let metadata = fs::symlink_metadata(file).unwrap();
    assert!(
        metadata.file_type().is_file(),
        "no symlink renamed into place"
    );
    assert_eq!(mode(file), 0o600);
    assert_eq!(read(file)["accounts"]["openrouter"]["Personal"], key("sk"));
}

#[test]
fn an_absent_file_holds_no_account() {
    let (paths, runtime) = scratch::prepared("absent");
    assert_eq!(
        runtime.accounts(openrouter::KEY).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        runtime.credential(openrouter::KEY, "Personal").unwrap(),
        None
    );
    let store = Store::new(paths.credentials_file.clone());
    assert_eq!(store.load().unwrap(), auth::Sidecar::default());
    assert!(!paths.credentials_file.exists(), "reading writes nothing");
}

#[test]
fn a_symlink_a_directory_or_a_readable_file_is_refused() {
    let (paths, runtime) = scratch::prepared("refusals");
    let file = &paths.credentials_file;
    let target: PathBuf = file.with_file_name("elsewhere.json");
    fs::write(&target, json!({"version": 1}).to_string()).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, file).unwrap();
    assert!(matches!(refused(&runtime), auth::Error::NotRegular { .. }));
    fs::remove_file(file).unwrap();
    fs::create_dir(file).unwrap();
    assert!(matches!(refused(&runtime), auth::Error::NotRegular { .. }));
    fs::remove_dir(file).unwrap();
    fs::write(file, json!({"version": 1}).to_string()).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    let error = refused(&runtime);
    assert!(
        matches!(error, auth::Error::Permissions { mode: 0o644, .. }),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .ends_with("permissions 0644 expose credentials; require 0600")
    );
    assert!(
        runtime.add_account(openrouter::KEY, "Personal").is_err(),
        "nothing written over it"
    );
    assert_eq!(mode(file), 0o644);
}

#[test]
fn a_body_that_is_not_the_envelope_is_refused() {
    let cases = [
        (json!({"version": 2, "accounts": {}}), "version"),
        (json!({"accounts": {}}), "version"),
        (json!([]), "the top level"),
        (json!({"version": 1, "accounts": []}), "accounts"),
        (
            json!({"version": 1, "accounts": {"openrouter": "sk"}}),
            "accounts.openrouter",
        ),
        (
            json!({"version": 1, "accounts": {"openrouter": {"Personal": "sk"}}}),
            "accounts.openrouter.Personal",
        ),
        (
            json!({"version": 1, "accounts": {"openrouter": {"Personal": {"api_key": "sk"}}}}),
            "accounts.openrouter.Personal",
        ),
    ];
    for (index, (value, at)) in cases.into_iter().enumerate() {
        let (_, runtime) = seeded(&format!("envelope-{index}"), &value);
        match refused(&runtime) {
            auth::Error::Version { .. } => assert_eq!(at, "version"),
            auth::Error::Envelope { at: found, .. } => assert_eq!(found, at),
            error => panic!("{error}"),
        }
    }
}

#[test]
fn what_the_store_does_not_interpret_is_written_back_unchanged() {
    let go = json!({"openrouter": {"type": "api_key", "apiKey": "go-key"}});
    let gone = json!({"Old": {"type": "api_key", "api_key": "old-key", "note": 1}});
    let value = json!({"version": 1, "providers": go, "accounts": {"retired": gone}, "extra": [1]});
    let (paths, runtime) = seeded("unknown", &value);
    runtime
        .set_credential(openrouter::KEY, "Personal", key("sk"))
        .unwrap();
    let written = read(&paths.credentials_file);
    assert_eq!(written["providers"], go);
    assert_eq!(written["extra"], json!([1]));
    assert_eq!(written["accounts"]["retired"], gone);
    assert_eq!(written["accounts"]["openrouter"]["Personal"], key("sk"));
    let go_only = json!({"version": 1, "providers": go});
    let (paths, runtime) = seeded("unknown-go-only", &go_only);
    assert_eq!(
        runtime.accounts(openrouter::KEY).unwrap(),
        Vec::<String>::new()
    );
    runtime.add_account(koboldcpp::KEY, "Home").unwrap();
    let written = read(&paths.credentials_file);
    assert_eq!(written["providers"], go);
    assert_eq!(
        written["accounts"],
        json!({"koboldcpp": {"Home": {"type": "none"}}})
    );
}

#[test]
fn a_write_from_a_stale_generation_is_refused() {
    let (paths, runtime) = scratch::prepared("generations");
    let provider = openrouter::KEY;
    let read_at = runtime.credential_generation(provider, "Personal");
    runtime
        .replace_credential(provider, "Personal", key("one"), read_at)
        .unwrap();
    let stale = runtime.replace_credential(provider, "Personal", key("two"), read_at);
    assert!(
        matches!(stale, Err(Error::CredentialSuperseded)),
        "{stale:?}"
    );
    let stale = runtime.remove_credential(provider, "Personal", read_at);
    assert!(matches!(stale, Err(Error::CredentialSuperseded)));
    assert_eq!(
        runtime.api_key(provider, "Personal").unwrap().as_deref(),
        Some("one")
    );
    let current = runtime.credential_generation(provider, "Personal");
    assert_ne!(current, read_at);
    runtime
        .remove_credential(provider, "Personal", current)
        .unwrap();
    assert_eq!(
        read(&paths.credentials_file)["accounts"]["openrouter"]["Personal"],
        json!({"type": "none"}),
        "the account stays, holding nothing"
    );
    assert_eq!(runtime.api_key(provider, "Personal").unwrap(), None);
}

#[test]
fn accounts_are_added_renamed_and_removed_under_the_preset_name_rules() {
    let (paths, runtime) = scratch::prepared("names");
    let provider = openrouter::KEY;
    assert_eq!(
        runtime.add_account(provider, "  My \t Work  ").unwrap(),
        "My Work"
    );
    assert_eq!(
        runtime.add_account(koboldcpp::KEY, "My Work").unwrap(),
        "My Work"
    );
    let taken = runtime.add_account(provider, "My  Work").unwrap_err();
    assert!(
        matches!(taken, Error::Auth(auth::Error::NameTaken { .. })),
        "{taken}"
    );
    let blank = runtime.add_account(provider, " \t ").unwrap_err();
    assert!(matches!(blank, Error::Auth(auth::Error::NameRequired)));
    runtime
        .set_credential(provider, "Personal", key("sk"))
        .unwrap();
    assert_eq!(runtime.accounts(provider).unwrap(), ["My Work", "Personal"]);
    assert_eq!(
        runtime.credential(provider, "My Work").unwrap(),
        Some(json!({"type": "none"}))
    );
    assert_eq!(runtime.api_key(provider, "My Work").unwrap(), None);
    assert_eq!(
        runtime.api_key(provider, "Personal").unwrap().as_deref(),
        Some("sk")
    );
    let unknown = runtime.api_key(provider, "Nobody").unwrap_err();
    assert_eq!(
        unknown.to_string(),
        "OpenRouter has no account named \"Nobody\"."
    );

    let taken = runtime
        .rename_account(provider, "My Work", "Personal")
        .unwrap_err();
    assert!(matches!(taken, Error::Auth(auth::Error::NameTaken { .. })));
    let missing = runtime
        .rename_account(provider, "Nobody", "Somebody")
        .unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }), "{missing}");
    assert_eq!(
        runtime
            .rename_account(provider, "Personal", " Home ")
            .unwrap(),
        "Home"
    );
    assert_eq!(
        runtime.api_key(provider, "Home").unwrap().as_deref(),
        Some("sk")
    );
    assert_eq!(runtime.accounts(provider).unwrap(), ["Home", "My Work"]);

    runtime.remove_account(provider, "Home").unwrap();
    let missing = runtime.remove_account(provider, "Home").unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }));
    assert_eq!(
        read(&paths.credentials_file)["accounts"],
        json!({"openrouter": {"My Work": {"type": "none"}}, "koboldcpp": {"My Work": {"type": "none"}}})
    );
}

/// Every file under `dir`, recursively.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[test]
fn no_source_file_but_the_path_log_and_clipboard_readers_reads_the_environment() {
    const ALLOWED: [&str; 4] = [
        "config/mod.rs",
        "chat/mod.rs",
        "logging.rs",
        "tui/clipboard.rs",
    ];
    const READS: [&str; 4] = ["env::var", "var_os", "std::env::", "use std::env"];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut reading = Vec::new();
    for path in files(&src) {
        let relative = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let text = fs::read_to_string(&path).unwrap();
        if READS.iter().any(|read| text.contains(read)) {
            reading.push(relative);
        }
    }
    reading.sort();
    let mut allowed = ALLOWED.map(str::to_owned).to_vec();
    allowed.sort();
    assert_eq!(reading, allowed);
}

// OAuth logins, against a loopback issuer.

/// Codex's login of [`ACCOUNT`] on the runtime, its issuer on the loopback `issuer`, by the test
/// client.
fn login<'a>(runtime: &'a Runtime, provider: &Provider) -> Oauth<'a> {
    Oauth {
        client: &CLIENT,
        ..codex::oauth(runtime, provider, ACCOUNT)
    }
}

/// Each request's path and body, as they have arrived.
fn arrived(requests: &Receiver<(String, String)>) -> Vec<(String, String)> {
    requests.try_iter().collect()
}

/// The form `body` as its pairs, decoded.
fn form(body: &str) -> Vec<(String, String)> {
    (body.split('&'))
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap();
            let value = percent_encoding::percent_decode_str(value).decode_utf8_lossy();
            (key.to_owned(), value.into_owned())
        })
        .collect()
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    (pairs.iter())
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// A token endpoint issuing `access-2` and `refresh-2`; 404 elsewhere.
fn token_issuer() -> (u16, Receiver<(String, String)>) {
    serve(|path, _| match path {
        "/oauth/token" => (200, issued("access-2", "refresh-2")),
        "/oauth/revoke" => (200, "{}".to_owned()),
        _ => (404, String::new()),
    })
}

/// The browser login of `runtime` running on its own thread through `run`, handed the URL the
/// browser was sent to.
fn browser_login(
    runtime: &Runtime,
    provider: &Provider,
    stop: &AtomicBool,
    run: impl FnOnce(&str),
) -> Result<(), auth::Error> {
    let (sender, urls) = mpsc::channel();
    thread::scope(|scope| {
        let login = scope.spawn(move || {
            let open = |url: &str| {
                sender.send(url.to_owned()).unwrap();
                Ok(())
            };
            login(runtime, provider).browser_login(stop, &|_| {}, &open)
        });
        let url = urls.recv_timeout(Duration::from_secs(10)).unwrap();
        run(&url);
        login.join().unwrap()
    })
}

/// Where the authorize URL `url` sends the browser back, with `query` after it.
fn callback(url: &str, query: &str) -> String {
    format!("{}?{query}", codex_query(url, "redirect_uri").unwrap())
}

#[test]
fn a_browser_login_exchanges_its_callbacks_code_and_saves_the_login() {
    let runtime = scratch::runtime("oauth-browser");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let (issuer, requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    let stop = AtomicBool::new(false);
    let mut authorize = String::new();
    let mut late = (0, String::new());
    let logged_in = browser_login(&runtime, &provider, &stop, |url| {
        authorize = url.to_owned();
        let state = codex_query(url, "state").unwrap();
        let (status, page) = fetch(&callback(url, &format!("code=code-1&state={state}")));
        assert_eq!(
            (status, page.trim()),
            (
                200,
                "Ashyo authentication complete. You may close this tab."
            )
        );
        late = fetch(&callback(url, &format!("code=code-2&state={state}")));
    });
    logged_in.unwrap();
    assert_eq!(late.0, 409, "a late arrival is refused");
    assert!(late.1.contains("already received"), "{}", late.1);
    let redirect = codex_query(&authorize, "redirect_uri").unwrap();
    assert!(redirect.starts_with("http://localhost:"));
    assert!(redirect.ends_with("/auth/callback"));
    let (base, _) = authorize.split_once('?').unwrap();
    assert_eq!(base, format!("http://127.0.0.1:{issuer}/oauth/authorize"));
    for (key, value) in [
        ("response_type", "code"),
        ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
        (
            "scope",
            "openid profile email offline_access api.connectors.read api.connectors.invoke",
        ),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "ashyo"),
    ] {
        assert_eq!(
            codex_query(&authorize, key).as_deref(),
            Some(value),
            "{key}"
        );
    }
    assert_eq!(codex_query(&authorize, "state").unwrap().len(), 43);
    let sent = arrived(&requests);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "/oauth/token");
    let exchange = form(&sent[0].1);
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
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(codex_query(&authorize, "code_challenge"), Some(challenge));
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
    assert_eq!(entry["access_token"], "access-2");
    assert_eq!(entry["account_id"], ACCOUNT_ID);
}

#[test]
fn a_callback_bearing_another_state_is_refused_and_a_cancel_ends_the_login() {
    let runtime = scratch::runtime("oauth-browser-cancel");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let (issuer, requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    let stop = AtomicBool::new(false);
    let cancelled = browser_login(&runtime, &provider, &stop, |url| {
        let state = codex_query(url, "state").unwrap();
        let (status, page) = fetch(&callback(url, "code=code-1&state=forged"));
        assert_eq!((status, page.trim()), (400, "OAuth state mismatch"));
        let cancel = callback(url, &format!("state={state}")).replace("/auth/callback", "/cancel");
        let (status, forged) = fetch(&cancel.replace(&state, "forged"));
        assert_eq!(status, 400, "{forged}");
        assert_eq!(fetch(&cancel).0, 200);
    });
    assert!(matches!(cancelled, Err(auth::Error::Cancelled)));
    assert!(arrived(&requests).is_empty(), "no code was exchanged");
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
    assert_eq!(entry, json!({"type": "none"}));
}

#[test]
fn a_stopped_browser_login_ends_and_refuses_what_arrives_after() {
    let runtime = scratch::runtime("oauth-browser-stop");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let (issuer, _requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    let stop = AtomicBool::new(false);
    let mut url = String::new();
    let stopped = browser_login(&runtime, &provider, &stop, |authorize| {
        url = authorize.to_owned();
        stop.store(true, Ordering::SeqCst);
    });
    assert!(matches!(stopped, Err(auth::Error::Cancelled)));
    let state = codex_query(&url, "state").unwrap();
    let (status, page) = fetch(&callback(&url, &format!("code=code-1&state={state}")));
    assert_eq!(status, 409);
    assert!(page.contains("ended before this callback"), "{page}");
}

#[test]
fn a_device_login_polls_until_the_user_finishes() {
    let runtime = scratch::runtime("oauth-device");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let polls = AtomicUsize::new(0);
    let (issuer, requests) = serve(move |path, _| match path {
        "/api/accounts/deviceauth/usercode" => (
            200,
            json!({"device_auth_id": "device-1", "usercode": "ABCD-1234", "interval": "0"})
                .to_string(),
        ),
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
    let provider = loopback_provider(&runtime, 1, issuer);
    let notices = Mutex::new(Vec::new());
    let notify = |text: String| notices.lock().unwrap().push(text);
    let stop = AtomicBool::new(false);
    login(&runtime, &provider)
        .device_login(&stop, &notify)
        .unwrap();
    assert_eq!(
        *notices.lock().unwrap(),
        ["Open https://auth.openai.com/codex/device and enter code ABCD-1234"]
    );
    let sent = arrived(&requests);
    let paths: Vec<&str> = sent.iter().map(|(path, _)| path.as_str()).collect();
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
    let body = |index: usize| serde_json::from_str::<Value>(&sent[index].1).unwrap();
    assert_eq!(
        body(0),
        json!({"client_id": "app_EMoamEEZ73f0CkXaXp7hrann"})
    );
    assert_eq!(
        body(1),
        json!({"device_auth_id": "device-1", "user_code": "ABCD-1234"})
    );
    assert_eq!(
        form(&sent[4].1),
        pairs(&[
            ("grant_type", "authorization_code"),
            ("code", "code-9"),
            (
                "redirect_uri",
                "https://auth.openai.com/deviceauth/callback"
            ),
            ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
            ("code_verifier", "verifier-9"),
        ])
    );
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
    assert_eq!(entry["access_token"], "access-2");
}

#[test]
fn a_login_is_refreshed_before_it_expires_and_not_before_it_is_due() {
    let runtime = scratch::runtime("oauth-refresh");
    let (issuer, requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    stage_login(&runtime, ACCOUNT, 3600);
    let tokens = login(&runtime, &provider).tokens(false).unwrap().unwrap();
    assert_eq!(tokens.access_token, "access-1");
    assert!(arrived(&requests).is_empty(), "not yet due");
    stage_login(&runtime, ACCOUNT, 60);
    let tokens = login(&runtime, &provider).tokens(false).unwrap().unwrap();
    assert_eq!(tokens.access_token, "access-2");
    assert_eq!(tokens.refresh_token, "refresh-2");
    assert_eq!(tokens.account_id, ACCOUNT_ID);
    let sent = arrived(&requests);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        form(&sent[0].1),
        pairs(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", "refresh-1"),
            ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
        ])
    );
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
    assert_eq!(entry["access_token"], "access-2");
    login(&runtime, &provider).tokens(false).unwrap();
    assert!(arrived(&requests).is_empty(), "refreshed for an hour");
    runtime.add_account(codex::KEY, "Empty").unwrap();
    let empty = Oauth {
        account: "Empty",
        ..login(&runtime, &provider)
    };
    assert!(
        empty.tokens(false).unwrap().is_none(),
        "no login, no tokens"
    );
}

#[test]
fn a_refresh_superseded_by_a_newer_login_answers_the_newer() {
    let runtime = scratch::runtime("oauth-superseded");
    let (arrivals, arrival) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let arrivals = Mutex::new(arrivals);
    let (issuer, _requests) = serve(move |_, _| {
        arrivals.lock().unwrap().send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
        (200, issued("access-2", "refresh-2"))
    });
    let provider = loopback_provider(&runtime, 1, issuer);
    stage_login(&runtime, ACCOUNT, 60);
    let tokens = thread::scope(|scope| {
        let refresh = scope.spawn(|| login(&runtime, &provider).tokens(false));
        arrival.recv_timeout(Duration::from_secs(10)).unwrap();
        let newer = login_entry("access-newer", 3600);
        runtime.set_credential(codex::KEY, ACCOUNT, newer).unwrap();
        release.send(()).unwrap();
        refresh.join().unwrap()
    });
    assert_eq!(tokens.unwrap().unwrap().access_token, "access-newer");
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap().unwrap();
    assert_eq!(entry["access_token"], "access-newer");
}

#[test]
fn a_login_is_kept_as_its_tokens_and_expiry_in_an_owner_only_file() {
    let (paths, runtime) = scratch::prepared("oauth-entry");
    let (issuer, _requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    stage_login(&runtime, ACCOUNT, 60);
    let before = jiff::Timestamp::now();
    login(&runtime, &provider).tokens(true).unwrap();
    let file = read(&paths.credentials_file);
    let entry = &file["accounts"]["openai-codex"][ACCOUNT];
    let keys: Vec<&str> = entry
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "type",
            "access_token",
            "refresh_token",
            "id_token",
            "account_id",
            "expires_at"
        ]
    );
    assert_eq!(entry["type"], "oauth");
    assert_eq!(entry["account_id"], ACCOUNT_ID);
    let expires: jiff::Timestamp = entry["expires_at"].as_str().unwrap().parse().unwrap();
    let hour = jiff::SignedDuration::from_secs(3600);
    assert!(expires >= before.checked_add(hour).unwrap());
    assert!(entry["expires_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(mode(&paths.credentials_file), 0o600);
}

#[test]
fn a_logout_revokes_and_leaves_the_account_logged_out_even_when_the_revoke_fails() {
    let runtime = scratch::runtime("oauth-logout");
    let (issuer, requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    stage_login(&runtime, ACCOUNT, 3600);
    login(&runtime, &provider).logout().unwrap();
    let sent = arrived(&requests);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "/oauth/revoke");
    assert_eq!(
        form(&sent[0].1),
        pairs(&[
            ("token", "refresh-1"),
            ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
        ])
    );
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap();
    assert_eq!(entry, Some(json!({"type": "none"})));
    let (refusing, _requests) = serve(|_, _| (503, String::new()));
    let provider = loopback_provider(&runtime, 1, refusing);
    stage_login(&runtime, ACCOUNT, 3600);
    let failed = login(&runtime, &provider).logout().unwrap_err().to_string();
    assert!(failed.contains("HTTP 503"), "{failed}");
    assert!(failed.contains("logged out regardless"), "{failed}");
    let entry = runtime.credential(codex::KEY, ACCOUNT).unwrap();
    assert_eq!(entry, Some(json!({"type": "none"})));
}

#[test]
fn removing_a_logged_in_account_revokes_it_on_a_worker_and_ignores_a_failure() {
    let runtime = scratch::runtime("oauth-remove");
    let (issuer, requests) = serve(|_, _| (500, "down".to_owned()));
    point_codex(&runtime, 1, issuer);
    stage_login(&runtime, ACCOUNT, 3600);
    runtime.remove_account(codex::KEY, ACCOUNT).unwrap();
    assert_eq!(runtime.accounts(codex::KEY).unwrap(), Vec::<String>::new());
    let (path, body) = requests.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(path, "/oauth/revoke");
    assert_eq!(form(&body)[0], ("token".to_owned(), "refresh-1".to_owned()));
}

#[test]
fn an_arrival_during_the_exchange_is_refused_at_once() {
    let runtime = scratch::runtime("oauth-browser-busy");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (issuer, _requests) = serve(move |_, _| {
        let _ = released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        (200, issued("access-2", "refresh-2"))
    });
    let provider = loopback_provider(&runtime, 1, issuer);
    let stop = AtomicBool::new(false);
    let logged_in = browser_login(&runtime, &provider, &stop, |url| {
        let state = codex_query(url, "state").unwrap();
        let first = callback(url, &format!("code=code-1&state={state}"));
        thread::scope(|scope| {
            let claiming = scope.spawn(|| fetch(&first));
            thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            let (status, page) = fetch(&callback(url, &format!("code=code-2&state={state}")));
            assert_eq!(status, 409, "{page}");
            assert!(page.contains("already received"), "{page}");
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "answered while exchanging"
            );
            release.send(()).unwrap();
            assert_eq!(claiming.join().unwrap().0, 200);
        });
    });
    logged_in.unwrap();
}

#[test]
fn a_silent_connection_holds_up_neither_the_callback_nor_a_stop() {
    let runtime = scratch::runtime("oauth-browser-silent");
    runtime.add_account(codex::KEY, ACCOUNT).unwrap();
    let (issuer, _requests) = token_issuer();
    let provider = loopback_provider(&runtime, 1, issuer);
    let stop = AtomicBool::new(false);
    let mut silent = Vec::new();
    let logged_in = browser_login(&runtime, &provider, &stop, |url| {
        let port = codex_query(url, "redirect_uri").unwrap();
        let port: u16 = port
            .split(':')
            .nth(2)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        silent.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let state = codex_query(url, "state").unwrap();
        let (status, _) = fetch(&callback(url, &format!("code=code-1&state={state}")));
        assert_eq!(status, 200);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "not held behind the silent one"
        );
    });
    logged_in.unwrap();
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let stopped = browser_login(&runtime, &provider, &stop, |url| {
        let port = codex_query(url, "redirect_uri").unwrap();
        let port: u16 = port
            .split(':')
            .nth(2)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        silent.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
        thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
    });
    assert!(matches!(stopped, Err(auth::Error::Cancelled)));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the stop is seen at once"
    );
}
