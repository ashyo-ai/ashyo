use std::fs;
use std::path::Path;

use ashyo::auth::{self, Store};
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{Error, Runtime};
use ashyo::storage::{Name, Storage};
use serde_json::{Value, json};

use crate::memory::Memory;
use crate::scratch;
use crate::staging;

use scratch::{files, seeded_credentials};
use staging::api_key;

fn read(memory: &Memory) -> Value {
    serde_json::from_str(&memory.file(Name::Credentials).unwrap()).unwrap()
}

fn refused(runtime: &Runtime) -> auth::Error {
    match runtime.accounts(openrouter::KEY) {
        Err(Error::Auth(error)) => error,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn an_absent_file_holds_no_account() {
    let (memory, runtime) = scratch::prepared();
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), Vec::<String>::new());
    assert_eq!(runtime.credential(openrouter::KEY, "Personal").unwrap(), None);
    let store = Store::new(memory.storage());
    assert_eq!(store.load().unwrap(), auth::Sidecar::default());
    assert!(!memory.exists(Name::Credentials), "reading writes nothing");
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
    for (value, at) in cases {
        let (_, runtime) = seeded_credentials(&value);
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
    let accounts = json!({"retired": gone, "openrouter": {"My  Work": {"type": "none"}}});
    let value = json!({"version": 1, "providers": go, "accounts": accounts, "extra": [1]});
    let (memory, runtime) = seeded_credentials(&value);
    runtime.set_credential(openrouter::KEY, "My  Work", api_key("sk")).unwrap();
    let written = read(&memory);
    assert_eq!((&written["providers"], &written["extra"]), (&go, &json!([1])));
    assert_eq!(written["accounts"], json!({"retired": gone, "openrouter": {"My  Work": api_key("sk")}}));
}

#[test]
fn a_file_of_another_store_holds_no_account_and_keeps_its_providers_when_one_is_added() {
    let go = json!({"openrouter": {"type": "api_key", "apiKey": "go-key"}});
    let (memory, runtime) = seeded_credentials(&json!({"version": 1, "providers": go}));
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), Vec::<String>::new());
    runtime.add_account(koboldcpp::KEY, "Home").unwrap();
    let written = read(&memory);
    assert_eq!(written["providers"], go);
    assert_eq!(written["accounts"], json!({"koboldcpp": {"Home": {"type": "none"}}}));
}

#[test]
fn an_account_name_is_collapsed_trimmed_and_free_per_provider_and_a_taken_or_blank_one_is_refused() {
    let (_, runtime) = scratch::prepared();
    assert_eq!(runtime.add_account(openrouter::KEY, "  My \t Work  ").unwrap(), "My Work");
    assert_eq!(runtime.add_account(koboldcpp::KEY, "My Work").unwrap(), "My Work");
    let taken = runtime.add_account(openrouter::KEY, "My  Work").unwrap_err();
    assert!(matches!(taken, Error::Auth(auth::Error::NameTaken)) && taken.is_refusal(), "{taken}");
    let blank = runtime.add_account(openrouter::KEY, " \t ").unwrap_err();
    assert!(matches!(blank, Error::Auth(auth::Error::NameRequired)) && blank.is_refusal(), "{blank}");
}

fn two_accounts() -> (Memory, Runtime) {
    let (memory, runtime) = scratch::prepared();
    runtime.add_account(openrouter::KEY, "My Work").unwrap();
    runtime.set_credential(openrouter::KEY, "Personal", api_key("sk")).unwrap();
    (memory, runtime)
}

#[test]
fn an_added_account_holds_no_key_and_a_set_credential_holds_its_key() {
    let (_, runtime) = two_accounts();
    let provider = openrouter::KEY;
    assert_eq!(runtime.accounts(provider).unwrap(), ["My Work", "Personal"]);
    assert_eq!(runtime.credential(provider, "My Work").unwrap(), Some(json!({"type": "none"})));
    assert_eq!(runtime.api_key(provider, "My Work").unwrap(), None);
    assert_eq!(runtime.api_key(provider, "Personal").unwrap().as_deref(), Some("sk"));
    let unknown = runtime.api_key(provider, "Nobody").unwrap_err();
    assert_eq!(unknown.to_string(), "OpenRouter has no account named \"Nobody\".");
}

#[test]
fn an_account_renamed_to_its_trimmed_name_keeps_its_key_unless_the_name_is_taken_or_unknown() {
    let (_, runtime) = two_accounts();
    let provider = openrouter::KEY;
    let taken = runtime.rename_account(provider, "My Work", "Personal").unwrap_err();
    assert!(matches!(taken, Error::Auth(auth::Error::NameTaken)));
    let missing = runtime.rename_account(provider, "Nobody", "Somebody").unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }), "{missing}");
    assert_eq!(runtime.rename_account(provider, "Personal", " Home ").unwrap(), "Home");
    assert_eq!(runtime.api_key(provider, "Home").unwrap().as_deref(), Some("sk"));
    assert_eq!(runtime.accounts(provider).unwrap(), ["Home", "My Work"]);
}

#[test]
fn a_removed_account_leaves_the_file_and_cannot_be_removed_again_and_a_change_the_config_cannot_save_is_undone() {
    let (memory, runtime) = two_accounts();
    runtime.remove_account(openrouter::KEY, "Personal").unwrap();
    let missing = runtime.remove_account(openrouter::KEY, "Personal").unwrap_err();
    assert!(matches!(missing, Error::UnknownAccount { .. }));
    let left = read(&memory);
    assert_eq!(left["accounts"], json!({"openrouter": {"My Work": {"type": "none"}}}));
    memory.fail(Name::Config, Some("blocked"));
    let renamed = runtime.rename_account(openrouter::KEY, "My Work", "Home").map(drop);
    let refused = [renamed, runtime.remove_account(openrouter::KEY, "My Work")];
    assert!(matches!(refused, [Err(Error::Config(_)), Err(Error::Config(_))]), "{refused:?}");
    assert_eq!(read(&memory), left);
}

#[test]
fn only_the_allowed_source_files_read_the_environment() {
    const ALLOWED: [&str; 5] = ["disk.rs", "main.rs", "tui/clipboard.rs", "tui/files.rs", "tui/tests/files.rs"];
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
