use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ashyo::chat::{Chat, Message, ModelMessage, Role, Turn};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::context::{Method, ProviderCounts, RequestType, Store};
use ashyo::provider::{codex, koboldcpp, openrouter};
use ashyo::runtime::{Connection, Error, Generation, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::view::TurnView;
use serde_json::{Value, json};

#[path = "support/codex.rs"]
mod codex_support;
#[path = "support/http.rs"]
mod http;
#[path = "support/json.rs"]
mod json;
#[path = "support/log.rs"]
mod logs;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/staging.rs"]
mod staging;
#[path = "support/transcript.rs"]
mod transcript;

use http::{Answer, closed_port, events, serve, serve_whole};
use json::map;
use scratch::runtime;
use staging::{
    KOBOLDCPP_ERROR_BODY, LLAMA, STUB_ACCOUNT, STUB_KEY, add_model_turn, add_turn, add_user_turn,
    fixture, loopback_openrouter_config, populate, set_connection, stage_account, stage_instruct,
    stage_stub_account, wait_refreshed,
};
use transcript::populate_standard_transcript;

fn read_record(name: &str, chat_id: &str, message_id: &str) -> Option<Value> {
    let store = Store::new(&scratch::chats_dir(name).join(chat_id));
    store.read_record(message_id).unwrap()
}

fn itemize(runtime: &Runtime, chat_id: &str, message_id: &str) -> Value {
    let payload = runtime
        .read_message_itemization(chat_id, message_id)
        .unwrap();
    serde_json::from_str(&payload).unwrap()
}

// A loopback backend.

/// Waits for the request, which the runtime sends off the caller's thread.
fn asked_to_abort(requests: &Receiver<(String, String)>) -> bool {
    while let Ok((path, _)) = requests.recv_timeout(std::time::Duration::from_secs(10)) {
        if path == "/api/extra/abort" {
            return true;
        }
    }
    false
}

/// Waits for what its connection reports to be refreshed.
fn open_refreshed(runtime: &Runtime, id: &str) {
    let events = runtime.stream_events();
    runtime.open_chat(id).unwrap();
    wait_refreshed(&events, id);
}

fn paths(requests: &Receiver<(String, String)>) -> Vec<String> {
    requests.try_iter().map(|(path, _)| path).collect()
}

fn koboldcpp_stream(tokens: &[&str]) -> Vec<String> {
    let mut chunks: Vec<String> = tokens
        .iter()
        .map(|token| format!("data: {}\n\n", json!({"token": token})))
        .collect();
    chunks.push("data: {}\n\n".to_owned());
    chunks
}

/// Serves `stub-model`, counting one token per character plus one for any text.
fn koboldcpp(
    generate: impl Fn() -> Answer + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>) {
    serve(move |path, body| match path {
        "/api/v1/model" => Answer::Body(200, r#"{"result":"koboldcpp/stub-model"}"#.to_owned()),
        "/api/extra/tokencount" => {
            let body: Value = serde_json::from_str(body).unwrap();
            let count = body["prompt"].as_str().unwrap().chars().count() + 1;
            Answer::Body(200, json!({"value": count}).to_string())
        }
        "/api/extra/abort" => Answer::Body(200, r#"{"success":true}"#.to_owned()),
        "/api/extra/true_max_context_length" => Answer::Body(200, r#"{"value":13312}"#.to_owned()),
        _ => generate(),
    })
}

fn koboldcpp_tokens(tokens: &'static [&'static str]) -> (u16, Receiver<(String, String)>) {
    koboldcpp(move || events(koboldcpp_stream(tokens)))
}

/// The usage, provider, and model are reported when given.
fn openrouter_stream(content: &str, usage: Option<Value>, provider: Option<&str>) -> Vec<String> {
    openrouter_served(content, usage, provider, None)
}

fn openrouter_served(
    content: &str,
    usage: Option<Value>,
    provider: Option<&str>,
    model: Option<&str>,
) -> Vec<String> {
    let mut event = map(json!({
        "choices": [{"delta": {"content": content}, "finish_reason": "stop"}],
    }));
    if let Some(usage) = usage {
        event.insert("usage".to_owned(), usage);
    }
    if let Some(provider) = provider {
        event.insert("provider".to_owned(), json!(provider));
    }
    if let Some(model) = model {
        event.insert("model".to_owned(), json!(model));
    }
    vec![
        format!("data: {}\n\n", Value::Object(event)),
        "data: [DONE]\n\n".to_owned(),
    ]
}

/// Answers each completion with what `generate` answers for the call's number, from 1.
fn openrouter(
    generate: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let providers = fixture("providers.json");
    let (port, requests) = serve(move |path, _| match path {
        "/api/v1/providers" => Answer::Body(200, providers.clone()),
        _ => generate(counted.fetch_add(1, Ordering::SeqCst) + 1),
    });
    (port, requests, calls)
}

// Staging.

fn stage_context(runtime: &Runtime, values: Value) {
    runtime
        .save_library_object(
            Kind::ContextTemplate,
            Some("Default"),
            "Default",
            &map(values),
        )
        .unwrap();
}

fn stage(runtime: &Runtime) {
    stage_instruct(runtime, json!({}));
    let values = json!({
        "rows": [{"section": "system_prompt"}],
        "trim_spaces": false,
        "names_as_stop_strings": false,
    });
    stage_context(runtime, values);
}

/// The system prompt is "Be brief."; `connection` overrides its connection.
fn open_chat(runtime: &Runtime, provider: ProviderKey, connection: Value) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(provider)),
        system_prompt: Some(Some("Be brief.".to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(runtime, &id, connection);
    id
}

/// Context size 8192, reaching its backend on the loopback `port`.
fn koboldcpp_chat(runtime: &Runtime, port: u16) -> String {
    let connection = json!({"address": "127.0.0.1", "port": port, "context_size": 8192});
    open_chat(runtime, koboldcpp::KEY, connection)
}

/// Context size 8192; `connection` further overrides its connection. On OpenRouter's account
/// [`STUB_ACCOUNT`], holding [`STUB_KEY`].
fn openrouter_chat(runtime: &Runtime, model: &str, connection: Value) -> String {
    stage_stub_account(runtime);
    let mut values = map(json!({"model": model, "account": STUB_ACCOUNT, "context_size": 8192}));
    values.extend(map(connection));
    open_chat(runtime, openrouter::KEY, Value::Object(values))
}

// Driving generations.

fn chat(runtime: &Runtime, id: &str) -> Chat {
    runtime.with_chat(id, |chat| chat.clone()).unwrap()
}

fn tail_turn(runtime: &Runtime, id: &str) -> Turn {
    chat(runtime, id).turns.last().unwrap().clone()
}

/// The active message of the tail turn, a model message.
fn tail_model_message(runtime: &Runtime, id: &str) -> ModelMessage {
    match tail_turn(runtime, id).active() {
        Some(Message::Model(message)) => message.clone(),
        message => panic!("not a model message: {message:?}"),
    }
}

fn run(runtime: &Runtime, generation: Generation) -> Vec<StreamEvent> {
    let events = runtime.stream_events();
    runtime.stream(generation);
    events.try_iter().collect()
}

/// Returns every event, the sent turn's among them.
fn send(runtime: &Runtime, id: &str, content: &str) -> Vec<StreamEvent> {
    let events = runtime.stream_events();
    runtime.stream(runtime.prepare_chat_send(id, content).unwrap());
    events.try_iter().collect()
}

/// Sends "Hello there." reaching the backend on the loopback `port`.
fn send_openrouter(runtime: &Runtime, id: &str, port: u16) -> Vec<StreamEvent> {
    let config = loopback_openrouter_config(runtime, port);
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, "Hello there.").unwrap();
    Connection::new(runtime, &chat(runtime, id), &config)
        .unwrap()
        .stream(generation);
    events.try_iter().collect()
}

/// The failure must be the only terminal event.
fn failure(events: &[StreamEvent]) -> String {
    match events {
        [.., StreamEvent::Failed { error, .. }] => error.to_string(),
        events => panic!("no failure: {events:?}"),
    }
}

fn deltas(events: &[StreamEvent]) -> Vec<(&str, &str)> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Delta {
                content, reasoning, ..
            } => Some((content.as_str(), reasoning.as_str())),
            _ => None,
        })
        .collect()
}

