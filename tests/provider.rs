use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::mem;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use ashyo::chat::{Chat, HumanMessage, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Config, ConnectionPreset, ContextSection, EndpointIntent, Kind, ProviderKey};
use ashyo::context::{
    Estimate, Estimator, Method, Overhead, ProviderCounts, RequestType, Snapshot, Store,
    ensure_chat_context_size, hash_context_content, update_chat_connection_context_size,
};
use ashyo::provider::{
    decode_model_list, decode_model_provider_list, encode_request, parse_error,
    recoverable_overflow, render_proxy_prompt,
};
use ashyo::runtime::{Adapter, Paths, Runtime, StreamEvent};
use ashyo::tokenizer::{
    ModelSlugs, Vocabularies, canonicalize_model_name, select_tokenizer_vocabulary,
    shipped_tokenizers_dir,
};
use ashyo::transport::Error as TransportError;
use serde_json::{Map, Value, json};

#[path = "support/log.rs"]
mod logs;

const SYSTEM_PROMPT: &str =
    "You are a concise, imaginative storyteller.\nKeep replies under three sentences.";

const KOBOLDCPP_ERROR_BODY: &str =
    r#"{"detail":{"msg":"Model failed to load.","type":"service_unavailable"}}"#;

const LLAMA: &str = "meta-llama/llama-3.1-8b-instruct";

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// A prepared runtime under a fresh scratch root.
fn runtime(name: &str) -> Runtime {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("provider")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    Runtime::prepare(Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("data").join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    })
    .unwrap()
}

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/openrouter")
        .join(name);
    fs::read_to_string(path).unwrap()
}

/// The fixture `name`, kept for a backend to answer with for the rest of the run.
fn static_fixture(name: &str) -> &'static str {
    Box::leak(fixture(name).into_boxed_str())
}

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens")
        .join(format!("{name}.golden"));
    fs::read_to_string(path).unwrap()
}

// A loopback backend.

/// A loopback port nothing listens on, held for the rest of the run so that no listener or
/// connection a parallel test opens can take it: a socket bound to it and never listening, which
/// refuses connections as a closed port does.
fn closed_port() -> u16 {
    let mut address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from(Ipv4Addr::LOCALHOST).to_be(),
        },
        sin_zero: [0; 8],
    };
    let mut length = mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `address` is a valid sockaddr_in of `length` bytes for both calls; the socket is
    // deliberately never closed.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(socket >= 0);
        assert_eq!(libc::bind(socket, (&raw const address).cast(), length), 0);
        assert_eq!(
            libc::getsockname(socket, (&raw mut address).cast(), &mut length),
            0
        );
    }
    u16::from_be(address.sin_port)
}

#[test]
fn a_closed_port_stays_closed_for_the_rest_of_the_run() {
    let port = closed_port();
    assert!(TcpListener::bind(("127.0.0.1", port)).is_err());
    let error = TcpStream::connect(("127.0.0.1", port)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
}

/// Read one request's path and body; None if the connection closed first, as a probe's does.
fn read_request(stream: &TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let path = head.split(' ').nth(1)?.to_owned();
    Some((path, String::from_utf8(body).unwrap()))
}

type Handler = dyn Fn(&str, &str) -> (u16, String) + Send + Sync;

/// Listen on a loopback port, answering each request with the status and body `handler` gives
/// for its path and body, and hand each request to the test.
fn serve(
    handler: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, requests) = mpsc::channel();
    let handler: Arc<Handler> = Arc::new(handler);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let sender = sender.clone();
            let handler = Arc::clone(&handler);
            thread::spawn(move || {
                if let Some((path, body)) = read_request(&stream) {
                    let (status, answer) = handler(&path, &body);
                    let _ = sender.send((path, body));
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        answer.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(answer.as_bytes());
                }
            });
        }
    });
    (port, requests)
}

/// Wait for the refresh of the connection metadata of the chat with `id` started off the caller's
/// thread to be applied.
fn refreshed(events: &Receiver<StreamEvent>, id: &str) {
    loop {
        match events.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(StreamEvent::Refreshed { chat_id }) if chat_id == id => return,
            Ok(_) => {}
            Err(error) => panic!("no refresh of chat {id}: {error}"),
        }
    }
}

/// Every request received so far.
fn received(requests: &Receiver<(String, String)>) -> Vec<(String, String)> {
    requests.try_iter().collect()
}

/// The prompt of a token-count request body.
fn counted_prompt(body: &str) -> String {
    let body: Value = serde_json::from_str(body).unwrap();
    body["prompt"].as_str().unwrap().to_owned()
}

/// A koboldcpp token counter counting one token per `per` characters, rounded up, and refusing
/// empty text, so that only whole prompts are counted.
fn prompt_counter(per: usize) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static {
    move |path, body| {
        let prompt = counted_prompt(body);
        if !path.ends_with("tokencount") || prompt.is_empty() {
            return (500, String::new());
        }
        let count = prompt.chars().count().div_ceil(per);
        (200, json!({"value": count}).to_string())
    }
}

/// A koboldcpp token counter counting one token per character plus one for any text, empty
/// text included.
fn character_counter(path: &str, body: &str) -> (u16, String) {
    if !path.ends_with("tokencount") {
        return (404, String::new());
    }
    let count = counted_prompt(body).chars().count() + 1;
    (200, json!({"value": count}).to_string())
}

// Staging.

fn stage_instruct(runtime: &Runtime, values: Value) {
    let mut instruct = map(json!({
        "stop_sequence": "",
        "sequences_as_stop_strings": true,
        "wrap_sequences_with_newlines": false,
        "include_names": "never",
        "system_uses_user_format": false,
        "user_prefix": "User:\n",
        "user_suffix": "\n\n",
        "user_filler_message": "",
        "assistant_prefix": "Assistant:\n",
        "assistant_suffix": "\n\n",
        "turn_end_assistant_prefix": "",
        "system_prefix": "System:\n",
        "system_suffix": "\n\n",
        "story_string_prefix": "",
        "story_string_suffix": "\n\n",
    }));
    instruct.extend(map(values));
    let name = "Raw role labels";
    runtime
        .save_library_object(Kind::InstructTemplate, Some(name), name, &instruct)
        .unwrap();
}

/// The default context template rendering `rows`, untrimmed, adding no persona stop string.
fn stage_rows(runtime: &Runtime, rows: Value) {
    let values = map(json!({
        "rows": rows,
        "trim_spaces": false,
        "names_as_stop_strings": false,
    }));
    runtime
        .save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values)
        .unwrap();
}

fn stage(runtime: &Runtime, values: Value) {
    stage_instruct(runtime, values);
    stage_rows(runtime, json!([{"section": "system_prompt"}]));
}

fn stage_mistral(runtime: &Runtime) {
    stage(
        runtime,
        json!({
            "stop_sequence": "</s>",
            "system_uses_user_format": true,
            "user_prefix": "[INST] ",
            "user_suffix": "",
            "user_filler_message": "Let's get started.",
            "assistant_prefix": "[/INST] ",
            "assistant_suffix": "</s>",
            "turn_end_assistant_prefix": "[/INST]",
            "story_string_prefix": "[INST] ",
            "story_string_suffix": "[/INST] Understood.</s>",
        }),
    );
}

