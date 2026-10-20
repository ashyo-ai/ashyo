use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ashyo::auth::{self, Store};
use ashyo::provider::{codex, koboldcpp, openrouter};
use ashyo::runtime::{Error, Paths, Runtime};
use serde_json::{Value, json};

use crate::codex_support;
use crate::http;
use crate::scratch;
use crate::staging;

use codex_support::{ACCOUNT, stage_login};
use http::Routes;
use scratch::{files, seeded_credentials};
use staging::api_key;

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn refused(runtime: &Runtime) -> auth::Error {
    match runtime.accounts(openrouter::KEY) {
        Err(Error::Auth(error)) => error,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn the_file_lives_in_the_data_directory_beside_the_chats() {
    let root = scratch::dir("path");
    let data = root.join("data");
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    }
    let paths = Paths::from_env().unwrap();
    assert_eq!(paths.credentials_file, data.join("ashyo").join("auth.json"));
    assert_eq!(paths.credentials_file.parent(), paths.chats_dir.parent(), "beside the chats");
    let paths = scratch::paths("path-scratch");
    assert_eq!(paths.credentials_file, paths.chats_dir.parent().unwrap().join("auth.json"), "under its scratch root");
    assert_eq!(Paths::credentials_file(&paths.chats_dir), paths.credentials_file);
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
    let left: Vec<_> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(!left.iter().any(|name| name.to_string_lossy().ends_with(".tmp")), "no temporary left: {left:?}");
    let fresh = scratch::dir("modes-fresh").join("a").join("auth.json");
    Store::new(fresh.clone()).write(&auth::Sidecar::default()).unwrap();
    assert_eq!(mode(&fresh), 0o600);
    assert_eq!(mode(fresh.parent().unwrap()), 0o700, "a new directory");
}

#[test]
fn a_planted_symlink_neither_diverts_nor_blocks_a_save() {
    let (paths, runtime) = scratch::prepared("temporary-symlink");
    let file = &paths.credentials_file;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let target = file.with_file_name("planted.json");
    fs::write(&target, "planted").unwrap();
    let planted = file.with_extension("tmp");
    symlink(&target, &planted).unwrap();
    runtime.set_credential(openrouter::KEY, "Personal", api_key("sk")).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "planted", "not followed");
    assert!(fs::symlink_metadata(&planted).unwrap().file_type().is_symlink());
    let metadata = fs::symlink_metadata(file).unwrap();
    assert!(metadata.file_type().is_file(), "no symlink renamed into place");
    assert_eq!(mode(file), 0o600);
    assert_eq!(read(file)["accounts"]["openrouter"]["Personal"], api_key("sk"));
}

#[test]
fn an_absent_file_holds_no_account() {
    let (paths, runtime) = scratch::prepared("absent");
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), Vec::<String>::new());
    assert_eq!(runtime.credential(openrouter::KEY, "Personal").unwrap(), None);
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
    assert!(matches!(error, auth::Error::Permissions { mode: 0o644, .. }), "{error}");
    assert!(error.to_string().ends_with("permissions 0644 expose credentials; require 0600"));
    assert!(runtime.add_account(openrouter::KEY, "Personal").is_err(), "nothing written over it");
    assert_eq!(mode(file), 0o644);
}

#[test]
fn a_body_that_is_not_the_envelope_is_refused() {
    let cases = [
        (json!({"version": 2, "accounts": {}}), "version"),
        (json!({"accounts": {}}), "version"),
        (json!([]), "the top level"),
        (json!({"version": 1, "accounts": []}), "accounts"),
        (json!({"version": 1, "accounts": {"openrouter": "sk"}}), "accounts.openrouter"),
        (json!({"version": 1, "accounts": {"openrouter": {"Personal": "sk"}}}), "accounts.openrouter.Personal"),
        (
            json!({"version": 1, "accounts": {"openrouter": {"Personal": {"api_key": "sk"}}}}),
            "accounts.openrouter.Personal",
        ),
    ];
    for (index, (value, at)) in cases.into_iter().enumerate() {
        let (_, runtime) = seeded_credentials(&format!("envelope-{index}"), &value);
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
    let (paths, runtime) = seeded_credentials("unknown", &value);
    runtime.set_credential(openrouter::KEY, "Personal", api_key("sk")).unwrap();
    let written = read(&paths.credentials_file);
    assert_eq!(written["providers"], go);
    assert_eq!(written["extra"], json!([1]));
    assert_eq!(written["accounts"]["retired"], gone);
    assert_eq!(written["accounts"]["openrouter"]["Personal"], api_key("sk"));
    let go_only = json!({"version": 1, "providers": go});
    let (paths, runtime) = seeded_credentials("unknown-go-only", &go_only);
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), Vec::<String>::new());
    runtime.add_account(koboldcpp::KEY, "Home").unwrap();
    let written = read(&paths.credentials_file);
    assert_eq!(written["providers"], go);
    assert_eq!(written["accounts"], json!({"koboldcpp": {"Home": {"type": "none"}}}));
}