/// A delta carries the id of its turn.
fn sequence(events: &[StreamEvent]) -> Vec<(&'static str, &str)> {
    events
        .iter()
        .map(|event| match event {
            StreamEvent::Start { turn, .. } => ("start", turn.id.as_str()),
            StreamEvent::Append { turn, .. } => ("append", turn.id.as_str()),
            StreamEvent::Update { turn, .. } => ("update", turn.id.as_str()),
            StreamEvent::Delta { turn_id, .. } => ("delta", turn_id.as_str()),
            StreamEvent::Finished { turn, .. } => ("finished", turn.id.as_str()),
            StreamEvent::Stopped { turn, .. } => ("stopped", turn.id.as_str()),
            StreamEvent::Discarded { turn, .. } => (
                "discarded",
                turn.as_ref().map_or("", |turn| turn.id.as_str()),
            ),
            StreamEvent::Failed { .. } => ("failed", ""),
            event => panic!("not a generation's event: {event:?}"),
        })
        .collect()
}

fn turn_of<'a>(events: &'a [StreamEvent], index: usize, name: &str) -> &'a TurnView {
    match (&events[index], name) {
        (StreamEvent::Start { turn, .. }, "start")
        | (StreamEvent::Append { turn, .. }, "append")
        | (StreamEvent::Update { turn, .. }, "update")
        | (StreamEvent::Finished { turn, .. }, "finished")
        | (StreamEvent::Stopped { turn, .. }, "stopped")
        | (
            StreamEvent::Discarded {
                turn: Some(turn), ..
            },
            "discarded",
        ) => turn,
        (event, _) => panic!("not {name}: {event:?}"),
    }
}

fn turn_ids(runtime: &Runtime, id: &str) -> Vec<String> {
    chat(runtime, id)
        .turns
        .into_iter()
        .map(|turn| turn.id)
        .collect()
}

/// Must be the last event.
fn outcome(events: &[StreamEvent]) -> &StreamEvent {
    let last = events.last().expect("a terminal event");
    assert!(!matches!(last, StreamEvent::Delta { .. }), "{events:?}");
    last
}

fn assert_idle(runtime: &Runtime, id: &str) {
    let chat = chat(runtime, id);
    assert!(!chat.streaming);
    assert!(chat.active_request.is_none());
}

// Sending.

#[test]
fn a_send_streams_a_reply_into_a_new_turn_and_finalizes_it() {
    let name = "send";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, requests) = koboldcpp_tokens(&["Hello", " there."]);
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hi.");
    assert_eq!(deltas(&events), [("Hello", ""), (" there.", "")]);
    let chat = chat(&runtime, &id);
    let turn = chat.turns.last().unwrap();
    match outcome(&events) {
        StreamEvent::Finished {
            chat_id,
            turn: finished,
        } => {
            assert_eq!(chat_id, &id);
            assert_eq!(finished, &runtime.turn_view(&id, &turn.id).unwrap());
        }
        event => panic!("{event:?}"),
    }
    assert!(events.iter().all(|event| match event {
        StreamEvent::Delta {
            chat_id, turn_id, ..
        } => (chat_id, turn_id) == (&id, &turn.id),
        _ => true,
    }));
    assert_eq!(chat.item_count(), 2);
    let Message::Human(sent) = &chat.turns[0].alternates[0] else {
        panic!("the sent message is a human message");
    };
    assert_eq!(sent.content, "Hi.");
    assert_eq!(sent.content_tokens, Some(3));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Hello there.");
    assert_eq!(message.role, Role::Assistant);
    assert_eq!(
        message.participant,
        chat.state.participants.character.preset
    );
    assert_eq!(message.provider.as_deref(), Some("KoboldCPP"));
    assert_eq!(message.model.as_deref(), Some("stub-model"));
    assert_eq!(message.completion_tokens, 13);
    assert_eq!(message.content_tokens, Some(12));
    assert!(message.content_hash.is_some());
    assert_eq!(
        (message.reasoning_tokens, message.reasoning_hash),
        (0, None)
    );
    assert!(message.reply_received_time.is_some());
    assert!(message.content_duration >= 0.0);
    assert_eq!(message.finish_reason, None);
    assert_idle(&runtime, &id);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["request_type"], "completion");
    assert_eq!(record["turn_id"], json!(turn.id));
    let streamed = paths(&requests);
    assert!(streamed.contains(&"/api/extra/generate/stream".to_owned()));
    assert!(!streamed.contains(&"/api/extra/true_max_context_length".to_owned()));
}

#[test]
fn a_send_emits_its_turn_events_in_order() {
    let runtime = runtime("send-events");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Hello", " there."]);
    let id = koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let events = send(&runtime, &id, "Hi.");
    let ids = turn_ids(&runtime, &id);
    let [earlier @ .., sent, reply] = &ids[..] else {
        panic!("a sent turn and a reply");
    };
    let mut expected = vec![("append", sent), ("update", sent), ("start", reply)];
    expected.extend(earlier.iter().map(|turn| ("update", turn)));
    expected.extend([("delta", reply), ("delta", reply), ("finished", reply)]);
    let expected: Vec<(&str, &str)> = (expected.into_iter())
        .map(|(name, id)| (name, id.as_str()))
        .collect();
    assert_eq!(sequence(&events), expected);
    let appended = turn_of(&events, 0, "append");
    assert_eq!(appended.index, 4);
    let message = appended.message.as_ref().unwrap();
    assert_eq!(
        (message.content.as_str(), message.content_tokens),
        ("Hi.", None)
    );
    let counted = turn_of(&events, 1, "update");
    assert_eq!(counted.message.as_ref().unwrap().content_tokens, Some(3));
    let started = turn_of(&events, 2, "start");
    assert_eq!((started.index, started.message_count), (5, 1));
    let message = started.message.as_ref().unwrap();
    assert_eq!(message.content, "");
    let model = message.model.as_ref().unwrap();
    assert_eq!(model.provider.as_deref(), Some("KoboldCPP"));
    assert_eq!(model.model.as_deref(), Some("stub-model"));
    for (index, turn) in earlier.iter().enumerate() {
        let updated = turn_of(&events, 3 + index, "update");
        assert_eq!(updated, &runtime.turn_view(&id, turn).unwrap());
        assert!(updated.message.as_ref().unwrap().content_tokens.is_some());
    }
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, reply).unwrap());
    assert_eq!(finished.message.as_ref().unwrap().content, "Hello there.");
}

#[test]
fn a_send_formats_the_sent_content_and_the_reply() {
    let runtime = runtime("send-formatting");
    stage(&runtime);
    let values = json!({
        "normalize_whitespace": true,
        "trim_spaces": true,
        "trim_incomplete_sentences": true,
    });
    stage_context(&runtime, values);
    let (port, _requests) = koboldcpp_tokens(&["All done. And th", "en"]);
    let id = koboldcpp_chat(&runtime, port);
    send(&runtime, &id, "  first\n\n\n\nsecond  ");
    let chat = chat(&runtime, &id);
    assert_eq!(chat.turns[0].alternates[0].content(), "first\n\nsecond");
    assert_eq!(tail_model_message(&runtime, &id).content, "All done.");
}