/// An open chat on `provider` with `system_prompt`, its connection overridden by `connection`.
fn open_chat(
    runtime: &Runtime,
    provider: ProviderKey,
    system_prompt: Option<&str>,
    connection: Value,
) -> String {
    let id = runtime.create_chat(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(provider)),
        system_prompt: system_prompt.map(|text| Some(text.to_owned())),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = SettingsPatch {
        connection_overrides: map(connection),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

/// An open koboldcpp chat reaching its backend on the loopback `port`.
fn koboldcpp_chat(runtime: &Runtime, port: u16, system_prompt: Option<&str>) -> String {
    let connection = json!({"address": "127.0.0.1", "port": port});
    open_chat(runtime, ProviderKey::Koboldcpp, system_prompt, connection)
}

/// An open OpenRouter chat on the model `test/model-1`, its connection further overridden by
/// `connection`.
fn openrouter_chat(runtime: &Runtime, system_prompt: Option<&str>, connection: Value) -> String {
    let mut values = map(json!({"model": "test/model-1"}));
    values.extend(map(connection));
    open_chat(
        runtime,
        ProviderKey::Openrouter,
        system_prompt,
        Value::Object(values),
    )
}

fn update(runtime: &Runtime, id: &str, patch: SettingsPatch) {
    runtime.update_chat_settings(id, &patch).unwrap();
}

fn set_connection(runtime: &Runtime, id: &str, values: Value) {
    let patch = SettingsPatch {
        connection_overrides: map(values),
        ..Default::default()
    };
    update(runtime, id, patch);
}

fn add_turn(runtime: &Runtime, id: &str, message: impl FnOnce(&Chat) -> Message) -> String {
    runtime
        .with_chat(id, |chat| {
            let message = message(chat);
            let message_id = message.id().to_owned();
            chat.register_turn(Turn::new(message));
            message_id
        })
        .unwrap()
}

fn add_user_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    add_turn(runtime, id, |chat| {
        Message::Human(HumanMessage::new(chat, content.to_owned()))
    })
}

fn add_model_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    add_turn(runtime, id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = content.to_owned();
        Message::Model(message)
    })
}

fn populate_standard_transcript(runtime: &Runtime, id: &str) {
    add_user_turn(runtime, id, "Hello there. How are you today?");
    add_model_turn(
        runtime,
        id,
        "I'm doing well, thank you! How can I help?  \n",
    );
    add_user_turn(
        runtime,
        id,
        "Tell me a story about a naïve café — with an émoji 😀.",
    );
    add_model_turn(
        runtime,
        id,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself.",
    );
}

fn populate_greeting_first_transcript(runtime: &Runtime, id: &str) {
    add_model_turn(runtime, id, "Welcome, traveler. The fire is warm.");
    add_user_turn(runtime, id, "Thank you. May I sit?");
    add_model_turn(runtime, id, "Of course. Rest your feet.");
}

fn populate_past_participant_transcript(runtime: &Runtime, id: &str) {
    add_turn(runtime, id, |chat| {
        let mut message = HumanMessage::new(chat, "The road forks ahead.".to_owned());
        message.participant = "Wanderer".to_owned();
        Message::Human(message)
    });
    add_turn(runtime, id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.participant = "Nyx".to_owned();
        message.content = "Take the left path, past the old mill.".to_owned();
        Message::Model(message)
    });
    add_user_turn(runtime, id, "And after the mill?");
    add_model_turn(runtime, id, "A stone bridge, then the village.");
}

fn populate_long_transcript(runtime: &Runtime, id: &str, pairs: usize) {
    for index in 1..=pairs {
        let question = format!("Question {index} about the road past the old mill.");
        add_user_turn(runtime, id, &question);
        let answer = format!("Answer {index}: it climbs toward the quiet village.");
        add_model_turn(runtime, id, &answer);
    }
    add_user_turn(runtime, id, "And what lies beyond the village?");
}

fn freeze(runtime: &Runtime, id: &str) -> Snapshot {
    let adapter = runtime.adapter(id).unwrap();
    adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap()
}

fn encode(runtime: &Runtime, id: &str) -> String {
    encode_request(&freeze(runtime, id))
}

/// The id of the chat's last turn.
fn tail_turn_id(runtime: &Runtime, id: &str) -> String {
    let chat = runtime.open_chat(id).unwrap();
    chat.turns.last().unwrap().id.clone()
}

fn encode_swipe(runtime: &Runtime, id: &str) -> String {
    let tail = tail_turn_id(runtime, id);
    let adapter = runtime.adapter(id).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::CompletionSwipe, Some(&tail), false)
        .unwrap();
    encode_request(&snapshot)
}

fn encode_connection_test(runtime: &Runtime, id: &str) -> String {
    let adapter = runtime.adapter(id).unwrap();
    encode_request(&adapter.connection_test_snapshot().unwrap())
}

fn decode(body: &str) -> Value {
    serde_json::from_str(body).unwrap()
}

/// The config of `runtime` with OpenRouter reached over plain HTTP on the loopback `port`.
fn loopback_openrouter_config(runtime: &Runtime, port: u16) -> Config {
    let mut config = runtime.config();
    let provider = config
        .providers
        .iter_mut()
        .find(|provider| provider.key == ProviderKey::Openrouter)
        .unwrap();
    provider.address = "127.0.0.1".to_owned();
    provider.port = Some(port.into());
    provider.ssl = false;
    config
}

/// A chat on OpenRouter under `config`, its connection overridden by `connection`.
fn loopback_openrouter_chat(config: &Config, connection: Value) -> Chat {
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Openrouter)),
        system_prompt: Some(Some("Be brief.".to_owned())),
        ..Default::default()
    };
    chat.update_settings(&mut config.clone(), &patch).unwrap();
    let patch = SettingsPatch {
        connection_overrides: map(connection),
        ..Default::default()
    };
    chat.update_settings(&mut config.clone(), &patch).unwrap();
    chat
}

// Request goldens.

#[test]
fn koboldcpp_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-baseline");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("01_kobold_text_baseline_send")
    );
    assert_eq!(
        encode_swipe(&runtime, &id),
        golden("02_kobold_text_baseline_swipe")
    );
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("03_kobold_text_inspect_send")
    );
    assert_eq!(
        runtime
            .inspect_chat_swipe(&id, &tail_turn_id(&runtime, &id))
            .unwrap(),
        golden("04_kobold_text_inspect_swipe")
    );
}