#[test]
fn a_write_from_a_stale_generation_is_refused() {
    let (paths, runtime) = scratch::prepared("generations");
    let provider = openrouter::KEY;
    let read_at = runtime.credential_generation(provider, "Personal");
    runtime.set_credential(provider, "Personal", api_key("one")).unwrap();
    let stale = runtime.remove_credential(provider, "Personal", read_at);
    assert!(matches!(stale, Err(Error::CredentialSuperseded)));
    assert_eq!(runtime.api_key(provider, "Personal").unwrap().as_deref(), Some("one"));
    let current = runtime.credential_generation(provider, "Personal");
    assert_ne!(current, read_at);
    runtime.remove_credential(provider, "Personal", current).unwrap();
    assert_eq!(
        read(&paths.credentials_file)["accounts"]["openrouter"]["Personal"],
        json!({"type": "none"}),
        "the account stays, holding nothing"
    );
    assert_eq!(runtime.api_key(provider, "Personal").unwrap(), None);
}

#[test]
fn accounts_are_named_under_the_preset_name_rules() {
    let (paths, runtime) = scratch::prepared("names");
    let provider = openrouter::KEY;
    assert_eq!(runtime.add_account(provider, "  My \t Work  ").unwrap(), "My Work");
    assert_eq!(runtime.add_account(koboldcpp::KEY, "My Work").unwrap(), "My Work");
    let taken = runtime.add_account(provider, "My  Work").unwrap_err();
    assert!(matches!(taken, Error::Auth(auth::Error::NameTaken { .. })), "{taken}");
    let blank = runtime.add_account(provider, " \t ").unwrap_err();
    assert!(matches!(blank, Error::Auth(auth::Error::NameRequired)));
    runtime.set_credential(provider, "Personal", api_key("sk")).unwrap();
    assert_eq!(runtime.accounts(provider).unwrap(), ["My Work", "Personal"]);
    assert_eq!(runtime.credential(provider, "My Work").unwrap(), Some(json!({"type": "none"})));
    assert_eq!(runtime.api_key(provider, "My Work").unwrap(), None);
    assert_eq!(runtime.api_key(provider, "Personal").unwrap().as_deref(), Some("sk"));
    let unknown = runtime.api_key(provider, "Nobody").unwrap_err();
    assert_eq!(unknown.to_string(), "OpenRouter has no account named \"Nobody\".");

    let taken = runtime.rename_account(provider, "My Work", "Personal").unwrap_err();
    assert!(matches!(taken, Error::Auth(auth::Error::NameTaken { .. })));
    let missing = runtime.rename_account(provider, "Nobody", "Somebody").unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }), "{missing}");
    assert_eq!(runtime.rename_account(provider, "Personal", " Home ").unwrap(), "Home");
    assert_eq!(runtime.api_key(provider, "Home").unwrap().as_deref(), Some("sk"));
    assert_eq!(runtime.accounts(provider).unwrap(), ["Home", "My Work"]);

    runtime.remove_account(provider, "Home").unwrap();
    let missing = runtime.remove_account(provider, "Home").unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }));
    assert_eq!(
        read(&paths.credentials_file)["accounts"],
        json!({"openrouter": {"My Work": {"type": "none"}}, "koboldcpp": {"My Work": {"type": "none"}}})
    );
}

#[test]
fn only_the_allowed_source_files_read_the_environment() {
    const ALLOWED: [&str; 8] = [
        "config/mod.rs",
        "chat/mod.rs",
        "logging.rs",
        "main.rs",
        "tui/clipboard.rs",
        "tui/files.rs",
        "tui/mod.rs",
        "tui/tests/files.rs",
    ];
    const READS: [&str; 4] = ["env::var", "var_os", "std::env::", "use std::env"];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut reading = Vec::new();
    for path in files(&src) {
        let relative = path.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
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

fn form(body: &str) -> Vec<(String, String)> {
    (body.split('&'))
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap();
            let value = percent_encoding::percent_decode_str(value).decode_utf8_lossy();
            (key.to_owned(), value.into_owned())
        })
        .collect()
}

#[test]
fn removing_a_logged_in_account_revokes_it_ignoring_a_failure() {
    let routes = Routes::default();
    let requests = routes.route("auth.openai.com", |_, _| (500, "down".to_owned()));
    let runtime = scratch::prepare_on(scratch::paths("oauth-remove"), &routes);
    stage_login(&runtime, ACCOUNT, 3600);
    runtime.remove_account(codex::KEY, ACCOUNT).unwrap();
    assert_eq!(runtime.accounts(codex::KEY).unwrap(), Vec::<String>::new());
    let revoke = requests.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(revoke.path, "/oauth/revoke");
    assert_eq!(form(&revoke.body)[0], ("token".to_owned(), "refresh-1".to_owned()));
}