#[test]
fn a_send_with_nothing_to_send_replies_to_the_transcript() {
    let runtime = runtime("send-empty");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Go on."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let events = send(&runtime, &id, "");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let chat = chat(&runtime, &id);
    assert_eq!(chat.item_count(), 2);
    assert_eq!(chat.turns[1].alternates[0].content(), "Go on.");
}

#[test]
fn a_send_needs_a_provider() {
    let runtime = runtime("send-no-provider");
    let id = runtime.create_chat(None);
    let error = runtime.prepare_chat_send(&id, "Hi.").unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    assert_eq!(chat(&runtime, &id).item_count(), 0);
}

#[test]
fn an_empty_reply_is_discarded() {
    let runtime = runtime("discard");
    stage(&runtime);
    let (port, _requests) = koboldcpp(|| events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert!(deltas(&events).is_empty());
    assert!(
        matches!(outcome(&events), StreamEvent::Discarded { chat_id, turn: None } if *chat_id == id)
    );
    let sent = tail_turn(&runtime, &id).id;
    let reply = turn_of(&events, 2, "start").id.clone();
    assert_eq!(
        sequence(&events),
        [
            ("append", sent.as_str()),
            ("update", sent.as_str()),
            ("start", reply.as_str()),
            ("discarded", "")
        ]
    );
    assert_eq!(chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn a_temporary_chat_records_nothing() {
    let name = "temporary";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        system_prompt: Some(Some("Temporary.".to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(
        &runtime,
        &id,
        json!({"address": "127.0.0.1", "port": port, "context_size": 8192}),
    );
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(read_record(name, &id, &message.id), None);
    let payload = itemize(&runtime, &id, &message.id);
    assert_eq!(payload["status"], "in_memory");
    assert_eq!(payload["turn_id"], tail_turn(&runtime, &id).id.as_str());
    assert!(
        payload["artifact"]
            .as_str()
            .unwrap()
            .contains("Hello there.")
    );
    assert_eq!(payload["items"].as_array().unwrap().len(), 2);
}

#[test]
fn a_generated_prompt_is_held_for_the_session_behind_its_record() {
    let name = "held-snapshot";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let message = tail_model_message(&runtime, &id);
    assert!(
        chat(&runtime, &id)
            .prompt_snapshots
            .contains_key(&message.id)
    );
    assert_eq!(itemize(&runtime, &id, &message.id)["status"], "recorded");
    let record = read_record(name, &id, &message.id).unwrap();
    let store = Store::new(&scratch::chats_dir(name).join(&id));
    store
        .delete_blob(record["inputs_hash"].as_str().unwrap())
        .unwrap();
    let payload = itemize(&runtime, &id, &message.id);
    assert_eq!(payload["status"], "in_memory");
    assert!(
        payload["artifact"]
            .as_str()
            .unwrap()
            .contains("Hello there.")
    );
    runtime.close_chat(&id).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(itemize(&runtime, &id, &message.id)["status"], "unavailable");
}

#[test]
fn the_context_usage_is_the_last_prompts_total_over_the_context_size() {
    let runtime = runtime("context-usage");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = runtime.create_chat(None);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, None));
    let id = koboldcpp_chat(&runtime, port);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, Some(8192)));
    send(&runtime, &id, "Hello there.");
    let first = tail_model_message(&runtime, &id);
    let total = |message: &str| itemize(&runtime, &id, message)["overview"]["total"].as_i64();
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (total(&first.id), Some(8192)));
    send(&runtime, &id, "And again, at more length than before.");
    let second = tail_model_message(&runtime, &id);
    assert!(total(&second.id) > total(&first.id));
    let before = runtime.context_usage(&id).unwrap();
    assert_eq!(before.used, total(&second.id));
    runtime.close_chat(&id).unwrap();
    assert!(runtime.context_usage(&id).is_err());
    runtime.open_chat(&id).unwrap();
    assert!(chat(&runtime, &id).prompt_snapshots.is_empty());
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        before,
        "a reopened chat reads its last prompt back from its records"
    );
    let store = Store::new(&scratch::chats_dir("context-usage").join(&id));
    for message in [&first.id, &second.id] {
        fs::write(store.record_file(message), "not a record").unwrap();
    }
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        before,
        "the total is held from the load, the records not read again"
    );
}

// Reasoning.

#[test]
fn reasoning_is_split_from_the_content_across_chunks_and_both_are_timed() {
    let runtime = runtime("reasoning");
    stage(&runtime);
    stage_instruct(
        &runtime,
        json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}),
    );
    let chunks = koboldcpp_stream(&["<thi", "nk>Plan", " it.</th", "ink>Answer."]);
    let delay = Duration::from_millis(150);
    let (port, _requests) = koboldcpp(move || {
        let chunks = chunks.iter().map(|chunk| (delay, chunk.clone()));
        Answer::Events(chunks.collect(), Duration::ZERO)
    });
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(
        deltas(&events),
        [("", "Plan"), ("", " it."), ("Answer.", "")]
    );
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Answer.");
    assert_eq!(message.reasoning, "Plan it.");
    assert_eq!(message.reasoning_tokens, 9);
    assert!(message.reasoning_hash.is_some());
    assert!(message.reasoning_duration >= 0.1, "{message:?}");
    assert!(message.content_duration >= 0.1, "{message:?}");
    let reasoning = events.iter().find_map(|event| match event {
        StreamEvent::Delta {
            reasoning_duration,
            reply_received_time,
            ..
        } => Some((*reasoning_duration, *reply_received_time)),
        _ => None,
    });
    assert_eq!(reasoning, Some((0.0, message.reply_received_time)));
}

#[test]
fn a_held_back_delimiter_start_is_flushed_when_the_stream_ends() {
    let runtime = runtime("reasoning-flush");
    stage(&runtime);
    stage_instruct(
        &runtime,
        json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}),
    );
    let (port, _requests) = koboldcpp_tokens(&["Hi <th"]);
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("Hi ", ""), ("<th", "")]);
    assert_eq!(tail_model_message(&runtime, &id).content, "Hi <th");
}

#[test]
fn reasoning_is_not_split_without_both_delimiters() {
    let runtime = runtime("reasoning-off");
    stage(&runtime);
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>"}));
    let (port, _requests) = koboldcpp_tokens(&["<think>Plan."]);
    let id = koboldcpp_chat(&runtime, port);
    send(&runtime, &id, "Hello there.");
    let message = tail_model_message(&runtime, &id);
    assert_eq!(
        (message.content.as_str(), message.reasoning.as_str()),
        ("<think>Plan.", "")
    );
}

// Logging.

/// A record that cannot be written is swallowed, the reply kept, so it is logged, once.
#[test]
fn a_record_that_cannot_be_written_is_logged_once_and_the_reply_kept() {
    let name = "record-failure";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Kept."]);
    let id = koboldcpp_chat(&runtime, port);
    let store = Store::new(&scratch::chats_dir(name).join(&id));
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.records_dir(), "not a directory").unwrap();
    let mark = logs::mark();
    let events = send(&runtime, &id, "Hi.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(tail_model_message(&runtime, &id).content, "Kept.");
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0]
            .starts_with("ERROR ashyo::runtime::streaming Could not write the context record"),
        "{}",
        reports[0]
    );
}