#[test]
fn koboldcpp_names_always_sends_as_its_golden() {
    let runtime = runtime("golden-names-always");
    stage(&runtime, json!({"include_names": "always"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(encode(&runtime, &id), golden("05_kobold_text_names_always"));
}

#[test]
fn koboldcpp_past_participants_send_as_their_golden() {
    let runtime = runtime("golden-past-participants");
    stage(&runtime, json!({"include_names": "past_participants"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_past_participant_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("06_kobold_text_past_participants")
    );
}

#[test]
fn koboldcpp_chatml_wrap_sends_as_its_golden() {
    let runtime = runtime("golden-chatml");
    stage(
        &runtime,
        json!({
            "stop_sequence": "<|im_end|>",
            "wrap_sequences_with_newlines": true,
            "user_prefix": "<|im_start|>user",
            "user_suffix": "<|im_end|>\n",
            "assistant_prefix": "<|im_start|>assistant",
            "assistant_suffix": "<|im_end|>\n",
            "system_prefix": "<|im_start|>system",
            "system_suffix": "<|im_end|>\n",
            "story_string_prefix": "<|im_start|>system",
            "story_string_suffix": "<|im_end|>\n",
        }),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(encode(&runtime, &id), golden("07_kobold_text_chatml_wrap"));
}

#[test]
fn koboldcpp_mistral_filler_sends_as_its_goldens() {
    let runtime = runtime("golden-mistral");
    stage_mistral(&runtime);
    let port = closed_port();
    let empty = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    assert_eq!(
        encode(&runtime, &empty),
        golden("10_kobold_text_filler_empty_chat")
    );
    let greeting = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate_greeting_first_transcript(&runtime, &greeting);
    assert_eq!(
        encode(&runtime, &greeting),
        golden("08_kobold_text_mistral_filler_triggered")
    );
    let standard = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &standard);
    assert_eq!(
        encode(&runtime, &standard),
        golden("09_kobold_text_mistral_filler_untriggered")
    );
}

#[test]
fn koboldcpp_turn_end_names_always_sends_as_its_golden() {
    let runtime = runtime("golden-turn-end");
    stage(
        &runtime,
        json!({
            "include_names": "always",
            "user_prefix": "[INST] ",
            "user_suffix": "",
            "assistant_prefix": "[/INST] ",
            "assistant_suffix": "</s>",
            "turn_end_assistant_prefix": "[/INST]",
        }),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("11_kobold_text_turn_end_names_always")
    );
}

#[test]
fn koboldcpp_injection_rows_send_as_their_golden() {
    let runtime = runtime("golden-injection-rows");
    stage_instruct(
        &runtime,
        json!({
            "story_string_prefix": "### Setting:",
            "story_string_suffix": "\n\n",
            "wrap_sequences_with_newlines": true,
        }),
    );
    stage_rows(
        &runtime,
        json!([
            {"section": "system_prompt"},
            {"section": "persona", "prefix": "About {{user}}:\n"},
            {"section": "character", "prefix": "About {{char}}:\n"},
            {"section": "scenario", "prefix": "Scenario: "},
        ]),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = SettingsPatch {
        character_overrides: map(json!({
            "personality": "Warm, wry, unhurried.",
            "scenario": "A quiet mountain village.",
            "example_messages": ["{{user}}: Any rooms left?\n{{char}}: One, upstairs."],
        })),
        ..Default::default()
    };
    update(&runtime, &id, patch);
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("12_kobold_text_injection_rows")
    );
}

#[test]
fn a_saved_context_template_reorders_and_enables_its_rows_as_its_golden() {
    let runtime = runtime("golden-template-save");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some("Stay in character."));
    let patch = SettingsPatch {
        character_overrides: map(json!({"personality": "Warm and wry."})),
        ..Default::default()
    };
    update(&runtime, &id, patch);
    let rows = json!([
        {"section": "character", "prefix": "About {{char}}:\n", "enabled": true},
        {"section": "system_prompt", "prefix": "", "enabled": true},
        {"section": "lore_early", "prefix": "", "enabled": true},
        {"section": "persona", "prefix": "", "enabled": false},
        {"section": "scenario", "prefix": "", "enabled": false},
        {"section": "lore_late", "prefix": "", "enabled": true},
    ]);
    runtime
        .save_library_object(
            Kind::ContextTemplate,
            Some("Default"),
            "Default",
            &map(json!({"rows": rows})),
        )
        .unwrap();
    add_user_turn(&runtime, &id, "Hello.");
    let config = runtime.config();
    let template = config
        .context_templates
        .iter()
        .find(|template| template.name == "Default")
        .unwrap();
    let saved: Vec<(ContextSection, bool)> = template
        .rows
        .iter()
        .map(|row| (row.section, row.enabled))
        .collect();
    assert_eq!(
        saved,
        [
            (ContextSection::Character, true),
            (ContextSection::SystemPrompt, true),
            (ContextSection::LoreEarly, true),
            (ContextSection::Persona, false),
            (ContextSection::Scenario, false),
            (ContextSection::LoreLate, true),
        ]
    );
    let body = decode(&encode(&runtime, &id));
    assert_eq!(
        body["prompt"].as_str().unwrap(),
        golden("context-template/save.reorders-and-enables-rows")
    );
}

#[test]
fn koboldcpp_empty_system_prompt_sends_as_its_golden() {
    let runtime = runtime("golden-empty-system");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    populate_standard_transcript(&runtime, &id);
    assert_eq!(encode(&runtime, &id), golden("13_kobold_text_empty_system"));
}

#[test]
fn koboldcpp_banned_tokens_and_stop_strings_send_as_their_golden() {
    let runtime = runtime("golden-banned-and-stop");
    stage(&runtime, json!({"stop_sequence": "</s>"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = SettingsPatch {
        global_banned_tokens: Some(vec!["GlobalBan".to_owned()]),
        sampler_overrides: map(json!({
            "banned_tokens": ["PresetBan", "AnotherBan"],
            "stop": ["CustomStop", "</s>"],
        })),
        ..Default::default()
    };
    update(&runtime, &id, patch);
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("14_kobold_text_banned_and_stop")
    );
}

#[test]
fn koboldcpp_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-connection-test");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = SettingsPatch {
        sampler_overrides: map(json!({"temperature": 0.5})),
        ..Default::default()
    };
    update(&runtime, &id, patch);
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("15_kobold_text_connection_test")
    );
}

#[test]
fn koboldcpp_budgeted_send_is_its_golden() {
    let runtime = runtime("golden-budget");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(encode(&runtime, &id), golden("21_kobold_text_budget_send"));
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("22_kobold_text_inspect_budget")
    );
}

#[test]
fn koboldcpp_eviction_counted_by_the_backend_sends_as_its_golden() {
    let runtime = runtime("golden-eviction");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(prompt_counter(3));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 1200}));
    populate_long_transcript(&runtime, &id, 6);
    assert_eq!(
        encode(&runtime, &id),
        golden("26_kobold_text_eviction_send")
    );
}

#[test]
fn openrouter_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-openrouter-baseline");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("16_openrouter_chat_baseline_send")
    );
    assert_eq!(
        encode_swipe(&runtime, &id),
        golden("17_openrouter_chat_baseline_swipe")
    );
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("18_openrouter_chat_inspect_send")
    );
}

#[test]
fn openrouter_empty_system_prompt_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-empty-system");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("19_openrouter_chat_empty_system")
    );
}

#[test]
fn openrouter_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-connection-test");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("20_openrouter_chat_connection_test")
    );
}

#[test]
fn openrouter_routing_sends_as_its_goldens() {
    let runtime = runtime("golden-openrouter-routing");
    stage(&runtime, json!({}));
    let routing = json!({
        "model_providers": ["chutes", "atlas-cloud"],
        "model_quantizations": ["fp8"],
        "allow_fallback_providers": false,
    });
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("23_openrouter_chat_routing_full")
    );
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("24_openrouter_chat_routing_connection_test")
    );
    let routing = json!({"allow_fallback_providers": false});
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate_standard_transcript(&runtime, &id);
    assert_eq!(
        encode(&runtime, &id),
        golden("25_openrouter_chat_routing_no_fallbacks")
    );
}

// Routing.

/// The routing entries of an encoded request, sorted by key.
fn routing_pairs(body: &str) -> Vec<(String, Value)> {
    let mut pairs: Vec<(String, Value)> = decode(body)
        .get("provider")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn pair(key: &str, value: Value) -> (String, Value) {
    (key.to_owned(), value)
}

#[test]
fn defaults_emit_no_provider_block_and_turn_compression_off() {
    let runtime = runtime("routing-defaults");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    let body = decode(&encode(&runtime, &id));
    assert_eq!(body.get("provider"), None);
    assert_eq!(
        body["plugins"],
        json!([{"id": "context-compression", "enabled": false}])
    );
}

#[test]
fn routing_follows_the_api_shape() {
    let runtime = runtime("routing-shape");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": ["chutes", "atlas-cloud"]}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [pair("only", json!(["chutes", "atlas-cloud"]))]
    );
    set_connection(
        &runtime,
        &id,
        json!({"model_quantizations": ["fp8"], "allow_fallback_providers": false}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [
            pair("allow_fallbacks", json!(false)),
            pair("only", json!(["chutes", "atlas-cloud"])),
            pair("quantizations", json!(["fp8"])),
        ]
    );
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": [], "model_quantizations": []}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [pair("allow_fallbacks", json!(false))]
    );
}

#[test]
fn text_completions_carry_no_routing() {
    let runtime = runtime("routing-text-completions");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let body = decode(&encode_request(&snapshot));
    assert_eq!(body.get("provider"), None);
    assert_eq!(body.get("plugins"), None);
    assert!(body["prompt"].is_string());
    assert!(snapshot.inputs.routing.is_empty());
}