/// No entry shows the API key.
#[test]
fn a_refused_generation_is_logged_once_without_the_api_key() {
    let runtime = runtime("refusal-log");
    stage(&runtime);
    let error = fixture("error.json");
    let (port, _requests, _calls) = openrouter(move |_| Answer::Body(404, error.clone()));
    let mark = logs::mark();
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    let message = "No endpoints found matching your data policy.";
    assert_eq!(failure(&events), message);
    let reports = logs::reports_since(mark, message);
    assert_eq!(
        reports,
        [format!(
            "ERROR ashyo::runtime::streaming Generation in chat {id} failed: {message}"
        )]
    );
    assert!(
        logs::lines_since(mark)
            .iter()
            .all(|line| !line.contains(STUB_KEY))
    );
}

// Swiping.

#[test]
fn a_swipe_generates_another_alternate_of_the_tail_turn() {
    let name = "swipe";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, requests) = koboldcpp_tokens(&["Another take."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_swipe(&id, &turn.id).unwrap();
    let events = run(&runtime, generation);
    assert!(
        matches!(outcome(&events), StreamEvent::Finished { turn: kept, .. } if kept.id == turn.id)
    );
    let swiped = tail_turn(&runtime, &id);
    assert_eq!(swiped.id, turn.id);
    assert_eq!(swiped.item_count(), 2);
    assert_eq!(swiped.active_message, Some(1));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Another take.");
    assert_eq!(message.role, Role::Assistant);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["request_type"], "completion_swipe");
    assert_eq!(record["skipped_turn_id"], json!(turn.id));
    let (_, prompt) = requests
        .try_iter()
        .find(|(path, _)| path == "/api/extra/generate/stream")
        .unwrap();
    assert!(!prompt.contains("First take."));
}

#[test]
fn a_swipe_starts_with_its_preview_and_finishes_with_the_swiped_turn() {
    let runtime = runtime("swipe-events");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Another", " take."]);
    let id = koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let ids = turn_ids(&runtime, &id);
    let [earlier @ .., swiped] = &ids[..] else {
        panic!("turns");
    };
    let source = runtime.turn_view(&id, swiped).unwrap();
    let generation = runtime.prepare_chat_swipe(&id, swiped).unwrap();
    let events = run(&runtime, generation);
    let mut expected = vec![("start", swiped)];
    expected.extend(earlier.iter().map(|turn| ("update", turn)));
    expected.extend([("delta", swiped), ("delta", swiped), ("finished", swiped)]);
    let expected: Vec<(&str, &str)> = (expected.into_iter())
        .map(|(name, id)| (name, id.as_str()))
        .collect();
    assert_eq!(sequence(&events), expected);
    let preview = turn_of(&events, 0, "start");
    assert_eq!(
        (preview.index, preview.active_message, preview.message_count),
        (3, Some(1), 2)
    );
    let message = preview.message.as_ref().unwrap();
    assert_eq!(message.content, "");
    assert_ne!(message.id, source.message.as_ref().unwrap().id);
    for (index, turn) in earlier.iter().enumerate() {
        let updated = turn_of(&events, 1 + index, "update");
        assert_eq!(updated, &runtime.turn_view(&id, turn).unwrap());
    }
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, swiped).unwrap());
    assert_eq!(finished.message.as_ref().unwrap().id, message.id);
    assert_eq!(finished.message.as_ref().unwrap().content, "Another take.");
}

#[test]
fn a_discarded_swipe_carries_the_swiped_turn_as_it_stands() {
    let runtime = runtime("swipe-discard");
    stage(&runtime);
    let (port, _requests) = koboldcpp(|| events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let events = run(&runtime, runtime.prepare_chat_swipe(&id, &turn.id).unwrap());
    let sequence = sequence(&events);
    assert_eq!(sequence.first(), Some(&("start", turn.id.as_str())));
    assert_eq!(sequence.last(), Some(&("discarded", turn.id.as_str())));
    let discarded = turn_of(&events, events.len() - 1, "discarded");
    assert_eq!(discarded, &runtime.turn_view(&id, &turn.id).unwrap());
    assert_eq!(discarded.message_count, 1);
}

#[test]
fn a_swipe_keeps_the_role_of_the_message_it_replaces() {
    let runtime = runtime("swipe-role");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["Rephrased."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let turn = tail_turn(&runtime, &id);
    run(&runtime, runtime.prepare_chat_swipe(&id, &turn.id).unwrap());
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.role, Role::User);
    let chat = chat(&runtime, &id);
    assert_eq!(message.participant, chat.state.participants.persona.preset);
}

#[test]
fn a_swipe_no_longer_of_the_tail_turn_finishes_at_once() {
    let runtime = runtime("swipe-not-tail");
    stage(&runtime);
    let (port, requests) = koboldcpp_tokens(&["Unused."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_swipe(&id, &turn.id).unwrap();
    add_user_turn(&runtime, &id, "Never mind.");
    let events = run(&runtime, generation);
    match &events[..] {
        [StreamEvent::Finished { turn: kept, .. }] => {
            assert_eq!(kept, &runtime.turn_view(&id, &turn.id).unwrap());
        }
        events => panic!("{events:?}"),
    }
    let chat = chat(&runtime, &id);
    assert_eq!(chat.find_turn(&turn.id).unwrap().item_count(), 1);
    assert!(paths(&requests).is_empty());
}

#[test]
fn a_swipe_needs_a_turn_and_an_active_message() {
    let runtime = runtime("swipe-missing");
    let id = koboldcpp_chat(&runtime, 5001);
    let error = runtime.prepare_chat_swipe(&id, "absent").unwrap_err();
    assert_eq!(error.to_string(), "Turn not found.");
}

// Continuing.

#[test]
fn a_continue_appends_to_the_target_message_in_place() {
    let name = "continue";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&[" The dawn ", "lingered."]);
    let id = koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let turn = tail_turn(&runtime, &id);
    let before = tail_model_message(&runtime, &id);
    let turn_count = chat(&runtime, &id).item_count();
    let generation = runtime.prepare_chat_continue(&id, &turn.id).unwrap();
    let events = run(&runtime, generation);
    assert!(
        matches!(outcome(&events), StreamEvent::Finished { turn: kept, .. } if kept.id == turn.id)
    );
    let message = tail_model_message(&runtime, &id);
    assert_eq!(
        message.content,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself. \
         The dawn lingered."
    );
    assert_eq!(message.id, before.id);
    assert!(message.time_modified.is_some());
    assert_eq!(chat(&runtime, &id).item_count(), turn_count);
    assert_eq!(tail_turn(&runtime, &id).item_count(), 1);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["request_type"], "completion_continue");
}

#[test]
fn a_continue_trims_the_message_and_grows_its_usage_and_durations() {
    let runtime = runtime("continue-bases");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&[" More."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let message_id = add_turn(&runtime, &id, |chat| {
        let mut message = ModelMessage::new(chat);
        message.content = "  Some.  \n".to_owned();
        message.content_duration = 5.0;
        message.completion_tokens = 7;
        Message::Model(message)
    });
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_continue(&id, &turn.id).unwrap();
    let events = run(&runtime, generation);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.id, message_id);
    assert_eq!(message.content, "Some. More.");
    assert!(message.content_duration >= 5.0);
    assert_eq!(
        message.completion_tokens,
        "Some. More.".chars().count() as u64 + 1
    );
    let delta = events
        .iter()
        .find(|event| matches!(event, StreamEvent::Delta { .. }));
    match delta {
        Some(StreamEvent::Delta {
            content_duration, ..
        }) => assert!(*content_duration >= 5.0),
        event => panic!("{event:?}"),
    }
}

#[test]
fn a_continue_starts_with_the_trimmed_turn_and_its_deltas_extend_it() {
    let runtime = runtime("continue-events");
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&[" The dawn ", "lingered."]);
    let id = koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    add_model_turn(&runtime, &id, "  It was late.  \n");
    let ids = turn_ids(&runtime, &id);
    let [earlier @ .., continued] = &ids[..] else {
        panic!("turns");
    };
    let generation = runtime.prepare_chat_continue(&id, continued).unwrap();
    let events = run(&runtime, generation);
    let mut expected = vec![("start", continued)];
    expected.extend(earlier.iter().map(|turn| ("update", turn)));
    expected.extend([
        ("delta", continued),
        ("delta", continued),
        ("finished", continued),
    ]);
    let expected: Vec<(&str, &str)> = (expected.into_iter())
        .map(|(name, id)| (name, id.as_str()))
        .collect();
    assert_eq!(sequence(&events), expected);
    let started = turn_of(&events, 0, "start");
    assert_eq!((started.index, started.message_count), (4, 1));
    let mut shown = started.message.as_ref().unwrap().content.clone();
    assert_eq!(shown, "It was late.");
    for (content, _) in deltas(&events) {
        shown.push_str(content);
    }
    assert_eq!(shown, "It was late. The dawn lingered.");
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, continued).unwrap());
    assert_eq!(finished.message.as_ref().unwrap().content, shown);
}