#[test]
fn the_record_keeps_the_routing_it_was_generated_under() {
    let runtime = runtime("routing-record");
    stage(&runtime, json!({}));
    let routing = json!({
        "model_providers": ["chutes"],
        "model_quantizations": ["fp8"],
        "allow_fallback_providers": false,
    });
    let id = openrouter_chat(&runtime, None, routing);
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    let snapshot = freeze(&runtime, &id);
    let message = add_model_turn(&runtime, &id, "Mount Everest.");
    runtime
        .persist_context_record(&id, &message, &snapshot)
        .unwrap();
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": ["novita", "deepinfra"], "allow_fallback_providers": true}),
    );
    let chats_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("provider/routing-record");
    let store = Store::new(&chats_dir.join("data/chats").join(&id));
    let record = store.read_record(&message).unwrap().unwrap();
    let hash = record["inputs_hash"].as_str().unwrap();
    let inputs = decode(&store.read_blob(hash).unwrap().unwrap());
    assert_eq!(
        inputs["routing"],
        json!({"only": ["chutes"], "allow_fallbacks": false, "quantizations": ["fp8"]})
    );
    let payload = decode(&runtime.read_message_itemization(&id, &message).unwrap());
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["routing"], inputs["routing"]);
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [
            pair("only", json!(["novita", "deepinfra"])),
            pair("quantizations", json!(["fp8"])),
        ]
    );
}

#[test]
fn the_context_size_never_reaches_the_openrouter_request() {
    let runtime = runtime("budget-request");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Answer in one sentence."), json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(&runtime, &id, json!({"context_size": 32768}));
    let budgeted = freeze(&runtime, &id);
    assert!(budgeted.budget.is_some());
    let patch = SettingsPatch {
        connection_resets: vec!["context_size".to_owned()],
        ..Default::default()
    };
    update(&runtime, &id, patch);
    let unbudgeted = freeze(&runtime, &id);
    assert_eq!(unbudgeted.budget, None);
    assert_eq!(encode_request(&budgeted), encode_request(&unbudgeted));
}

#[test]
fn the_provider_list_decodes_slugs_and_names() {
    let providers: Vec<(String, String)> = decode_model_provider_list(&fixture("providers.json"))
        .into_iter()
        .map(|provider| (provider.id, provider.name))
        .collect();
    let named = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(
        providers,
        [
            named("atlas-cloud", "AtlasCloud"),
            named("chutes", "Chutes"),
            named("nameless", "nameless"),
        ]
    );
}

// Errors.

#[test]
fn each_provider_reads_its_error_message() {
    let openrouter = parse_error(ProviderKey::Openrouter);
    let koboldcpp = parse_error(ProviderKey::Koboldcpp);
    assert_eq!(
        openrouter(&decode(&fixture("error.json"))),
        "No endpoints found matching your data policy."
    );
    assert_eq!(
        koboldcpp(&decode(KOBOLDCPP_ERROR_BODY)),
        "Model failed to load."
    );
    assert_eq!(openrouter(&json!({})), "");
    assert_eq!(koboldcpp(&json!({})), "KoboldCPP returned an error.");
    assert_eq!(koboldcpp(&json!({"detail": "Not found."})), "Not found.");
    assert_eq!(koboldcpp(&json!({"error": "Busy."})), "Busy.");
    assert_eq!(openrouter(&json!({"error": "Denied."})), "Denied.");
    let raw = |message: Value, raw: &str| {
        openrouter(&json!({"error": {"message": message, "metadata": {"raw": raw}}}))
    };
    assert_eq!(
        raw(
            json!("Provider returned error"),
            r#"{"error":"Context too long."}"#
        ),
        "Provider returned error\nContext too long."
    );
    assert_eq!(
        raw(json!("Provider returned error"), "upstream exploded"),
        "Provider returned error\nupstream exploded"
    );
    assert_eq!(
        raw(Value::Null, r#"{"error":"Inner."}"#),
        r#"{"error":"Inner."}"#
    );
}

/// A backend answering every request with `status` and `body`.
fn rejecting(
    status: u16,
    body: &'static str,
) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync {
    move |_, _| (status, body.to_owned())
}

/// The message a send of the adapter's completion request fails with.
fn send_failure_message(runtime: &Runtime, adapter: &Adapter) -> String {
    let (request, _) = adapter
        .build_provider_request(RequestType::Completion, None, false)
        .unwrap();
    runtime.send_request(&request).unwrap_err().to_string()
}

#[test]
fn a_refused_send_reads_the_providers_error() {
    let runtime = runtime("error-send");
    stage(&runtime, json!({}));
    let error = static_fixture("error.json");
    let (port, _requests) = serve(rejecting(404, error));
    let config = loopback_openrouter_config(&runtime, port);
    let chat = loopback_openrouter_chat(&config, json!({"model": "test/model-1"}));
    let adapter = Adapter::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "No endpoints found matching your data policy."
    );
    let (port, _requests) = serve(rejecting(502, "upstream exploded"));
    let config = loopback_openrouter_config(&runtime, port);
    let adapter = Adapter::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "upstream exploded"
    );
    let (port, _requests) = serve(rejecting(503, KOBOLDCPP_ERROR_BODY));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.adapter(&id).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "Model failed to load."
    );
}

#[test]
fn a_failed_connection_test_reads_the_providers_error() {
    let runtime = runtime("error-connection-test");
    stage(&runtime, json!({}));
    let error = static_fixture("error.json");
    let (port, _requests) = serve(rejecting(404, error));
    let config = loopback_openrouter_config(&runtime, port);
    let chat = loopback_openrouter_chat(
        &config,
        json!({"model": "test/model-1", "api_key": "stub-key"}),
    );
    let adapter = Adapter::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        adapter.test_connection().unwrap_err().to_string(),
        "No endpoints found matching your data policy."
    );
    let (port, _requests) = serve(rejecting(503, KOBOLDCPP_ERROR_BODY));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "Model failed to load."
    );
}

#[test]
fn the_connection_test_needs_a_provider_and_a_subscriptions_api_key() {
    let runtime = runtime("connection-test-requirements");
    let id = runtime.create_chat(None);
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "Choose a connection provider first."
    );
    let id = openrouter_chat(&runtime, None, json!({}));
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "API key is required."
    );
}

#[test]
fn a_passing_connection_test_refreshes_the_context_size() {
    let runtime = runtime("connection-test-passes");
    stage(&runtime, json!({}));
    let (port, requests) = serve(|path, _| {
        if path.ends_with("true_max_context_length") {
            (200, r#"{"value":13312}"#.to_owned())
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    runtime.test_chat_connection(&id).unwrap();
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/extra/generate/stream",
            "/api/extra/true_max_context_length"
        ]
    );
    let chat = runtime.open_chat(&id).unwrap();
    let config = runtime.config();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
}

#[test]
fn the_connection_test_plans_without_a_budget() {
    let runtime = runtime("connection-test-no-preflight");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(fixed_counter(999_999));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate_long_transcript(&runtime, &id, 6);
    set_connection(&runtime, &id, json!({"context_size": 1030}));
    set_samplers(&runtime, &id, json!({"max_tokens": 1024}));
    let adapter = runtime.adapter(&id).unwrap();
    let planned = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert!(planned.is_err());
    let snapshot = adapter.connection_test_snapshot().unwrap();
    assert_eq!(snapshot.budget, None);
    assert!(!encode_request(&snapshot).is_empty());
}

// Overflow.

fn rejection(status: u16) -> TransportError {
    TransportError::RequestFailed {
        message: "Maximum context length exceeded.".to_owned(),
        status,
    }
}

#[test]
fn only_an_openrouter_400_for_a_routed_model_is_a_recoverable_overflow() {
    let runtime = runtime("overflow-recognition");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    assert!(recoverable_overflow(&rejection(400), &snapshot));
    assert!(!recoverable_overflow(&rejection(503), &snapshot));
    for pseudo in ["openrouter/auto", "openrouter/free"] {
        set_connection(&runtime, &id, json!({"model": pseudo}));
        assert!(!recoverable_overflow(
            &rejection(400),
            &freeze(&runtime, &id)
        ));
    }
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    add_user_turn(&runtime, &id, "Hello there.");
    assert!(!recoverable_overflow(
        &rejection(400),
        &freeze(&runtime, &id)
    ));
}

#[test]
fn a_recoverable_overflow_plans_again_within_one_margin_less() {
    let runtime = runtime("overflow-recovery");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.adapter(&id).unwrap();
    let (_, snapshot) = adapter
        .build_provider_request(RequestType::Completion, None, false)
        .unwrap();
    assert_eq!(snapshot.overflow_retry, None);
    let recovered = adapter
        .recover_overflow(&rejection(400), &snapshot, None)
        .unwrap();
    let (_, retry) = recovered.unwrap();
    assert_eq!(
        retry.overflow_retry.as_deref(),
        Some("Maximum context length exceeded.")
    );
    assert_eq!(retry.request_type, RequestType::Completion);
    assert_ne!(retry.id, snapshot.id);
    let refused = adapter
        .recover_overflow(&rejection(503), &snapshot, None)
        .unwrap();
    assert!(refused.is_none());
}

// Usage.

#[test]
fn openrouter_reasoning_is_not_counted_twice() {
    let runtime = runtime("usage-reasoning");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    message.content = "OK.".to_owned();
    message.completion_tokens = 142;
    message.reasoning_tokens = 30;
    let adapter = runtime.adapter(&id).unwrap();
    adapter
        .finalize_request(&mut message, 0, &snapshot)
        .unwrap();
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (112, 30)
    );
    message.completion_tokens = 142;
    adapter
        .finalize_request(&mut message, 30, &snapshot)
        .unwrap();
    assert_eq!(message.completion_tokens, 142);
}

#[test]
fn openrouter_usage_teaches_the_prompt_shapes_margin() {
    let runtime = runtime("usage-parity");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.adapter(&id).unwrap();
    let mut snapshot = freeze(&runtime, &id);
    assert_eq!(snapshot.budget.unwrap().margin, 500);
    snapshot.measured_count = Some(Estimate::measured(100, Method::Tokenizer));
    snapshot.backend_count = Some(112);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    adapter
        .finalize_request(&mut message, 0, &snapshot)
        .unwrap();
    assert_eq!(freeze(&runtime, &id).budget.unwrap().margin, 12);
}

#[test]
fn openrouter_usage_calibrates_the_envelope() {
    let runtime = runtime("usage-calibration");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({"model": LLAMA}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.adapter(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        let items: i64 = snapshot
            .plan
            .candidates
            .iter()
            .map(|item| item.estimate.value.unwrap())
            .sum();
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("DeepInfra".to_owned());
        adapter.finalize_request(&mut message, 0, snapshot).unwrap();
    };
    let mut two = freeze(&runtime, &id);
    assert!(
        two.plan
            .candidates
            .iter()
            .all(|item| item.estimate.method == Method::Tokenizer)
    );
    sample(&mut two, 20);
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    let mut four = freeze(&runtime, &id);
    sample(&mut four, 30);
    let adapter = runtime.adapter(&id).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    let overhead = adapter.estimate_overhead(&snapshot).unwrap();
    let values: Vec<(Option<i64>, Method)> = overhead
        .iter()
        .map(|(_, estimate)| (estimate.value, estimate.method))
        .collect();
    assert_eq!(
        values,
        [
            (Some(20), Method::Calibrated),
            (Some(10), Method::Calibrated)
        ]
    );
    let items: i64 = snapshot
        .plan
        .candidates
        .iter()
        .map(|item| item.estimate.value.unwrap())
        .sum();
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(items + 30, Method::Tokenizer))
    );
}

/// Sample `LLAMA`'s envelope as served by the provider `Alpha`, from a chat of its own: 20
/// tokens beyond the items of a two-message prompt and 30 beyond those of a four-message one,
/// a fixed 10 and 5 per message.
fn sample_alpha_envelope(runtime: &Runtime) {
    let id = openrouter_chat(runtime, Some("Be brief."), json!({"model": LLAMA}));
    add_user_turn(runtime, &id, "Hello there.");
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    let sample = |message: &mut ModelMessage, overhead: i64| {
        let mut snapshot = freeze(runtime, &id);
        let items: i64 = snapshot
            .plan
            .candidates
            .iter()
            .map(|item| item.estimate.value.unwrap())
            .sum();
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("Alpha".to_owned());
        let adapter = runtime.adapter(&id).unwrap();
        adapter.finalize_request(message, 0, &snapshot).unwrap();
    };
    sample(&mut message, 20);
    add_model_turn(runtime, &id, "Hi.");
    add_user_turn(runtime, &id, "How are you?");
    sample(&mut message, 30);
}

/// An OpenRouter chat on `LLAMA` pinned to the provider slug `alpha`, asking one question.
fn pinned_alpha_chat(runtime: &Runtime) -> String {
    let connection = json!({
        "model": LLAMA,
        "api_key": "stub-key",
        "context_size": 8192,
        "model_providers": ["alpha"],
    });
    let id = openrouter_chat(runtime, Some(SYSTEM_PROMPT), connection);
    add_user_turn(runtime, &id, "Hello there.");
    id
}