fn continue_failure(runtime: &Runtime, id: &str) -> String {
    let turn = tail_turn(runtime, id);
    runtime
        .prepare_chat_continue(id, &turn.id)
        .unwrap_err()
        .to_string()
}

#[test]
fn a_continue_refuses_a_chat_completions_connection() {
    let runtime = runtime("continue-chat-completions");
    stage(&runtime);
    let id = openrouter_chat(&runtime, LLAMA, json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        continue_failure(&runtime, &id),
        "Continuing a message requires a text-completions connection."
    );
}

#[test]
fn a_continue_refuses_a_turn_before_the_tail() {
    let runtime = runtime("continue-not-tail");
    stage(&runtime);
    let id = koboldcpp_chat(&runtime, 5001);
    populate(&runtime, &id, populate_standard_transcript);
    let turn = chat(&runtime, &id).turns[1].id.clone();
    let error = runtime.prepare_chat_continue(&id, &turn).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Only the newest message can be continued."
    );
}

#[test]
fn a_continue_refuses_a_user_message() {
    let runtime = runtime("continue-user");
    stage(&runtime);
    let id = koboldcpp_chat(&runtime, 5001);
    populate(&runtime, &id, populate_standard_transcript);
    add_user_turn(&runtime, &id, "One more question.");
    assert_eq!(
        continue_failure(&runtime, &id),
        "Only a model message can be continued."
    );
}

#[test]
fn a_continue_refuses_an_empty_message() {
    let runtime = runtime("continue-empty");
    stage(&runtime);
    let id = koboldcpp_chat(&runtime, 5001);
    populate(&runtime, &id, populate_standard_transcript);
    add_model_turn(&runtime, &id, "   ");
    assert_eq!(
        continue_failure(&runtime, &id),
        "There is nothing to continue."
    );
}

// Stopping, and the streaming flag.

fn spawn(
    runtime: &Arc<Runtime>,
    generation: Generation,
) -> (Receiver<StreamEvent>, thread::JoinHandle<()>) {
    let events = runtime.stream_events();
    let streaming = Arc::clone(runtime);
    let worker = thread::spawn(move || streaming.stream(generation));
    (events, worker)
}

/// Holds the stream open for five seconds after `tokens`.
fn koboldcpp_holding(tokens: &'static [&'static str]) -> (u16, Receiver<(String, String)>) {
    koboldcpp(move || {
        let chunks = tokens.iter().map(|token| {
            (
                Duration::ZERO,
                format!("data: {}\n\n", json!({"token": token})),
            )
        });
        Answer::Events(chunks.collect(), Duration::from_secs(5))
    })
}

const WAIT: Duration = Duration::from_secs(5);

/// Runs the reply off-thread, returning the events, the sent turn's among them, and the thread.
fn spawn_send(
    runtime: &Arc<Runtime>,
    id: &str,
    content: &str,
) -> (Receiver<StreamEvent>, thread::JoinHandle<()>) {
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, content).unwrap();
    let streaming = Arc::clone(runtime);
    let worker = thread::spawn(move || streaming.stream(generation));
    (events, worker)
}

/// Up to and including the first delta, by which the generation is streaming.
fn until_delta(events: &Receiver<StreamEvent>) -> Vec<StreamEvent> {
    let mut received = Vec::new();
    loop {
        let event = events.recv_timeout(WAIT).unwrap();
        let delta = matches!(event, StreamEvent::Delta { .. });
        received.push(event);
        if delta {
            return received;
        }
    }
}

#[test]
fn stopping_keeps_what_was_generated_and_asks_the_backend_to_abort() {
    let name = "stop";
    let runtime = Arc::new(runtime(name));
    stage(&runtime);
    let (port, requests) = koboldcpp_holding(&["Partial reply."]);
    let id = koboldcpp_chat(&runtime, port);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    let mut received = until_delta(&events);
    let streaming = chat(&runtime, &id);
    assert!(streaming.streaming);
    assert!(streaming.active_request.is_some());
    assert_eq!(streaming.item_count(), 1);
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    received.extend(events.try_iter());
    let [sent, reply] = &turn_ids(&runtime, &id)[..] else {
        panic!("a sent turn and a reply");
    };
    let expected = [
        ("append", sent),
        ("update", sent),
        ("start", reply),
        ("delta", reply),
        ("stopped", reply),
    ];
    let expected: Vec<(&str, &str)> = expected.map(|(name, id)| (name, id.as_str())).to_vec();
    assert_eq!(sequence(&received), expected);
    assert!(matches!(&received[4], StreamEvent::Stopped { chat_id, .. } if *chat_id == id));
    assert_eq!(
        turn_of(&received, 4, "stopped"),
        &runtime.turn_view(&id, reply).unwrap()
    );
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Partial reply.");
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    assert!(read_record(name, &id, &message.id).is_some());
    assert_idle(&runtime, &id);
    assert!(asked_to_abort(&requests));
    let error = runtime.stop_streaming(&id).unwrap_err();
    assert_eq!(error.to_string(), "Chat is not streaming.");
}

#[test]
fn switching_the_leaf_stops_the_generation_and_keeps_its_reply_on_its_branch() {
    let runtime = Arc::new(runtime("switch-streaming"));
    stage(&runtime);
    let (port, _requests) = koboldcpp_holding(&["Partial reply."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Earlier.");
    let earlier = tail_turn(&runtime, &id).id;
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    let sent = tail_turn(&runtime, &id).id;
    runtime.switch_leaf(&id, Some(&earlier)).unwrap();
    worker.join().unwrap();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    let reply = turn_of(&received, received.len() - 1, "stopped");
    assert_eq!(reply.index, 2, "at its place on its own branch");
    let chat = chat(&runtime, &id);
    assert_eq!(chat.find_turn(&reply.id).unwrap().parent, Some(sent));
    assert_eq!(
        chat.leaf(),
        Some(earlier.as_str()),
        "the leaf where it was switched"
    );
    assert_eq!(chat.item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn stopping_before_any_text_discards_the_reply() {
    let runtime = Arc::new(runtime("stop-empty"));
    stage(&runtime);
    let (port, _requests) = koboldcpp_holding(&[]);
    let id = koboldcpp_chat(&runtime, port);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    while !chat(&runtime, &id).streaming {
        thread::sleep(Duration::from_millis(10));
    }
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    let events: Vec<StreamEvent> = events.try_iter().collect();
    let sent = tail_turn(&runtime, &id).id;
    let reply = match &events[2] {
        StreamEvent::Start { turn, .. } => turn.id.clone(),
        event => panic!("{event:?}"),
    };
    assert_eq!(
        sequence(&events),
        [
            ("append", sent.as_str()),
            ("update", sent.as_str()),
            ("start", reply.as_str()),
            ("discarded", "")
        ]
    );
    assert_eq!(chat(&runtime, &id).item_count(), 1);
}

#[test]
fn a_streaming_chat_refuses_another_generation_and_closing() {
    let runtime = Arc::new(runtime("streaming-refusals"));
    stage(&runtime);
    let (port, _requests) = koboldcpp_holding(&["Partial."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "Hi.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_send(&id, "Go on.").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    let refused = [
        runtime.prepare_chat_send(&id, "Again.").unwrap_err(),
        runtime.prepare_chat_swipe(&id, &turn.id).unwrap_err(),
        runtime.prepare_chat_continue(&id, &turn.id).unwrap_err(),
    ];
    for error in refused {
        assert_eq!(error.to_string(), "Streaming in progress.");
    }
    let error = runtime.close_chat(&id).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Cannot close chat while streaming is in progress."
    );
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    runtime.close_chat(&id).unwrap();
}

#[test]
fn deleting_a_streaming_chat_stops_it_first() {
    let runtime = Arc::new(runtime("streaming-delete"));
    stage(&runtime);
    let (port, requests) = koboldcpp_holding(&["Partial."]);
    let id = koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    runtime.close_chat(&id).unwrap();
    open_refreshed(&runtime, &id);
    let generation = runtime.prepare_chat_send(&id, "").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    runtime.delete_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
    assert!(matches!(
        runtime.with_chat(&id, |_| ()),
        Err(Error::ChatNotLoaded)
    ));
    let events: Vec<StreamEvent> = events.try_iter().collect();
    match &events[..] {
        [StreamEvent::Failed { error, .. }] => assert_eq!(error.to_string(), "Chat not loaded."),
        [StreamEvent::Stopped { .. }] => {}
        events => panic!("{events:?}"),
    }
}

#[test]
fn discarding_a_streaming_temporary_chat_stops_it_first() {
    let runtime = Arc::new(runtime("streaming-discard"));
    stage(&runtime);
    let (port, requests) = koboldcpp_holding(&["Partial."]);
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(connection_provider: Some(Some(koboldcpp::KEY)));
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(
        &runtime,
        &id,
        json!({"address": "127.0.0.1", "port": port, "context_size": 8192}),
    );
    let generation = runtime.prepare_chat_send(&id, "Hello there.").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    runtime.discard_temporary_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
}

// Failures.

#[test]
fn a_koboldcpp_refusal_fails_the_generation_with_its_message_unretried() {
    let runtime = runtime("failure-koboldcpp");
    stage(&runtime);
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let (port, _requests) = koboldcpp(move || {
        *counted.lock().unwrap() += 1;
        Answer::Body(400, KOBOLDCPP_ERROR_BODY.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(failure(&events), "Model failed to load.");
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn a_send_fills_a_missing_context_size() {
    let name = "retrieval-send";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests) = koboldcpp_tokens(&["OK."]);
    let id = open_chat(
        &runtime,
        koboldcpp::KEY,
        json!({"address": "127.0.0.1", "port": port}),
    );
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let size = chat(&runtime, &id)
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
    let message = tail_model_message(&runtime, &id);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["budget"]["context_size"], 13312);
    let payload = itemize(&runtime, &id, &message.id);
    assert!(payload["budget"].is_object());
}

#[test]
fn a_send_without_a_window_fails() {
    let runtime = runtime("retrieval-refuses");
    stage(&runtime);
    let (port, _requests) = serve(|path, _| match path {
        "/api/extra/true_max_context_length" => Answer::Body(200, "not json at all".to_owned()),
        _ => Answer::Body(404, String::new()),
    });
    let id = open_chat(
        &runtime,
        koboldcpp::KEY,
        json!({"address": "127.0.0.1", "port": port}),
    );
    let events = send(&runtime, &id, "Hello there.");
    assert!(failure(&events).contains("context window"));
    let size = chat(&runtime, &id)
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, Value::Null);
    assert_idle(&runtime, &id);
}

// OpenRouter.

#[test]
fn an_openrouter_refusal_fails_with_its_message() {
    let runtime = runtime("failure-openrouter");
    stage(&runtime);
    let error = fixture("error.json");
    let (port, _requests, _calls) = openrouter(move |_| Answer::Body(404, error.clone()));
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(
        failure(&events),
        "No endpoints found matching your data policy."
    );
    assert_idle(&runtime, &id);
    let (port, _requests, _calls) =
        openrouter(|_| Answer::Body(502, "upstream exploded".to_owned()));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "upstream exploded");
}

fn rejection(message: &str, status: u16) -> Answer {
    Answer::Body(status, json!({"error": {"message": message}}).to_string())
}

#[test]
fn an_overflow_is_retried_once_and_recorded() {
    let name = "overflow-retry";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests, calls) = openrouter(|call| match call {
        1 => rejection("Maximum context length exceeded.", 400),
        _ => events(openrouter_stream("Recovered.", None, None)),
    });
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Recovered.");
    assert_eq!(message.provider.as_deref(), Some("OpenRouter"));
    assert_eq!(message.model.as_deref(), Some("test/model-1"));
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["overflow_retry"], "Maximum context length exceeded.");
    let payload = itemize(&runtime, &id, &message.id);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(
        payload["overflow_retry"],
        "Maximum context length exceeded."
    );
    assert_idle(&runtime, &id);
}

#[test]
fn a_second_overflow_surfaces() {
    let runtime = runtime("overflow-twice");
    stage(&runtime);
    let (port, _requests, calls) = openrouter(|_| rejection("Still over the window.", 400));
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "Still over the window.");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_idle(&runtime, &id);
}

#[test]
fn only_a_recoverable_overflow_is_retried() {
    let runtime = runtime("overflow-unrecoverable");
    stage(&runtime);
    let (port, _requests, calls) = openrouter(|_| rejection("Router overflow.", 400));
    let id = openrouter_chat(&runtime, "openrouter/auto", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "Router overflow.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (port, _requests, calls) = openrouter(|_| rejection("No provider available.", 503));
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "No provider available.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn openrouter_usage_is_stored_with_the_record() {
    let name = "usage";
    let runtime = runtime(name);
    stage(&runtime);
    let (port, _requests, _calls) = openrouter(|_| {
        let usage = json!({"prompt_tokens": 112});
        events(openrouter_served(
            "OK.",
            Some(usage),
            Some("DeepInfra"),
            Some("test/model-1b"),
        ))
    });
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    send_openrouter(&runtime, &id, port);
    let message = tail_model_message(&runtime, &id);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["backend_count"], 112);
    assert_eq!(record["served_model"], "test/model-1b");
    assert_eq!(record["served_provider"], "DeepInfra");
    let payload = itemize(&runtime, &id, &message.id);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["backend_count"], 112);
    assert_eq!(payload["served_model"], "test/model-1b");
    assert_eq!(payload["served_provider"], "DeepInfra");
    let (port, _requests, _calls) = openrouter(|_| events(openrouter_stream("OK.", None, None)));
    send_openrouter(&runtime, &id, port);
    let message = tail_model_message(&runtime, &id);
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["backend_count"], Value::Null);
    assert_eq!(
        itemize(&runtime, &id, &message.id)["backend_count"],
        Value::Null
    );
}

#[test]
fn openrouter_reasoning_is_not_counted_twice() {
    let runtime = runtime("usage-reasoning");
    stage(&runtime);
    let (port, _requests, _calls) = openrouter(|_| {
        let usage = json!({
            "completion_tokens": 142,
            "completion_tokens_details": {"reasoning_tokens": 30},
        });
        events(openrouter_stream("OK.", Some(usage), None))
    });
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    send_openrouter(&runtime, &id, port);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (112, 30)
    );
}