/// The overhead of the open chat `id`'s prompt as its adapter prices it.
fn priced_overhead(runtime: &Runtime, id: &str) -> Vec<(Overhead, Option<i64>, Method)> {
    let adapter = runtime.adapter(id).unwrap();
    let snapshot = freeze(runtime, id);
    let vocabularies = Vocabularies::new(shipped_tokenizers_dir());
    let estimator = Estimator {
        provider: &adapter,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator
        .build_prompt_estimate(&snapshot)
        .overhead
        .into_iter()
        .map(|(overhead, estimate)| (overhead, estimate.value, estimate.method))
        .collect()
}

#[test]
fn a_pinned_provider_slug_selects_the_fit_of_its_learned_name() {
    let runtime = runtime("calibration-pinned-slug");
    stage(&runtime, json!({}));
    let providers = r#"{"data":[{"slug":"alpha","name":"Alpha"}]}"#;
    let (port, _requests) = serve(move |_, _| (200, providers.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    runtime
        .list_model_providers(config.provider(ProviderKey::Openrouter))
        .unwrap();
    sample_alpha_envelope(&runtime);
    let id = pinned_alpha_chat(&runtime);
    assert_eq!(
        priced_overhead(&runtime, &id),
        [
            (Overhead::MessageEnvelope, Some(10), Method::Calibrated),
            (Overhead::RequestOverhead, Some(10), Method::Calibrated),
        ]
    );
}

#[test]
fn a_pinned_provider_slug_without_a_learned_name_prices_the_fixed_overhead() {
    let runtime = runtime("calibration-pinned-slug-unnamed");
    stage(&runtime, json!({}));
    sample_alpha_envelope(&runtime);
    let id = pinned_alpha_chat(&runtime);
    let overhead = priced_overhead(&runtime, &id);
    assert_eq!(overhead[0].0, Overhead::MessageEnvelope);
    assert_eq!(overhead[0].2, Method::FixedOverhead);
}

#[test]
fn koboldcpp_counts_the_generated_content_and_reasoning() {
    let runtime = runtime("usage-koboldcpp");
    let (port, _requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, None);
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    message.content = "Hi.".to_owned();
    message.reasoning = "Greet.".to_owned();
    runtime
        .adapter(&id)
        .unwrap()
        .finalize_request(&mut message, 0, &snapshot)
        .unwrap();
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (4, 7)
    );
}

// The backend's other endpoints.

#[test]
fn stopping_koboldcpp_signals_its_abort_endpoint() {
    let runtime = runtime("abort");
    let (port, requests) = serve(|_, _| (200, r#"{"success":true}"#.to_owned()));
    let id = koboldcpp_chat(&runtime, port, None);
    runtime.adapter(&id).unwrap().abort_generation();
    assert_eq!(
        received(&requests),
        [("/api/extra/abort".to_owned(), "{}".to_owned())]
    );
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    runtime.adapter(&id).unwrap().abort_generation();
}

#[test]
fn the_provider_names_the_model_it_serves() {
    let runtime = runtime("provider-model");
    let (port, _requests) = serve(|path, _| {
        assert_eq!(path, "/api/v1/model");
        (200, r#"{"result":"koboldcpp/stub-model"}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    let model = runtime.adapter(&id).unwrap().provider_model().unwrap();
    assert_eq!(model.as_deref(), Some("stub-model"));
    let id = openrouter_chat(&runtime, None, json!({}));
    let model = runtime.adapter(&id).unwrap().provider_model().unwrap();
    assert_eq!(model.as_deref(), Some("test/model-1"));
}

// Context size retrieval.

#[test]
fn koboldcpp_resolves_its_max_context_endpoint() {
    let runtime = runtime("retrieval-endpoint");
    let id = koboldcpp_chat(&runtime, 5001, None);
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(
        chat.endpoint_url(&runtime.config(), EndpointIntent::MaxContext)
            .unwrap()
            .as_deref(),
        Some("http://127.0.0.1:5001/api/extra/true_max_context_length")
    );
}

/// A koboldcpp backend reporting `body` for its context window.
fn max_context(body: &'static str) -> (u16, Receiver<(String, String)>) {
    serve(move |_, _| (200, body.to_owned()))
}

#[test]
fn koboldcpp_reads_the_launched_window() {
    let runtime = runtime("retrieval-koboldcpp");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(
        runtime.adapter(&id).unwrap().max_context_size(),
        Some(13312)
    );
}

fn context_lengths(body: &str) -> Vec<Option<i64>> {
    decode_model_list(body, &mut ModelSlugs::default())
        .into_iter()
        .map(|model| model.context_length)
        .collect()
}

#[test]
fn openrouter_prefers_the_top_providers_window() {
    assert_eq!(
        context_lengths(&fixture("models.json")),
        [Some(262144), Some(2000000), Some(8192)]
    );
}

#[test]
fn openrouter_reads_the_selected_models_window() {
    let runtime = runtime("retrieval-openrouter");
    let models = static_fixture("models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    let size = |connection: Value| {
        let chat = loopback_openrouter_chat(&config, connection);
        Adapter::new(&runtime, &chat, &config)
            .unwrap()
            .max_context_size()
    };
    assert_eq!(size(json!({"model": "test/model-1"})), Some(262144));
    assert_eq!(size(json!({"model": "openrouter/auto"})), Some(2000000));
    assert_eq!(size(json!({"model": "test/absent"})), None);
    assert_eq!(size(json!({})), None);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/models"; 3]);
}

/// The context size the connection of the open chat `id` has once the adapter updated it.
fn prefill(runtime: &Runtime, id: &str) -> Option<i64> {
    let config = runtime.config();
    let mut chat = runtime.open_chat(id).unwrap();
    let adapter = runtime.adapter(id).unwrap();
    update_chat_connection_context_size(&mut chat, &config, &adapter).unwrap();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    size.value.as_i64()
}

#[test]
fn the_reported_window_fills_the_context_size_as_the_connection_allows() {
    let runtime = runtime("retrieval-prefill");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(prefill(&runtime, &id), Some(13312));
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    assert_eq!(prefill(&runtime, &id), Some(4096));
    set_connection(&runtime, &id, json!({"context_size_auto_update": true}));
    assert_eq!(prefill(&runtime, &id), Some(13312));
    let (port, _requests) = max_context("not json at all");
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(prefill(&runtime, &id), None);
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    assert_eq!(prefill(&runtime, &id), Some(4096));
}

#[test]
fn a_generation_fills_a_missing_window_or_refuses_without_one() {
    let runtime = runtime("retrieval-ensure");
    let config = runtime.config();
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    let mut chat = runtime.open_chat(&id).unwrap();
    ensure_chat_context_size(&mut chat, &config, &runtime.adapter(&id).unwrap()).unwrap();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
    let (port, _requests) = max_context("not json at all");
    let id = koboldcpp_chat(&runtime, port, None);
    let mut chat = runtime.open_chat(&id).unwrap();
    let error = ensure_chat_context_size(&mut chat, &config, &runtime.adapter(&id).unwrap());
    assert!(error.unwrap_err().to_string().contains("context window"));
}

#[test]
fn opening_a_chat_fills_its_window() {
    let runtime = runtime("retrieval-open");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello.");
    runtime.close_chat(&id).unwrap();
    let events = runtime.stream_events();
    runtime.open_chat(&id).unwrap();
    refreshed(&events, &id);
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    let size = chat
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
}

// Koboldcpp's counts.

#[test]
fn koboldcpp_counts_each_item_less_its_empty_text_count_and_stamps_messages() {
    let runtime = runtime("counts-koboldcpp");
    stage(&runtime, json!({}));
    let (port, requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let message = add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let estimates: Vec<(Option<i64>, Method)> = snapshot
        .plan
        .candidates
        .iter()
        .map(|item| (item.estimate.value, item.estimate.method))
        .collect();
    let system = "Be brief.".chars().count() as i64;
    let user = "User:\nHello there.\n\n".chars().count() as i64;
    assert_eq!(
        estimates,
        [
            (Some(system), Method::TokenCount),
            (Some(user), Method::TokenCount)
        ]
    );
    let prompt = "Be brief.\n\nUser:\nHello there.\n\nAssistant:\n";
    let measured = prompt.chars().count() as i64 + 1;
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(measured, Method::TokenCount))
    );
    let chat = runtime.open_chat(&id).unwrap();
    let stamped = chat.find_message(&message).unwrap();
    assert_eq!(stamped.content_tokens().0, Some(12));
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    freeze(&runtime, &id);
    let recounted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert!(counted.contains(&"Hello there.".to_owned()));
    assert_eq!(recounted, [prompt]);
}

#[test]
fn koboldcpp_items_fall_back_to_estimates_when_the_backend_cannot_count() {
    let runtime = runtime("counts-koboldcpp-unreachable");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    assert!(
        snapshot
            .plan
            .candidates
            .iter()
            .all(|item| item.estimate.method == Method::ByteClasses)
    );
    assert_eq!(snapshot.measured_count, None);
}

#[test]
fn koboldcpp_recounts_and_restamps_a_stale_content_count() {
    let runtime = runtime("counts-koboldcpp-stale");
    stage(&runtime, json!({}));
    let (port, requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let user = add_user_turn(&runtime, &id, "Hello.");
    let model = add_model_turn(&runtime, &id, "A reply.");
    runtime
        .with_chat(&id, |chat| {
            let Message::Model(message) = &mut chat.turns[1].alternates[0] else {
                unreachable!("the second turn is the model's");
            };
            message.content_tokens = Some(7);
            message.content_hash = Some(hash_context_content("An old reply."));
        })
        .unwrap();
    let snapshot = freeze(&runtime, &id);
    let turns: Vec<Option<i64>> = snapshot
        .plan
        .candidates
        .iter()
        .filter(|item| item.source_message.is_some())
        .map(|item| item.estimate.value)
        .collect();
    let count = |text: &str| Some(text.chars().count() as i64);
    assert_eq!(
        turns,
        [
            count("User:\nHello.\n\n"),
            count("Assistant:\nA reply.\n\n")
        ]
    );
    let chat = runtime.open_chat(&id).unwrap();
    let stamp = |message_id: &str| {
        let (tokens, hash) = chat.find_message(message_id).unwrap().content_tokens();
        (tokens, hash.map(str::to_owned))
    };
    assert_eq!(
        stamp(&user),
        (Some(6), Some(hash_context_content("Hello.")))
    );
    assert_eq!(
        stamp(&model),
        (Some(8), Some(hash_context_content("A reply.")))
    );
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert_eq!(
        counted,
        [
            "",
            "Be brief.",
            "Hello.",
            "User:\n",
            "\n\n",
            "A reply.",
            "Assistant:\n",
            "Be brief.\n\nUser:\nHello.\n\nAssistant:\nA reply.\n\nAssistant:\n",
        ]
    );
}

#[test]
fn koboldcpp_content_counts_skip_empty_text_and_fail_to_none_after_the_offset() {
    let runtime = runtime("counts-koboldcpp-offset");
    let answered = AtomicUsize::new(0);
    let (port, requests) = serve(move |_, _| match answered.fetch_add(1, Ordering::SeqCst) {
        0 => (200, r#"{"value":2}"#.to_owned()),
        1 => (200, r#"{"value":9}"#.to_owned()),
        2 => (200, r#"{"value":12}"#.to_owned()),
        _ => (500, String::new()),
    });
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let adapter = runtime.adapter(&id).unwrap();
    assert_eq!(adapter.count_content_tokens(""), None);
    assert!(received(&requests).is_empty());
    assert_eq!(adapter.count_content_tokens("The road is long."), Some(7));
    assert_eq!(
        adapter.count_content_tokens("Beyond the village."),
        Some(10)
    );
    assert_eq!(
        adapter.count_content_tokens("After the well runs dry."),
        None
    );
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert_eq!(
        counted,
        [
            "",
            "The road is long.",
            "Beyond the village.",
            "After the well runs dry."
        ]
    );
}

// OpenRouter's counts and canonical slugs.

#[test]
fn the_model_list_resolves_aliases() {
    let mut slugs = ModelSlugs::default();
    let model = "mistralai/mistral-large";
    let openrouter = ProviderKey::Openrouter;
    assert_eq!(select_tokenizer_vocabulary(openrouter, model, &slugs), None);
    decode_model_list(&fixture("models-alias.json"), &mut slugs);
    assert_eq!(
        canonicalize_model_name(openrouter, model, &slugs),
        Some("mistral-large-2411")
    );
    assert_eq!(
        select_tokenizer_vocabulary(openrouter, model, &slugs),
        Some("mistral")
    );
}

#[test]
fn the_model_list_drops_unresolvable_aliases() {
    let mut slugs = ModelSlugs::default();
    let models = decode_model_list(&fixture("models-tilde-alias.json"), &mut slugs);
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["moonshotai/kimi-k3"]);
    let alias = "~moonshotai/kimi-latest";
    assert_eq!(
        select_tokenizer_vocabulary(ProviderKey::Openrouter, alias, &slugs),
        None
    );
}

#[test]
fn listing_openrouter_models_records_their_slugs_for_counting() {
    let runtime = runtime("counts-openrouter-slugs");
    stage(&runtime, json!({}));
    let models = static_fixture("models-alias.json");
    let (port, _requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    let chat = loopback_openrouter_chat(&config, json!({"model": "mistralai/mistral-large"}));
    let adapter = Adapter::new(&runtime, &chat, &config).unwrap();
    let before = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert_eq!(before.unwrap().measured_count, None);
    let models = adapter.list_models().unwrap();
    assert_eq!(models[0].name, "Mistral Large");
    let after = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert_eq!(
        after.unwrap().measured_count.unwrap().method,
        Method::Tokenizer
    );
}

#[test]
fn openrouter_counts_render_the_proxy_template() {
    let runtime = runtime("counts-openrouter-proxy");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    add_user_turn(&runtime, &id, "Hello.");
    assert_eq!(
        render_proxy_prompt(&freeze(&runtime, &id)),
        format!(
            "<|im_start|>system\n{SYSTEM_PROMPT}<|im_end|>\n<|im_start|>user\nHello.<|im_end|>\n\
             <|im_start|>assistant\n"
        )
    );
}

#[test]
fn openrouter_counts_through_the_selected_vocabulary() {
    let runtime = runtime("counts-openrouter-vocabulary");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({"model": LLAMA}));
    populate_standard_transcript(&runtime, &id);
    let snapshot = freeze(&runtime, &id);
    let vocabulary = runtime.vocabulary("llama3").unwrap();
    let count = vocabulary.count(&render_proxy_prompt(&snapshot)).unwrap() as i64;
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(count, Method::Tokenizer))
    );
    set_connection(&runtime, &id, json!({"model": "anthropic/claude-sonnet-5"}));
    assert_eq!(freeze(&runtime, &id).measured_count, None);
}

// Model and provider listings.

#[test]
fn openrouter_lists_its_models() {
    let runtime = runtime("listing-openrouter");
    let models = static_fixture("models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    let chat = loopback_openrouter_chat(&config, json!({"api_key": "stub-key"}));
    let adapter = Adapter::new(&runtime, &chat, &config).unwrap();
    let names: Vec<String> = adapter
        .list_models()
        .unwrap()
        .into_iter()
        .map(|model| model.name)
        .collect();
    assert_eq!(names, ["Model One", "Auto Router", "Model Three"]);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/models"]);
}

#[test]
fn openrouter_lists_its_model_providers_without_a_chat_and_records_their_names() {
    let runtime = runtime("listing-model-providers");
    stage(&runtime, json!({}));
    let providers = static_fixture("providers.json");
    let reply = [
        r#"data: {"choices":[{"delta":{"content":"OK."},"finish_reason":"stop"}]}"#,
        "",
        "data: [DONE]",
        "",
        "",
    ]
    .join("\n");
    let (port, requests) = serve(move |path, _| match path {
        "/api/v1/providers" => (200, providers.to_owned()),
        _ => (200, reply.clone()),
    });
    let config = loopback_openrouter_config(&runtime, port);
    let listed: Vec<(String, String)> = runtime
        .list_model_providers(config.provider(ProviderKey::Openrouter))
        .unwrap()
        .into_iter()
        .map(|provider| (provider.id, provider.name))
        .collect();
    let named = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(
        listed,
        [
            named("atlas-cloud", "AtlasCloud"),
            named("chutes", "Chutes"),
            named("nameless", "nameless"),
        ]
    );
    let routed =
        json!({"api_key": "stub-key", "context_size": 8192, "model_providers": ["chutes"]});
    let id = openrouter_chat(&runtime, None, routed);
    let generation = runtime.prepare_chat_send(&id, "Hello there.").unwrap();
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    Adapter::new(&runtime, &chat, &config)
        .unwrap()
        .stream(generation);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/providers", "/api/v1/chat/completions"]);
}

#[test]
fn koboldcpp_lists_no_models_or_model_providers() {
    let runtime = runtime("listing-koboldcpp");
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    let adapter = runtime.adapter(&id).unwrap();
    assert_eq!(
        adapter.list_models().unwrap_err().to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
    let config = runtime.config();
    assert_eq!(
        runtime
            .list_model_providers(config.provider(ProviderKey::Koboldcpp))
            .unwrap_err()
            .to_string(),
        "Model providers are not available for provider \"KoboldCPP\"."
    );
}

#[test]
fn a_library_connection_lists_its_models_with_its_values_applied() {
    let runtime = runtime("listing-library");
    assert_eq!(
        runtime
            .list_library_connection_models(None, &Map::new())
            .unwrap_err()
            .to_string(),
        "Choose a connection provider first."
    );
    let values = map(json!({"provider": "koboldcpp"}));
    assert_eq!(
        runtime
            .list_library_connection_models(None, &values)
            .unwrap_err()
            .to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    let name = runtime
        .save_library_object(Kind::Connection, None, "Local", &values)
        .unwrap();
    assert_eq!(
        runtime
            .list_library_connection_models(Some(&name), &Map::new())
            .unwrap_err()
            .to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
}

#[test]
fn only_openrouter_connections_hold_the_routing_fields() {
    let config = Config::default();
    for key in [
        "model_providers",
        "model_quantizations",
        "allow_fallback_providers",
    ] {
        assert!(!ConnectionPreset::is_universal_field(key));
        assert!(ConnectionPreset::persists(
            key,
            config.provider(ProviderKey::Openrouter)
        ));
        assert!(!ConnectionPreset::persists(
            key,
            config.provider(ProviderKey::Koboldcpp)
        ));
    }
    assert!(ConnectionPreset::is_universal_field("context_size"));
}

#[test]
fn a_connection_preset_keeps_its_routing() {
    let runtime = runtime("routing-preset");
    let values = map(json!({
        "provider": "openrouter",
        "protocol": "chat_completions",
        "model_providers": ["chutes"],
        "allow_fallback_providers": false,
    }));
    let name = runtime
        .save_library_object(Kind::Connection, None, "Routing preset", &values)
        .unwrap();
    let config = runtime.config();
    let preset = config
        .connection_presets
        .iter()
        .find(|preset| preset.name == name)
        .unwrap();
    assert_eq!(preset.model_providers, ["chutes"]);
    assert!(!preset.allow_fallback_providers);
}

#[test]
fn a_chat_closed_while_its_metadata_is_fetched_learns_nothing() {
    let runtime = Arc::new(runtime("retrieval-closed"));
    let chat_id: Arc<std::sync::OnceLock<String>> = Arc::default();
    let (closer, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let (port, _requests) = serve(move |_, _| {
        closer.close_chat(id_cell.get().unwrap()).unwrap();
        (200, r#"{"value":13312}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    chat_id.set(id.clone()).unwrap();
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    assert!(runtime.with_chat(&id, |_| ()).is_err());
    let state = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("provider/retrieval-closed/data/chats")
        .join(&id)
        .join("state.json");
    assert!(!fs::read_to_string(state).unwrap().contains("context_size"));
}

#[test]
fn a_chat_closed_and_reopened_while_its_metadata_is_fetched_learns_nothing() {
    let runtime = Arc::new(runtime("retrieval-reopened"));
    let chat_id: Arc<std::sync::OnceLock<String>> = Arc::default();
    let fetches = AtomicUsize::new(0);
    let (reopener, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let (port, _requests) = serve(move |_, _| {
        if fetches.fetch_add(1, Ordering::SeqCst) > 0 {
            return (200, r#"{"value":8192}"#.to_owned());
        }
        let id = id_cell.get().unwrap();
        reopener.close_chat(id).unwrap();
        reopener.open_chat(id).unwrap();
        (200, r#"{"value":13312}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    chat_id.set(id.clone()).unwrap();
    let mark = logs::mark();
    let events = runtime.stream_events();
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    refreshed(&events, &id);
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    let size = chat
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(8192));
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1);
    assert!(reports[0].starts_with("WARN "));
    assert!(reports[0].contains("learned nothing"));
}

// Inspection.

/// A koboldcpp token counter answering `count` for any text but empty text, which it refuses.
fn fixed_counter(count: i64) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static {
    move |path, body| {
        if !path.ends_with("tokencount") || counted_prompt(body).is_empty() {
            return (500, String::new());
        }
        (200, json!({"value": count}).to_string())
    }
}

fn set_samplers(runtime: &Runtime, id: &str, values: Value) {
    let patch = SettingsPatch {
        sampler_overrides: map(values),
        ..Default::default()
    };
    update(runtime, id, patch);
}

fn inspect(runtime: &Runtime, id: &str) -> Value {
    decode(&runtime.inspect_chat_send(id, "").unwrap())
}

/// The value of the budget row `key` of an inspection.
fn budget_value(inspection: &Value, key: &str) -> i64 {
    let rows = inspection["budget"]["rows"].as_array().unwrap();
    let row = rows.iter().find(|row| row["key"] == key).unwrap();
    row["value"].as_i64().unwrap()
}

#[test]
fn inspecting_a_send_shows_its_formatted_content_and_changes_nothing() {
    let runtime = runtime("inspect-send");
    stage(&runtime, json!({}));
    let values = map(json!({"rows": [{"section": "system_prompt"}], "trim_spaces": true}));
    runtime
        .save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values)
        .unwrap();
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    let before = runtime.open_chat(&id).unwrap();
    let inspection = decode(&runtime.inspect_chat_send(&id, "  And then?  ").unwrap());
    let artifact = inspection["artifact"].as_str().unwrap();
    assert!(artifact.ends_with("User:\nAnd then?\n\nAssistant:\n"));
    let items = &inspection["tree"]["children"][0]["children"];
    assert_eq!(items.as_array().unwrap().len(), 6);
    assert_eq!(runtime.open_chat(&id).unwrap(), before);
    let chat_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("provider/inspect-send/data/chats")
        .join(&id);
    assert!(!Store::new(&chat_dir).dir().exists());
    assert_eq!(
        runtime.inspect_chat_send(&id, "   ").unwrap(),
        runtime.inspect_chat_send(&id, "").unwrap()
    );
}

#[test]
fn inspecting_a_continue_leaves_the_message_open() {
    let runtime = runtime("inspect-continue");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    let tail = tail_turn_id(&runtime, &id);
    let inspection = decode(&runtime.inspect_chat_continue(&id, &tail).unwrap());
    let artifact = inspection["artifact"].as_str().unwrap();
    assert!(artifact.ends_with("Its first customer was the sunrise itself."));
    let names: Vec<&Value> = inspection["tree"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| &node["name"])
        .collect();
    assert_eq!(names, ["items", "story_string", "filler_message"]);
    let first = runtime.open_chat(&id).unwrap().turns[0].id.clone();
    let error = runtime.inspect_chat_continue(&id, &first).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Only the newest message can be continued."
    );
}

#[test]
fn inspecting_refuses_as_generating_does() {
    let runtime = runtime("inspect-refusals");
    stage(&runtime, json!({}));
    let bare = runtime.create_chat(None);
    let error = runtime.inspect_chat_send(&bare, "Hello.").unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate_standard_transcript(&runtime, &id);
    let tail = tail_turn_id(&runtime, &id);
    let error = runtime.inspect_chat_continue(&id, &tail).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Continuing a message requires a text-completions connection."
    );
    runtime
        .with_chat(&id, |chat| chat.streaming = true)
        .unwrap();
    let error = runtime.inspect_chat_swipe(&id, &tail).unwrap_err();
    assert_eq!(error.to_string(), "Streaming in progress.");
}

#[test]
fn an_impossible_window_inspects_as_over_budget() {
    let runtime = runtime("inspect-impossible-window");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(
        &runtime,
        closed_port(),
        Some("You are a concise storyteller."),
    );
    add_user_turn(&runtime, &id, "Hello there.");
    set_connection(&runtime, &id, json!({"context_size": 100}));
    set_samplers(&runtime, &id, json!({"max_tokens": 256}));
    let inspection = inspect(&runtime, &id);
    assert_eq!(inspection["budget"]["over"], true);
    assert_eq!(budget_value(&inspection, "effective"), -156);
    assert!(budget_value(&inspection, "remaining") < 0);
    assert_eq!(inspection["budget"]["used"], inspection["tree"]["total"]);
}

#[test]
fn a_measured_count_reaches_the_inspection() {
    let runtime = runtime("inspect-measured");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(fixed_counter(1234));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    let count = inspect(&runtime, &id)["count"].clone();
    assert_eq!(
        count,
        json!({"unit": "tokens", "value": 1234, "method": "token_count", "confidence": 1.0})
    );
}

#[test]
fn the_count_is_null_when_the_backend_is_unreachable() {
    let runtime = runtime("inspect-unreachable");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    let inspection = inspect(&runtime, &id);
    assert!(inspection["count"].is_null());
    assert!(inspection["tree"]["total"].as_i64().unwrap() > 0);
}

#[test]
fn the_count_is_absent_on_the_estimate_path() {
    let runtime = runtime("inspect-estimate-path");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate_standard_transcript(&runtime, &id);
    assert!(inspect(&runtime, &id)["count"].is_null());
}

#[test]
fn the_count_supersedes_the_estimate_as_used() {
    let runtime = runtime("inspect-count-used");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate_standard_transcript(&runtime, &id);
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    let estimated = inspect(&runtime, &id);
    assert_eq!(estimated["budget"]["used"], estimated["tree"]["total"]);
    let (port, _requests) = serve(fixed_counter(1234));
    set_connection(&runtime, &id, json!({"port": port}));
    let measured = inspect(&runtime, &id);
    assert_eq!(measured["budget"]["used"], 1234);
    assert_eq!(budget_value(&measured, "remaining"), 4096 - 1024 - 1234);
}