#[test]
fn a_send_learns_the_names_of_the_providers_it_routes_to() {
    let runtime = runtime("provider-names");
    stage(&runtime);
    let (port, requests, _calls) = openrouter(|_| events(openrouter_stream("OK.", None, None)));
    let id = openrouter_chat(
        &runtime,
        "test/model-1",
        json!({"model_providers": ["alpha"]}),
    );
    send_openrouter(&runtime, &id, port);
    send_openrouter(&runtime, &id, port);
    assert_eq!(
        paths(&requests),
        [
            "/api/v1/providers",
            "/api/v1/chat/completions",
            "/api/v1/chat/completions"
        ]
    );
    let id = openrouter_chat(&runtime, "test/model-1", json!({}));
    let (port, requests, _calls) = openrouter(|_| events(openrouter_stream("OK.", None, None)));
    send_openrouter(&runtime, &id, port);
    assert_eq!(paths(&requests), ["/api/v1/chat/completions"]);
}

/// The item estimate sum and selected count of the next reply's prompt under `config`.
fn prompt_items(runtime: &Runtime, id: &str, config: &Config) -> (i64, i64) {
    let adapter = Connection::new(runtime, &chat(runtime, id), config).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    let items = snapshot
        .plan
        .selected_items()
        .iter()
        .map(|item| item.estimate.value.unwrap())
        .sum();
    (items, snapshot.plan.selected.len() as i64)
}

/// Its usage reports the prompt as the items plus `fixed` and `envelope` per item.
fn generate_with_overhead(
    runtime: &Runtime,
    id: &str,
    (fixed, envelope): (i64, i64),
    provider: &'static str,
    model: Option<&'static str>,
) {
    let placeholder = loopback_openrouter_config(runtime, 1);
    add_user_turn(runtime, id, "Hello there.");
    let (items, messages) = prompt_items(runtime, id, &placeholder);
    let prompt_tokens = items + fixed + envelope * messages;
    let (port, _requests, _calls) = openrouter(move |_| {
        let usage = json!({"prompt_tokens": prompt_tokens});
        events(openrouter_served(
            "A reply.",
            Some(usage),
            Some(provider),
            model,
        ))
    });
    let config = loopback_openrouter_config(runtime, port);
    let generation = runtime.prepare_chat_send(id, "").unwrap();
    Connection::new(runtime, &chat(runtime, id), &config)
        .unwrap()
        .stream(generation);
}

#[test]
fn two_generations_calibrate_the_envelope() {
    let runtime = runtime("calibration");
    stage(&runtime);
    let id = openrouter_chat(&runtime, LLAMA, json!({}));
    generate_with_overhead(&runtime, &id, (10, 5), "Alpha", None);
    generate_with_overhead(&runtime, &id, (10, 5), "Alpha", None);
    add_user_turn(&runtime, &id, "And then?");
    let config = loopback_openrouter_config(&runtime, 1);
    let adapter = Connection::new(&runtime, &chat(&runtime, &id), &config).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    let messages = snapshot.plan.selected.len() as i64;
    assert_eq!(messages, 6);
    let overhead: Vec<(Option<i64>, Method)> = adapter
        .estimate_overhead(&snapshot)
        .unwrap()
        .iter()
        .map(|(_, estimate)| (estimate.value, estimate.method))
        .collect();
    assert_eq!(
        overhead,
        [
            (Some(5 * messages), Method::Calibrated),
            (Some(10), Method::Calibrated)
        ]
    );
    let second = chat(&runtime, &id).turns[3].alternates[0].id().to_owned();
    let tree = itemize(&runtime, &id, &second)["tree"].clone();
    let fixed = tree["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["name"] == "request_overhead")
        .unwrap();
    assert_eq!(fixed["total"], 10);
    assert_eq!(fixed["method"], "calibrated");
    assert_eq!(fixed["label"], "Request overhead");
}

#[test]
fn a_rerouted_or_unreported_generation_calibrates_nothing() {
    let runtime = runtime("calibration-skips");
    stage(&runtime);
    let id = openrouter_chat(&runtime, LLAMA, json!({}));
    generate_with_overhead(
        &runtime,
        &id,
        (10, 5),
        "Alpha",
        Some("other/fallback-model"),
    );
    generate_with_overhead(
        &runtime,
        &id,
        (20, 5),
        "Alpha",
        Some("other/fallback-model"),
    );
    let config = loopback_openrouter_config(&runtime, 1);
    let adapter = Connection::new(&runtime, &chat(&runtime, &id), &config).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    assert!(adapter.estimate_overhead(&snapshot).is_none());
    let (port, _requests, _calls) =
        openrouter(|_| events(openrouter_stream("No usage.", None, Some("Alpha"))));
    send_openrouter(&runtime, &id, port);
    send_openrouter(&runtime, &id, port);
    let adapter = Connection::new(&runtime, &chat(&runtime, &id), &config).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    assert!(adapter.estimate_overhead(&snapshot).is_none());
}

// Accounts.

/// An OpenRouter streaming "OK." to every generation, handing the test each request whole.
fn openrouter_seen() -> (u16, Receiver<http::Request>) {
    let providers = fixture("providers.json");
    serve_whole(move |path, _| match path {
        "/api/v1/providers" => Answer::Body(200, providers.clone()),
        _ => events(openrouter_stream("OK.", None, None)),
    })
}

/// The bearer each generation's request sent, in order.
fn bearers(requests: &Receiver<http::Request>) -> Vec<Option<String>> {
    (requests.try_iter())
        .filter(|request| request.path == "/api/v1/chat/completions")
        .map(|request| request.bearer())
        .collect()
}

/// A chat on the connection preset, `connection` overriding its connection.
fn preset_chat(runtime: &Runtime, preset: &str, connection: Value) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(connection_preset: Some(Some(preset.to_owned())));
    runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(connection));
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

#[test]
fn a_generation_sends_the_key_of_its_effective_account() {
    let runtime = runtime("account-bearer");
    stage(&runtime);
    stage_account(&runtime, openrouter::KEY, "Personal", "personal-key");
    stage_account(&runtime, openrouter::KEY, "Work", "work-key");
    for name in ["Router A", "Router B"] {
        let values = json!({"provider": "openrouter", "protocol": "chat_completions",
                            "model": "test/model-1", "context_size": 8192, "account": "Personal"});
        (runtime.save_library_object(Kind::Connection, None, name, &map(values))).unwrap();
    }
    let (port, requests) = openrouter_seen();
    let chats = [
        preset_chat(&runtime, "Router A", json!({})),
        preset_chat(&runtime, "Router B", json!({})),
        preset_chat(&runtime, "Router A", json!({"account": "Work"})),
    ];
    for id in &chats {
        let events = send_openrouter(&runtime, id, port);
        assert!(
            matches!(events.last(), Some(StreamEvent::Finished { .. })),
            "{events:?}"
        );
    }
    let key = |key: &str| Some(key.to_owned());
    assert_eq!(
        bearers(&requests),
        [key("personal-key"), key("personal-key"), key("work-key")],
        "two presets on one account, and one preset's two chats on two"
    );
}

#[test]
fn a_generation_without_its_accounts_key_asks_the_backend_nothing() {
    let runtime = runtime("account-refusals");
    stage(&runtime);
    let (port, requests) = openrouter_seen();
    let connection = json!({"model": "test/model-1", "context_size": 8192});
    let id = open_chat(&runtime, openrouter::KEY, connection);
    let refusal = |runtime: &Runtime| failure(&send_openrouter(runtime, &id, port));
    assert_eq!(refusal(&runtime), "API key is required.", "no account");
    set_connection(&runtime, &id, json!({"account": "Gone"}));
    assert_eq!(
        refusal(&runtime),
        "OpenRouter has no account named \"Gone\".",
        "an account the provider lacks"
    );
    runtime.add_account(openrouter::KEY, "Empty").unwrap();
    set_connection(&runtime, &id, json!({"account": "Empty"}));
    assert_eq!(
        refusal(&runtime),
        "API key is required.",
        "an account holding none"
    );
    assert!(requests.try_iter().next().is_none());
}

// OpenAI Codex.

/// Codex's Responses events for `content`, reasoning first, then the usage it reports.
fn codex_stream(content: &str) -> String {
    [
        json!({"type": "response.created", "response": {}}),
        json!({"type": "response.reasoning_summary_part.added", "summary_index": 0}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "Thinking."}),
        json!({"type": "response.output_text.delta", "delta": content}),
        json!({
            "type": "response.completed",
            "response": {
                "model": "gpt-5.3-codex",
                "usage": {
                    "input_tokens": 120,
                    "output_tokens": 40,
                    "output_tokens_details": {"reasoning_tokens": 25},
                },
            },
        }),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect()
}

/// Codex's backend on loopback, answering the `n`th generation request, counted from 1, as
/// `generate` does; each request is handed over whole.
fn codex_backend(
    generate: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (u16, Receiver<http::Request>) {
    let calls = AtomicUsize::new(0);
    serve_whole(move |path, _| match path {
        "/backend-api/codex/responses" => generate(calls.fetch_add(1, Ordering::SeqCst) + 1),
        _ => Answer::Body(404, String::new()),
    })
}

/// Codex's issuer on loopback, refreshing to `access-2`.
fn codex_issuer() -> (u16, Receiver<(String, String)>) {
    serve(|path, _| match path {
        "/oauth/token" => Answer::Body(200, codex_support::issued("access-2", "refresh-2")),
        _ => Answer::Body(404, String::new()),
    })
}

fn codex_chat(runtime: &Runtime) -> String {
    codex_support::stage_login(runtime, codex_support::ACCOUNT, 3600);
    let connection = json!({
        "model": "gpt-5.3-codex",
        "account": codex_support::ACCOUNT,
        "context_size": 8192,
    });
    open_chat(runtime, codex::KEY, connection)
}

/// Sends "Hello there." to Codex on loopback.
fn send_codex(runtime: &Runtime, id: &str, backend: u16, issuer: u16) -> Vec<StreamEvent> {
    let config = codex_support::loopback_codex_config(runtime, backend, issuer);
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, "Hello there.").unwrap();
    Connection::new(runtime, &chat(runtime, id), &config)
        .unwrap()
        .stream(generation);
    events.try_iter().collect()
}

#[test]
fn a_codex_generation_streams_its_responses_events_and_learns_from_the_usage() {
    let name = "codex-stream";
    let runtime = runtime(name);
    stage(&runtime);
    let (backend, requests) = codex_backend(|_| Answer::Body(200, codex_stream("Hi there.")));
    let id = codex_chat(&runtime);
    let margin = |runtime: &Runtime| {
        let connection = runtime.connection(&id).unwrap();
        let snapshot = connection
            .freeze_prompt_snapshot(RequestType::Completion, None, false)
            .unwrap();
        snapshot.budget.unwrap().margin
    };
    assert_eq!(margin(&runtime), 500);
    let events = send_codex(&runtime, &id, backend, closed_port());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(deltas(&events), [("", "Thinking."), ("Hi there.", "")]);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.content, "Hi there.");
    assert_eq!(message.reasoning, "Thinking.");
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (15, 25)
    );
    assert_eq!(message.model.as_deref(), Some("gpt-5.3-codex"));
    let record = read_record(name, &id, &message.id).unwrap();
    assert_eq!(record["backend_count"], 120);
    assert_eq!(record["served_provider"], "openai");
    assert_ne!(
        margin(&runtime),
        500,
        "the parity is learned from the reported count"
    );
    let request = requests.try_iter().next().unwrap();
    assert_eq!(request.bearer().as_deref(), Some("access-1"));
    let head = request.head.to_lowercase();
    assert!(head.contains("content-type: application/json"), "{head}");
    assert!(head.contains(&format!("session-id: {id}")), "{head}");
}

#[test]
fn a_codex_generation_ends_at_its_completed_event_though_the_connection_stays_open() {
    let runtime = runtime("codex-completed-held");
    stage(&runtime);
    let (backend, _requests) = codex_backend(|_| {
        let chunks = vec![(Duration::ZERO, codex_stream("Held."))];
        Answer::Events(chunks, Duration::from_secs(30))
    });
    let id = codex_chat(&runtime);
    let started = std::time::Instant::now();
    let events = send_codex(&runtime, &id, backend, closed_port());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "finished at the event, not at the connection's close"
    );
    assert_eq!(tail_model_message(&runtime, &id).content, "Held.");
    assert_idle(&runtime, &id);
}

#[test]
fn a_codex_401_refreshes_the_login_and_resends_once_before_an_overflow_replans() {
    let runtime = runtime("codex-resend");
    stage(&runtime);
    let (issuer, refreshes) = codex_issuer();
    let (backend, requests) = codex_backend(|call| match call {
        1 => rejection("Unauthorized.", 401),
        2 => rejection(
            "Your input exceeds the context window: context_length_exceeded.",
            400,
        ),
        _ => Answer::Body(200, codex_stream("Recovered.")),
    });
    let id = codex_chat(&runtime);
    let events = send_codex(&runtime, &id, backend, issuer);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let bearers: Vec<Option<String>> = requests.try_iter().map(|r| r.bearer()).collect();
    let (old, new) = (Some("access-1".to_owned()), Some("access-2".to_owned()));
    assert_eq!(bearers, [old, new.clone(), new]);
    let refreshed: Vec<String> = refreshes.try_iter().map(|(path, _)| path).collect();
    assert_eq!(refreshed, ["/oauth/token"]);
    assert_eq!(tail_model_message(&runtime, &id).content, "Recovered.");
    assert_idle(&runtime, &id);
}

#[test]
fn a_codex_401_after_its_resend_fails_the_generation() {
    let runtime = runtime("codex-resend-twice");
    stage(&runtime);
    let (issuer, refreshes) = codex_issuer();
    let (backend, requests) = codex_backend(|_| rejection("Unauthorized.", 401));
    let id = codex_chat(&runtime);
    let events = send_codex(&runtime, &id, backend, issuer);
    assert_eq!(failure(&events), "Unauthorized.");
    assert_eq!(requests.try_iter().count(), 2, "exactly one resend");
    assert_eq!(refreshes.try_iter().count(), 1, "exactly one refresh");
    assert_idle(&runtime, &id);
}

#[test]
fn a_codex_generation_without_a_login_asks_the_backend_nothing() {
    let runtime = runtime("codex-no-login");
    stage(&runtime);
    let (backend, requests) = codex_backend(|_| Answer::Body(200, codex_stream("Hi.")));
    let id = open_chat(&runtime, codex::KEY, json!({"model": "gpt-5.3-codex"}));
    let config = codex_support::loopback_codex_config(&runtime, backend, closed_port());
    let generation = runtime.prepare_chat_send(&id, "Hello there.").unwrap();
    let events = runtime.stream_events();
    Connection::new(&runtime, &chat(&runtime, &id), &config)
        .unwrap()
        .stream(generation);
    let events: Vec<StreamEvent> = events.try_iter().collect();
    assert_eq!(
        failure(&events),
        "OpenAI Codex is not logged in; log in from the connection settings' Login row."
    );
    assert_eq!(requests.try_iter().count(), 0);
}
