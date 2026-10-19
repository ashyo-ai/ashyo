use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::chat::{self, Chat, Message, ModelMessage, Records, Role, Spot, Store, Turn};
use ashyo::config::{Config, Kind};
use ashyo::context::{Itemization, ItemizationStatus, RequestType};
use ashyo::provider::{koboldcpp, openai_compatible};
use ashyo::runtime::{Branching, Connection, Direction, Error, Generation, Previewed, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::view::TurnView;
use serde_json::{Value, json};

use crate::codex_support;
use crate::http;
use crate::json;
use crate::logs;
use crate::port;
use crate::scratch;
use crate::staging;
use crate::transcript;

use http::{Answer, events, serve, serve_whole, unanswering_listener};
use json::map;
use port::closed_port;
use scratch::runtime;
use staging::{
    KOBOLDCPP_ERROR_BODY, LLAMA, STUB_KEY, add_model_turn, add_turn, add_user_turn, brief_koboldcpp_chat,
    compatible_chat, fixture, koboldcpp_chat, live_chat, logged_in_codex_chat, loopback_openrouter_config, open_chat,
    populate, rain_trigger, roll_rain, set_connection, stage, stage_context, stage_instruct, stage_rain_book,
    stage_rows, stub_openrouter_chat, wait_refreshed,
};
use transcript::{populate_long_transcript, populate_standard_transcript};
use uuid::Uuid;

fn records(runtime: &Runtime, chat_id: &str) -> Option<Records> {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    Store::new(scratch::listed(runtime, chat_id)?.path).records().unwrap()
}

fn connection(runtime: &Runtime, chat_id: &str) -> rusqlite::Connection {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    rusqlite::Connection::open(scratch::listed(runtime, chat_id).unwrap().path).unwrap()
}

fn read_record(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Option<Value> {
    records(runtime, chat_id)?.record(message_id).unwrap()
}

fn itemize(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Itemization {
    runtime.read_message_itemization(chat_id, message_id).unwrap()
}

fn asked_to_abort(requests: &Receiver<(String, String)>) -> bool {
    while let Ok((path, _)) = requests.recv_timeout(std::time::Duration::from_secs(10)) {
        if path == "/api/extra/abort" {
            return true;
        }
    }
    false
}

fn open_refreshed(runtime: &Runtime, id: &str) {
    let events = runtime.stream_events();
    runtime.open_chat(id).unwrap();
    wait_refreshed(&events, id);
}

fn paths(requests: &Receiver<(String, String)>) -> Vec<String> {
    requests.try_iter().map(|(path, _)| path).collect()
}

fn koboldcpp_stream(tokens: &[&str]) -> Vec<String> {
    let mut chunks: Vec<String> = tokens.iter().map(|token| format!("data: {}\n\n", json!({"token": token}))).collect();
    chunks.push("data: {}\n\n".to_owned());
    chunks
}

fn koboldcpp_answer(path: &str, body: &str) -> Option<Answer> {
    Some(match path {
        "/api/v1/model" => Answer::Body(200, r#"{"result":"koboldcpp/stub-model"}"#.to_owned()),
        "/api/extra/tokencount" => {
            let body: Value = serde_json::from_str(body).unwrap();
            let count = body["prompt"].as_str().unwrap().chars().count() + 1;
            Answer::Body(200, json!({"value": count}).to_string())
        }
        "/api/extra/abort" => Answer::Body(200, r#"{"success":true}"#.to_owned()),
        "/api/extra/true_max_context_length" => Answer::Body(200, r#"{"value":13312}"#.to_owned()),
        _ => return None,
    })
}

fn koboldcpp(generate: impl Fn() -> Answer + Send + Sync + 'static) -> (u16, Receiver<(String, String)>) {
    serve(move |path, body| koboldcpp_answer(path, body).unwrap_or_else(&generate))
}

fn koboldcpp_tokens(tokens: &'static [&'static str]) -> (u16, Receiver<(String, String)>) {
    koboldcpp(move || events(koboldcpp_stream(tokens)))
}

fn openrouter_stream(content: &str, usage: Option<Value>, provider: Option<&str>) -> Vec<String> {
    openrouter_served(content, usage, provider, None)
}

fn openrouter_served(content: &str, usage: Option<Value>, provider: Option<&str>, model: Option<&str>) -> Vec<String> {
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
    vec![format!("data: {}\n\n", Value::Object(event)), "data: [DONE]\n\n".to_owned()]
}

fn openrouter(
    generate: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (u16, Receiver<(String, String)>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let providers = fixture("openrouter/providers.json");
    let (port, requests) = serve(move |path, _| match path {
        "/api/v1/providers" => Answer::Body(200, providers.clone()),
        _ => generate(counted.fetch_add(1, Ordering::SeqCst) + 1),
    });
    (port, requests, calls)
}

fn tail_turn(runtime: &Runtime, id: &str) -> Turn {
    Turn::clone(live_chat(runtime, id).turns.last().unwrap())
}

fn tail_model_message(runtime: &Runtime, id: &str) -> ModelMessage {
    match tail_turn(runtime, id).active() {
        Some(Message::Model(message)) => ModelMessage::clone(message),
        message => panic!("not a model message: {message:?}"),
    }
}

fn run(runtime: &Runtime, generation: Generation) -> Vec<StreamEvent> {
    let events = runtime.stream_events();
    runtime.stream(generation);
    events.try_iter().collect()
}

fn send(runtime: &Runtime, id: &str, content: &str) -> Vec<StreamEvent> {
    let events = runtime.stream_events();
    runtime.stream(runtime.prepare_chat_send(id, content).unwrap());
    events.try_iter().collect()
}

fn send_openrouter(runtime: &Runtime, id: &str, port: u16) -> Vec<StreamEvent> {
    let config = loopback_openrouter_config(runtime, port);
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, "Hello there.").unwrap();
    Connection::new(runtime, &live_chat(runtime, id), &config).unwrap().stream(generation);
    events.try_iter().collect()
}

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
            StreamEvent::Delta { content, reasoning, .. } => Some((content.as_str(), reasoning.as_str())),
            _ => None,
        })
        .collect()
}

fn sequence(events: &[StreamEvent]) -> Vec<(&'static str, Uuid)> {
    events
        .iter()
        .map(|event| match event {
            StreamEvent::Start { turn, .. } => ("start", turn.id),
            StreamEvent::Append { turn, .. } => ("append", turn.id),
            StreamEvent::Update { turn, .. } => ("update", turn.id),
            StreamEvent::Delta { turn_id, .. } => ("delta", *turn_id),
            StreamEvent::Finished { turn, .. } => ("finished", turn.id),
            StreamEvent::Stopped { turn, .. } => ("stopped", turn.id),
            StreamEvent::Discarded { turn, .. } => ("discarded", turn.as_ref().map_or(Uuid::nil(), |turn| turn.id)),
            StreamEvent::Failed { .. } => ("failed", Uuid::nil()),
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
        | (StreamEvent::Discarded { turn: Some(turn), .. }, "discarded") => turn,
        (event, _) => panic!("not {name}: {event:?}"),
    }
}

fn turn_ids(runtime: &Runtime, id: &str) -> Vec<Uuid> {
    live_chat(runtime, id).turns.iter().map(|turn| turn.id).collect()
}

fn outcome(events: &[StreamEvent]) -> &StreamEvent {
    let last = events.last().expect("a terminal event");
    assert!(!matches!(last, StreamEvent::Delta { .. }), "{events:?}");
    last
}

fn assert_idle(runtime: &Runtime, id: &str) {
    let chat = live_chat(runtime, id);
    assert!(!chat.streaming);
    assert!(chat.active_request.is_none());
}

#[test]
fn a_send_streams_a_new_turn_and_finalizes_it() {
    let name = "send";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_tokens(&["Hello", " there."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hi.");
    assert_eq!(deltas(&events), [("Hello", ""), (" there.", "")]);
    let chat = live_chat(&runtime, &id);
    let turn = chat.turns.last().unwrap();
    match outcome(&events) {
        StreamEvent::Finished { chat_id, turn: finished } => {
            assert_eq!(chat_id, &id);
            assert_eq!(finished, &runtime.turn_view(&id, turn.id).unwrap());
        }
        event => panic!("{event:?}"),
    }
    assert!(events.iter().all(|event| match event {
        StreamEvent::Delta { chat_id, turn_id, .. } => (chat_id, *turn_id) == (&id, turn.id),
        _ => true,
    }));
    assert_eq!(chat.item_count(), 2);
    let Message::Human(sent) = &chat.turns[0].alternates[0] else {
        panic!("the sent message is a human message");
    };
    assert_eq!(*sent.content, "Hi.");
    assert_eq!(sent.content_tokens, Some(3));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Hello there.");
    assert_eq!(message.role, Role::Assistant);
    assert_eq!(&*message.participant, chat.state.participants.character.preset);
    assert_eq!(message.provider.as_deref(), Some("KoboldCPP"));
    assert_eq!(message.model.as_deref(), Some("stub-model"));
    assert_eq!(message.completion_tokens, 13);
    assert_eq!(message.content_tokens, Some(12));
    assert!(message.content_hash.is_some());
    assert_eq!((message.reasoning_tokens, message.reasoning_hash), (0, None));
    assert!(message.timing.reply_received_time.is_some());
    assert!(message.timing.content_duration >= 0.0);
    assert_eq!(message.finish_reason, None);
    assert_idle(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion");
    assert_eq!(record["turn_id"], json!(turn.id));
    let streamed = paths(&requests);
    assert!(streamed.contains(&"/api/extra/generate/stream".to_owned()));
    assert!(!streamed.contains(&"/api/extra/true_max_context_length".to_owned()));
}

#[test]
fn a_send_emits_its_turn_events_in_order() {
    let runtime = runtime("send-events");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hello", " there."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let events = send(&runtime, &id, "Hi.");
    let ids = turn_ids(&runtime, &id);
    let &[ref earlier @ .., sent, reply] = &ids[..] else {
        panic!("a sent turn and a reply");
    };
    let mut expected = vec![("append", sent), ("update", sent), ("start", reply)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([("delta", reply), ("delta", reply), ("finished", reply)]);
    assert_eq!(sequence(&events), expected);
    let appended = turn_of(&events, 0, "append");
    assert_eq!(appended.index, 4);
    let message = appended.active().unwrap();
    assert_eq!((message.content(), message.current_tokens().content), ("Hi.", None));
    let counted = turn_of(&events, 1, "update");
    assert_eq!(counted.active().unwrap().current_tokens().content, Some(3));
    let started = turn_of(&events, 2, "start");
    assert_eq!((started.index, started.message_count()), (5, 1));
    let message = started.active().unwrap();
    assert_eq!(message.content(), "");
    let model = message.model().unwrap();
    assert_eq!(model.provider.as_deref(), Some("KoboldCPP"));
    assert_eq!(model.model.as_deref(), Some("stub-model"));
    for (index, &turn) in earlier.iter().enumerate() {
        let updated = turn_of(&events, 3 + index, "update");
        assert_eq!(updated, &runtime.turn_view(&id, turn).unwrap());
        assert!(updated.active().unwrap().current_tokens().content.is_some());
    }
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, reply).unwrap());
    assert_eq!(finished.active().unwrap().content(), "Hello there.");
}

#[test]
fn a_send_formats_the_sent_content_and_the_reply() {
    let runtime = runtime("send-formatting");
    stage(&runtime, json!({}));
    let values = json!({
        "normalize_whitespace": true,
        "trim_spaces": true,
        "trim_incomplete_sentences": true,
    });
    stage_context(&runtime, values);
    let (port, _requests) = koboldcpp_tokens(&["All done. And th", "en"]);
    let id = brief_koboldcpp_chat(&runtime, port);
    send(&runtime, &id, "  first\n\n\n\nsecond  ");
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.turns[0].alternates[0].content(), "first\n\nsecond");
    assert_eq!(*tail_model_message(&runtime, &id).content, "All done.");
}

#[test]
fn a_send_with_nothing_to_send_replies_to_the_transcript() {
    let runtime = runtime("send-empty");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Go on."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let events = send(&runtime, &id, "");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.item_count(), 2);
    assert_eq!(chat.turns[1].alternates[0].content(), "Go on.");
}

#[test]
fn a_sysgen_replies_as_the_system_to_a_prompt_it_does_not_keep() {
    let name = "sysgen";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_tokens(&["The storm ", "passes."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello.");
    let events = run(&runtime, runtime.prepare_chat_sysgen(&id, "Describe the {{char}}.").unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let body = requests.try_iter().find(|(path, _)| path == "/api/extra/generate/stream").unwrap().1;
    let prompt = serde_json::from_str::<Value>(&body).unwrap()["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("System:\nDescribe the Assistant.\n\n"), "{prompt}");
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.item_count(), 2, "the prompt is not kept");
    let message = tail_model_message(&runtime, &id);
    assert_eq!(
        (message.role, &*message.participant, message.content.as_str()),
        (Role::System, "System", "The storm passes.")
    );
    assert_eq!(read_record(&runtime, &id, message.id).unwrap()["request_type"], "sysgen");
    let snapshot = itemize(&runtime, &id, message.id).prompt.unwrap().snapshot;
    assert_eq!(snapshot.request_type.label(), "/sysgen");
    assert_eq!(snapshot.plan.candidates.last().unwrap().content, "Describe the Assistant.");
}

#[test]
fn enter_in_the_preview_sends_the_prompt_it_froze_unless_it_froze_without_a_window_keeping_its_lore_rolls() {
    let runtime = runtime("preview-send");
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_tokens(&["OK."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let rolled = settings_patch!(system_prompt: Some(Some("Roll {{roll::1d1000000000}}.".to_owned())));
    runtime.update_chat_settings(&id, &rolled).unwrap();
    let preview = runtime.inspect_chat_send(&id, "I roll {{roll::1d1000000000}}.").unwrap();
    let Previewed::Send(Some(draft)) = &preview.previewed else { panic!("a draft: {:?}", preview.previewed) };
    let typed = draft.alternates[0].clone();
    assert!(typed.content().starts_with("I roll ") && !typed.content().contains("{{"), "{}", typed.content());
    let events = run(&runtime, runtime.prepare_preview(&id, preview.clone()).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let body = requests.try_iter().find(|(path, _)| path == "/api/extra/generate/stream").unwrap().1;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["prompt"], preview.prompt.artifact.as_str());
    let chat = live_chat(&runtime, &id);
    let sent = chat.find_message(typed.id()).unwrap();
    assert_eq!((sent.content(), sent.time_created()), (typed.content(), typed.time_created()), "the draft is sent");
    let reply = tail_model_message(&runtime, &id);
    assert_eq!(itemize(&runtime, &id, reply.id).prompt.unwrap().snapshot.id, preview.prompt.snapshot.id);

    stage_rain_book(&runtime);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let mut preview = runtime.inspect_chat_send(&id, "Hi.").unwrap();
    assert_eq!(preview.prompt.snapshot.budget, None);
    roll_rain(&mut preview.prompt.snapshot, 7);
    let events = run(&runtime, runtime.prepare_preview(&id, preview.clone()).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let sent = itemize(&runtime, &id, tail_model_message(&runtime, &id).id).prompt.unwrap().snapshot;
    assert!(sent.id != preview.prompt.snapshot.id && sent.budget.is_some(), "planned again within the window");
    assert_eq!(rain_trigger(&sent), "Constant, rolled 7 of 30%", "keeping the preview's lore rolls");
}

#[test]
fn a_reopened_chat_reads_its_lore_periods_from_the_file_for_previews_and_sends() {
    let runtime = runtime("lore-timed-reopen");
    stage(&runtime, json!({}));
    stage_rows(&runtime, json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    let dragon = json!([{"keys": ["dragon"], "sticky": 4, "content": "A dragon circles."}]);
    runtime.save_library_object(Kind::LoreBook, None, "World", &map(json!({"entries": dragon}))).unwrap();
    let books = map(json!({"lore_books": ["World"]}));
    runtime.save_library_object(Kind::Character, Some("Assistant"), "Assistant", &books).unwrap();
    let (port, _requests) = koboldcpp_tokens(&["OK."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    assert!(matches!(outcome(&send(&runtime, &id, "A dragon lands.")), StreamEvent::Finished { .. }));
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    runtime.open_chat(&id).unwrap();
    let sticky = "Sticky, 2 more messages";
    let preview = runtime.inspect_chat_send(&id, "Hello.").unwrap();
    assert_eq!(rain_trigger(&preview.prompt.snapshot), sticky, "the preview");
    assert!(matches!(outcome(&send(&runtime, &id, "Hello.")), StreamEvent::Finished { .. }));
    let sent = itemize(&runtime, &id, tail_model_message(&runtime, &id).id).prompt.unwrap().snapshot;
    assert_eq!(rain_trigger(&sent), sticky, "the send");
}

#[test]
fn a_send_needs_a_provider() {
    let runtime = runtime("send-no-provider");
    let id = runtime.create_chat(None);
    let error = runtime.prepare_chat_send(&id, "Hi.").unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    assert_eq!(live_chat(&runtime, &id).item_count(), 0);
}

#[test]
fn an_empty_reply_is_discarded() {
    let runtime = runtime("discard");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp(|| events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert!(deltas(&events).is_empty());
    assert!(
        matches!(outcome(&events), StreamEvent::Discarded { chat_id, turn: None, stopped: false } if *chat_id == id)
    );
    let sent = tail_turn(&runtime, &id).id;
    let reply = turn_of(&events, 2, "start").id;
    assert_eq!(sequence(&events), [("append", sent), ("update", sent), ("start", reply), ("discarded", Uuid::nil())]);
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn a_temporary_chat_records_nothing() {
    let name = "temporary";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        system_prompt: Some(Some("Temporary.".to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(&runtime, &id, json!({"address": "127.0.0.1", "port": port, "context_size": 8192}));
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(read_record(&runtime, &id, message.id), None);
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    let prompt = itemization.prompt.unwrap();
    assert!(prompt.artifact.contains("Hello there."));
    assert_eq!(prompt.items.len(), 2);
}

#[test]
fn a_generated_prompt_is_held_until_the_chat_closes() {
    let runtime = runtime("held-snapshot");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let message = tail_model_message(&runtime, &id);
    assert!(live_chat(&runtime, &id).prompt_snapshots.contains_key(&message.id));
    assert_eq!(itemize(&runtime, &id, message.id).status, ItemizationStatus::InMemory, "until it is written");
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(itemize(&runtime, &id, message.id).status, ItemizationStatus::Recorded);
    let sql = "DELETE FROM text WHERE hash = unhex(?1)";
    connection(&runtime, &id).execute(sql, [record["inputs_hash"].as_str().unwrap()]).unwrap();
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert!(itemization.prompt.unwrap().artifact.contains("Hello there."));
    runtime.close_chat(&id).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(itemize(&runtime, &id, message.id).status, ItemizationStatus::Unavailable);
}

#[test]
fn the_context_usage_measures_the_last_prompt_against_the_window() {
    let runtime = runtime("context-usage");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = runtime.create_chat(None);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, None));
    let id = brief_koboldcpp_chat(&runtime, port);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, Some(8192)));
    send(&runtime, &id, "Hello there.");
    let first = tail_model_message(&runtime, &id);
    let total = |message: Uuid| itemize(&runtime, &id, message).prompt.map(|prompt| prompt.overview.total);
    let earlier = runtime.context_usage(&id).unwrap();
    assert_eq!((earlier.used, earlier.size), (total(first.id), Some(8192)));
    send(&runtime, &id, "And again, at more length than before.");
    let second = tail_model_message(&runtime, &id);
    let asked = live_chat(&runtime, &id).turns.iter().rev().nth(1).unwrap().active().unwrap().id();
    assert!(total(second.id) > total(first.id));
    let before = runtime.context_usage(&id).unwrap();
    assert_eq!(before.used, total(second.id));
    runtime.close_chat(&id).unwrap();
    assert!(runtime.context_usage(&id).is_err());
    assert_eq!(runtime.flush(), Vec::<String>::new());
    runtime.open_chat(&id).unwrap();
    assert!(live_chat(&runtime, &id).prompt_snapshots.is_empty());
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        before,
        "a reopened chat reads its last prompt back from its records"
    );
    let named = "UPDATE message SET record = (SELECT record FROM message WHERE id = ?2) WHERE id = ?1";
    let cleared = "UPDATE message SET record = NULL WHERE id = ?1";
    runtime.close_chat(&id).unwrap();
    let database = connection(&runtime, &id);
    database.execute(named, [asked.as_bytes(), second.id.as_bytes()]).unwrap();
    database.execute(cleared, [second.id.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        before,
        "a record counts while a message other than its own names it"
    );
    runtime.close_chat(&id).unwrap();
    connection(&runtime, &id).execute(cleared, [asked.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        earlier,
        "a record no message names is passed over for an older one"
    );
    connection(&runtime, &id).execute("UPDATE record SET data = 'not a record'", []).unwrap();
    assert_eq!(
        runtime.context_usage(&id).unwrap(),
        earlier,
        "the total is held from the load, the records not read again"
    );
}

#[test]
fn reasoning_is_split_from_the_content_and_both_are_timed() {
    let runtime = runtime("reasoning");
    stage(&runtime, json!({}));
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}));
    let chunks = koboldcpp_stream(&["<thi", "nk>Plan", " it.</th", "ink>Answer."]);
    let delay = Duration::from_millis(150);
    let (port, _requests) = koboldcpp(move || {
        let chunks = chunks.iter().map(|chunk| (delay, chunk.clone()));
        Answer::Events(chunks.collect(), Duration::ZERO)
    });
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("", "Plan"), ("", " it."), ("Answer.", "")]);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Answer.");
    assert_eq!(message.reasoning.as_str(), "Plan it.");
    assert_eq!(message.reasoning_tokens, 9);
    assert!(message.reasoning_hash.is_some());
    assert!(message.timing.reasoning_duration >= 0.1, "{message:?}");
    assert!(message.timing.content_duration >= 0.1, "{message:?}");
    let reasoning = events.iter().find_map(|event| match event {
        StreamEvent::Delta { timing, .. } => Some((timing.reasoning_duration, timing.reply_received_time)),
        _ => None,
    });
    assert_eq!(reasoning, Some((0.0, message.timing.reply_received_time)));
}

#[test]
fn a_partial_delimiter_is_flushed_when_the_stream_ends() {
    let runtime = runtime("reasoning-flush");
    stage(&runtime, json!({}));
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}));
    let (port, _requests) = koboldcpp_tokens(&["Hi <th"]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("Hi ", ""), ("<th", "")]);
    assert_eq!(*tail_model_message(&runtime, &id).content, "Hi <th");
}

#[test]
fn reasoning_is_not_split_without_both_delimiters() {
    let runtime = runtime("reasoning-off");
    stage(&runtime, json!({}));
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>"}));
    let (port, _requests) = koboldcpp_tokens(&["<think>Plan."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    send(&runtime, &id, "Hello there.");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.reasoning.as_str()), ("<think>Plan.", ""));
}

#[test]
fn rewrite_rules_change_the_finished_reply_and_its_reasoning_once_while_the_stream_stays_raw() {
    let runtime = runtime("regex-reply");
    stage(&runtime, json!({}));
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}));
    for (name, rule) in [
        ("Mood", json!({"pattern": "/ \\[mood\\]/g", "applies_to": ["replies"]})),
        ("Shout", json!({"pattern": "/^Answer/", "replacement": "Answer!", "applies_to": ["replies"]})),
        ("Plan", json!({"pattern": "/^Plan/", "replacement": "Plan!", "applies_to": ["reasoning"]})),
    ] {
        let mut values = map(rule);
        values.insert("global".to_owned(), json!(true));
        runtime.save_library_object(Kind::RegexScript, None, name, &values).unwrap();
    }
    let (port, _requests) = koboldcpp_tokens(&["<think>Plan it.</think>Answer [mood]."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello [mood] there.");
    assert_eq!(deltas(&events), [("Answer [mood].", "Plan it.")], "streamed raw");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.reasoning.as_str()), ("Answer!.", "Plan! it."));
    run(&runtime, runtime.prepare_chat_continue(&id, tail_turn(&runtime, &id).id).unwrap());
    let message = tail_model_message(&runtime, &id);
    let continued = (message.content.as_str(), message.reasoning.as_str());
    assert_eq!(
        continued,
        ("Answer!.Answer.", "Plan! it.Plan it."),
        "the kept text is not rewritten again and anchors see the whole text"
    );
}

#[test]
fn a_failed_write_keeps_the_reply_and_retries() {
    let runtime = runtime("write-failure");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Kept."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let path = scratch::saved(&runtime, &id);
    scratch::writable(&path, false);
    let events = send(&runtime, &id, "Hi.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Kept.");
    let events = runtime.stream_events();
    let mark = logs::mark();
    let failures = runtime.flush();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].starts_with("Could not save User / Assistant: "), "{}", failures[0]);
    let failed = events.try_iter().find_map(|event| match event {
        StreamEvent::WriteFailed { chat_id, error } => Some((chat_id, error.to_string())),
        _ => None,
    });
    assert_eq!(failed, Some((id.clone(), failures[0].clone())));
    assert_eq!(runtime.flush(), failures, "retried on the next write");
    let reported = events.try_iter().any(|event| matches!(event, StreamEvent::WriteFailed { .. }));
    assert!(!reported, "and reported once until a write succeeds");
    assert_eq!(logs::reports_since(mark, &id).len(), 1, "and logged once");
    assert!(live_chat(&runtime, &id).unsaved(), "kept to retry");
    scratch::writable(&path, true);
    assert!(read_record(&runtime, &id, message.id).is_some(), "written on the next try");
    assert_eq!(Store::new(&path).open().unwrap(), live_chat(&runtime, &id).to_bundle());
}

#[test]
fn a_refused_generation_is_logged_once_without_the_api_key() {
    let runtime = runtime("refusal-log");
    stage(&runtime, json!({}));
    let error = fixture("openrouter/error.json");
    let (port, _requests, _calls) = openrouter(move |_| Answer::Body(404, error.clone()));
    let mark = logs::mark();
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    let events = send_openrouter(&runtime, &id, port);
    let message = "No endpoints found matching your data policy.";
    assert_eq!(failure(&events), message);
    let reports = logs::reports_since(mark, message);
    assert_eq!(reports, [format!("ERROR ashyo::runtime::streaming Generation in chat {id} failed: {message}")]);
    assert!(logs::lines_since(mark).iter().all(|line| !line.contains(STUB_KEY)));
}

#[test]
fn a_down_endpoint_is_warned_of_once_across_sends() {
    let runtime = runtime("refused-endpoint-log");
    stage(&runtime, json!({}));
    let port = closed_port();
    let id = brief_koboldcpp_chat(&runtime, port);
    let mark = logs::mark();
    send(&runtime, &id, "Hello there.");
    send(&runtime, &id, "Are you there?");
    let label = format!("127.0.0.1:{port}");
    let warnings: Vec<String> =
        logs::reports_since(mark, &label).into_iter().filter(|line| line.starts_with("WARN ")).collect();
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    assert!(warnings[0].starts_with(&format!("WARN ashyo::transport::endpoint {label} failed probe 1")));
}

#[test]
fn a_swipe_generates_another_alternate_of_the_tail_turn() {
    let name = "swipe";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_tokens(&["Another take."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_swipe(&id, turn.id).unwrap();
    let events = run(&runtime, generation);
    assert!(matches!(outcome(&events), StreamEvent::Finished { turn: kept, .. } if kept.id == turn.id));
    let swiped = tail_turn(&runtime, &id);
    assert_eq!(swiped.id, turn.id);
    assert_eq!(swiped.item_count(), 2);
    assert_eq!(swiped.active_message, Some(1));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Another take.");
    assert_eq!(message.role, Role::Assistant);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion_swipe");
    assert_eq!(record["skipped_turn_id"], json!(turn.id));
    let (_, prompt) = requests.try_iter().find(|(path, _)| path == "/api/extra/generate/stream").unwrap();
    assert!(!prompt.contains("First take."));
}

#[test]
fn a_swipe_streams_from_its_preview_to_the_swiped_turn() {
    let runtime = runtime("swipe-events");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Another", " take."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let ids = turn_ids(&runtime, &id);
    let &[ref earlier @ .., swiped] = &ids[..] else {
        panic!("turns");
    };
    let source = runtime.turn_view(&id, swiped).unwrap();
    let generation = runtime.prepare_chat_swipe(&id, swiped).unwrap();
    let events = run(&runtime, generation);
    let mut expected = vec![("start", swiped)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([("delta", swiped), ("delta", swiped), ("finished", swiped)]);
    assert_eq!(sequence(&events), expected);
    let preview = turn_of(&events, 0, "start");
    assert_eq!((preview.index, preview.active_message, preview.message_count()), (3, Some(1), 2));
    let message = preview.active().unwrap();
    assert_eq!(message.content(), "");
    assert_ne!(message.id(), source.active().unwrap().id());
    for (index, &turn) in earlier.iter().enumerate() {
        let updated = turn_of(&events, 1 + index, "update");
        assert_eq!(updated, &runtime.turn_view(&id, turn).unwrap());
    }
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, swiped).unwrap());
    assert_eq!(finished.active().unwrap().id(), message.id());
    assert_eq!(finished.active().unwrap().content(), "Another take.");
}

#[test]
fn a_discarded_swipe_carries_the_swiped_turn_as_it_stands() {
    let runtime = runtime("swipe-discard");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp(|| events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let events = run(&runtime, runtime.prepare_chat_swipe(&id, turn.id).unwrap());
    let sequence = sequence(&events);
    assert_eq!(sequence.first(), Some(&("start", turn.id)));
    assert_eq!(sequence.last(), Some(&("discarded", turn.id)));
    let discarded = turn_of(&events, events.len() - 1, "discarded");
    assert_eq!(discarded, &runtime.turn_view(&id, turn.id).unwrap());
    assert_eq!(discarded.message_count(), 1);
}

#[test]
fn a_swipe_keeps_the_role_of_the_message_it_replaces() {
    let runtime = runtime("swipe-role");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Rephrased."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let turn = tail_turn(&runtime, &id);
    run(&runtime, runtime.prepare_chat_swipe(&id, turn.id).unwrap());
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.role, Role::User);
    let chat = live_chat(&runtime, &id);
    assert_eq!(&*message.participant, chat.state.participants.persona.preset);
}

#[test]
fn a_swipe_no_longer_at_the_tail_finishes_unsent() {
    let runtime = runtime("swipe-not-tail");
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_tokens(&["Unused."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_swipe(&id, turn.id).unwrap();
    add_user_turn(&runtime, &id, "Never mind.");
    let events = run(&runtime, generation);
    match &events[..] {
        [StreamEvent::Finished { turn: kept, .. }] => {
            assert_eq!(kept, &runtime.turn_view(&id, turn.id).unwrap());
        }
        events => panic!("{events:?}"),
    }
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.find_turn(turn.id).unwrap().item_count(), 1);
    assert!(paths(&requests).is_empty());
}

#[test]
fn a_continue_appends_to_the_target_message_in_place() {
    let name = "continue";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&[" The dawn ", "lingered."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let turn = tail_turn(&runtime, &id);
    let before = tail_model_message(&runtime, &id);
    let turn_count = live_chat(&runtime, &id).item_count();
    let generation = runtime.prepare_chat_continue(&id, turn.id).unwrap();
    let events = run(&runtime, generation);
    assert!(matches!(outcome(&events), StreamEvent::Finished { turn: kept, .. } if kept.id == turn.id));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(
        *message.content,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself. \
         The dawn lingered."
    );
    assert_eq!(message.id, before.id);
    assert!(message.time_modified.is_some());
    assert_eq!(live_chat(&runtime, &id).item_count(), turn_count);
    assert_eq!(tail_turn(&runtime, &id).item_count(), 1);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion_continue");
}

#[test]
fn a_continue_trims_the_message_and_grows_its_usage() {
    let runtime = runtime("continue-bases");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&[" More."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    let message_id = add_turn(&runtime, &id, |chat| {
        let mut message = ModelMessage::new(chat, &Config::default());
        message.content = Arc::new("  Some.  \n".into());
        message.timing.content_duration = 5.0;
        message.completion_tokens = 7;
        Message::Model(Box::new(message))
    });
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_continue(&id, turn.id).unwrap();
    let events = run(&runtime, generation);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.id, message_id);
    assert_eq!(*message.content, "Some. More.");
    assert!(message.timing.content_duration >= 5.0);
    assert_eq!(message.completion_tokens, "Some. More.".chars().count() as u32 + 1);
    let delta = events.iter().find(|event| matches!(event, StreamEvent::Delta { .. }));
    match delta {
        Some(StreamEvent::Delta { timing, .. }) => assert!(timing.content_duration >= 5.0),
        event => panic!("{event:?}"),
    }
}

#[test]
fn a_continue_retried_after_an_overflow_still_grows_its_usage() {
    let runtime = runtime("continue-overflow");
    stage(&runtime, json!({}));
    let calls = AtomicUsize::new(0);
    let (port, _requests) = serve(move |_, _| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => rejection("Maximum context length exceeded.", 400),
        _ => compatible_events(&[
            json!({"choices": [{"text": " More."}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 20, "completion_tokens": 3}}),
        ]),
    });
    let connection = json!({"protocol": "text_completions", "model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, &format!("http://127.0.0.1:{port}/v1"), connection);
    add_user_turn(&runtime, &id, "Hello there.");
    add_turn(&runtime, &id, |chat| {
        let mut message = ModelMessage::new(chat, &Config::default());
        message.content = Arc::new("Some.".into());
        message.timing.content_duration = 5.0;
        message.completion_tokens = 7;
        Message::Model(Box::new(message))
    });
    run(&runtime, runtime.prepare_chat_continue(&id, tail_turn(&runtime, &id).id).unwrap());
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Some. More.");
    assert_eq!(message.completion_tokens, 10);
    assert!(message.timing.content_duration >= 5.0);
}

#[test]
fn a_continue_streams_on_from_the_trimmed_turn() {
    let runtime = runtime("continue-events");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&[" The dawn ", "lingered."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    add_model_turn(&runtime, &id, "  It was late.  \n");
    let ids = turn_ids(&runtime, &id);
    let &[ref earlier @ .., continued] = &ids[..] else {
        panic!("turns");
    };
    let generation = runtime.prepare_chat_continue(&id, continued).unwrap();
    let events = run(&runtime, generation);
    let mut expected = vec![("start", continued)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([("delta", continued), ("delta", continued), ("finished", continued)]);
    assert_eq!(sequence(&events), expected);
    let started = turn_of(&events, 0, "start");
    assert_eq!((started.index, started.message_count()), (4, 1));
    let mut shown = started.active().unwrap().content().to_owned();
    assert_eq!(shown, "It was late.");
    for (content, _) in deltas(&events) {
        shown.push_str(content);
    }
    assert_eq!(shown, "It was late. The dawn lingered.");
    let finished = turn_of(&events, events.len() - 1, "finished");
    assert_eq!(finished, &runtime.turn_view(&id, continued).unwrap());
    assert_eq!(finished.active().unwrap().content(), shown);
}

fn moved_chat(name: &str) -> (Runtime, String) {
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hi."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    send(&runtime, &id, "Hello.");
    send(&runtime, &id, "Again.");
    assert_eq!(runtime.flush(), Vec::<String>::new());
    (runtime, id)
}

fn path(runtime: &Runtime, id: &str) -> Vec<Turn> {
    live_chat(runtime, id).path().into_iter().map(|turn| Turn::clone(turn)).collect()
}

fn saved_marks(runtime: &Runtime, id: &str) -> Vec<(Uuid, bool)> {
    let bundle = Store::new(scratch::saved(runtime, id)).open().unwrap();
    let messages = bundle.turns.iter().flat_map(|turn| &turn.alternates);
    messages.map(|message| (message.id(), message.moved())).collect()
}

#[test]
fn a_move_keeps_each_replys_record_under_its_marked_copy() {
    let name = "move-copies";
    let (runtime, id) = moved_chat(name);
    let [_, reply, second, _] = <[Turn; 4]>::try_from(path(&runtime, &id)).unwrap();
    let reply_id = reply.alternates[0].id();
    let rows = |runtime: &Runtime| {
        let connection = connection(runtime, &id);
        let count = |table: &str| {
            let sql = format!("SELECT count(*) FROM {table}");
            connection.query_row(&sql, [], |row| row.get::<_, i64>(0)).unwrap()
        };
        (count("message"), count("text"), count("record"))
    };
    let (messages, texts, records) = rows(&runtime);
    let before = itemize(&runtime, &id, reply_id);
    assert!(!before.moved);
    runtime.branch(&id, &Branching::Move(vec![second.id], 1)).unwrap();
    assert_eq!(rows(&runtime), (messages + 2, texts, records), "two copies in, the tail shared, no new text or record");
    let moved = path(&runtime, &id);
    let copy_id = moved[2].alternates[0].id();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let copied = itemize(&runtime, &id, copy_id);
    assert_eq!(copied.status, ItemizationStatus::Recorded);
    assert!(copied.moved);
    let (copied, before) = (copied.prompt.unwrap(), before.prompt.unwrap());
    assert_eq!((copied.snapshot, copied.artifact), (before.snapshot, before.artifact));
    let record = read_record(&runtime, &id, copy_id).unwrap();
    assert_eq!(record, read_record(&runtime, &id, reply_id).unwrap(), "the copy shares the original's record");
    assert!(saved_marks(&runtime, &id).contains(&(copy_id, true)));
}

#[test]
fn a_moved_reply_stays_marked_until_a_new_generation() {
    let (runtime, id) = moved_chat("move-generation");
    let reply = path(&runtime, &id)[1].id;
    runtime.branch(&id, &Branching::Move(vec![reply], 3)).unwrap();
    let moved = path(&runtime, &id).remove(3);
    let (copy, copy_id) = (moved.id, moved.alternates[0].id());
    run(&runtime, runtime.prepare_chat_swipe(&id, copy).unwrap());
    let swipe = tail_model_message(&runtime, &id);
    assert!(!swipe.moved, "a swipe is a new message");
    let swiped = read_record(&runtime, &id, swipe.id).unwrap();
    assert_eq!((&swiped["request_type"], &swiped["message_id"]), (&json!("completion_swipe"), &json!(swipe.id)));
    assert!(live_chat(&runtime, &id).find_message(copy_id).unwrap().moved());

    runtime.swipe_turn(&id, copy, Direction::Left).unwrap();
    run(&runtime, runtime.prepare_chat_continue(&id, copy).unwrap());
    let continued = tail_model_message(&runtime, &id);
    assert_eq!((continued.id, continued.moved), (copy_id, false));
    assert_eq!(read_record(&runtime, &id, copy_id).unwrap()["request_type"], "completion_continue");
}

#[test]
fn a_swipe_or_continue_of_a_shared_turn_changes_only_the_active_branch_s_copy() {
    let said = |turn: &Turn| turn.alternates.iter().map(|message| message.content().to_owned()).collect::<Vec<_>>();
    for continued in [false, true] {
        let (runtime, id) = moved_chat(&format!("shared-target-{continued}"));
        let tail = path(&runtime, &id)[3].clone();
        let tail = (tail.id, tail.alternates[0].id());
        let spaced = |live: &mut Message| {
            if let Message::Model(message) = live {
                message.content = Arc::new("Hi.  \n".into());
            }
        };
        runtime.with_chat(&id, |chat| chat.change_message(tail.0, tail.1, spaced)).unwrap().unwrap();
        let reply = path(&runtime, &id)[1].id;
        runtime.branch(&id, &Branching::Delete(vec![reply])).unwrap();
        let shared = path(&runtime, &id).remove(2);
        let generation = match continued {
            false => runtime.prepare_chat_swipe(&id, shared.id),
            true => runtime.prepare_chat_continue(&id, shared.id),
        };
        let events = run(&runtime, generation.unwrap());
        let own = path(&runtime, &id).remove(2);
        assert!(own.id != shared.id && said(&own) != said(&shared), "continued {continued}: the change on a copy");
        if continued {
            let at = events.iter().rposition(|event| matches!(event, StreamEvent::Start { .. })).unwrap();
            let StreamEvent::Start { turn: copy, .. } = &events[at] else { unreachable!() };
            let mut shown = copy.active().unwrap().content().to_owned();
            for event in &events[at..] {
                if let StreamEvent::Delta { content, .. } = event {
                    shown.push_str(content);
                }
            }
            assert_eq!((copy.was, shown.as_str()), (Some(shared.id), "Hi.Hi."), "the copy shown");
            assert_eq!(said(&own), ["Hi.Hi."]);
        }
        let left = live_chat(&runtime, &id).find_turn(shared.id).unwrap().clone();
        assert_eq!(said(&left), said(&shared), "continued {continued}: the branch it was shared with as it was");
    }
}

fn continue_failure(runtime: &Runtime, id: &str) -> String {
    let turn = tail_turn(runtime, id);
    runtime.prepare_chat_continue(id, turn.id).unwrap_err().to_string()
}

#[test]
fn a_continue_refuses_an_unsupported_connection_or_message() {
    let runtime = runtime("continue-refusals");
    stage(&runtime, json!({}));
    let id = stub_openrouter_chat(&runtime, LLAMA);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(continue_failure(&runtime, &id), "Continuing a message requires a text-completions connection.");
    let id = brief_koboldcpp_chat(&runtime, 5001);
    populate(&runtime, &id, populate_standard_transcript);
    let older = live_chat(&runtime, &id).turns[1].id;
    let error = runtime.prepare_chat_continue(&id, older).unwrap_err();
    assert_eq!(error.to_string(), "Only the newest message can be continued.");
    add_user_turn(&runtime, &id, "One more question.");
    assert_eq!(continue_failure(&runtime, &id), "Only a model message can be continued.");
    add_model_turn(&runtime, &id, "   ");
    assert_eq!(continue_failure(&runtime, &id), "There is nothing to continue.");
}

fn spawn(runtime: &Arc<Runtime>, generation: Generation) -> (Receiver<StreamEvent>, thread::JoinHandle<()>) {
    let events = runtime.stream_events();
    let streaming = Arc::clone(runtime);
    let worker = thread::spawn(move || streaming.stream(generation));
    (events, worker)
}

fn held_stream(tokens: &[&str]) -> Answer {
    let chunks = tokens.iter().map(|token| (Duration::ZERO, format!("data: {}\n\n", json!({"token": token}))));
    Answer::Events(chunks.collect(), Duration::from_secs(5))
}

fn koboldcpp_holding(tokens: &'static [&'static str]) -> (u16, Receiver<(String, String)>) {
    koboldcpp(move || held_stream(tokens))
}

const WAIT: Duration = Duration::from_secs(5);

fn spawn_send(runtime: &Arc<Runtime>, id: &str, content: &str) -> (Receiver<StreamEvent>, thread::JoinHandle<()>) {
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, content).unwrap();
    let streaming = Arc::clone(runtime);
    let worker = thread::spawn(move || streaming.stream(generation));
    (events, worker)
}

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
fn stopping_keeps_the_partial_reply_and_aborts_the_backend() {
    let name = "stop";
    let runtime = Arc::new(runtime(name));
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_holding(&["Partial reply."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    let mut received = until_delta(&events);
    let streaming = live_chat(&runtime, &id);
    assert!(streaming.streaming);
    assert!(streaming.active_request.is_some());
    assert_eq!(streaming.item_count(), 1);
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    received.extend(events.try_iter());
    let [sent, reply] = turn_ids(&runtime, &id)[..] else {
        panic!("a sent turn and a reply");
    };
    let expected = [("append", sent), ("update", sent), ("start", reply), ("delta", reply), ("stopped", reply)];
    assert_eq!(sequence(&received), expected);
    assert!(matches!(&received[4], StreamEvent::Stopped { chat_id, .. } if *chat_id == id));
    assert_eq!(turn_of(&received, 4, "stopped"), &runtime.turn_view(&id, reply).unwrap());
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Partial reply.");
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    assert_eq!((message.completion_tokens, message.content_tokens), (15, Some(14)), "a stopped reply is counted");
    assert!(read_record(&runtime, &id, message.id).is_some());
    assert_idle(&runtime, &id);
    assert!(asked_to_abort(&requests));
    let error = runtime.stop_streaming(&id).unwrap_err();
    assert_eq!(error.to_string(), "Chat is not streaming.");
}

#[test]
fn a_reply_reaching_a_line_the_persona_speaks_ends_there_finished_and_aborts_the_backend() {
    let runtime = runtime("persona-line");
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_holding(&["Hi.", "\nUser", ": More.", " Even more."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let started = Instant::now();
    let events = send(&runtime, &id, "Hello there.");
    assert!(started.elapsed() < WAIT, "the held stream was let go");
    assert_eq!(deltas(&events), [("Hi.", "")]);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.finish_reason.as_deref()), ("Hi.", Some("stop")));
    assert!(asked_to_abort(&requests));
    assert_idle(&runtime, &id);
}

#[test]
fn a_switch_or_restart_mid_reply_is_refused_and_the_reply_lands_at_the_leaf() {
    let runtime = Arc::new(runtime("switch-streaming"));
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_holding(&["Partial reply."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Earlier.");
    let earlier = tail_turn(&runtime, &id).id;
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    let sent = tail_turn(&runtime, &id).id;
    let refused = |result: ashyo::runtime::Result<()>| matches!(result, Err(Error::Chat(e)) if e.is_refusal());
    assert!(refused(runtime.switch_leaf(&id, Some(&Spot::owned(earlier)))), "a switch");
    assert!(refused(runtime.restart_chat(&id)), "a restart");
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    let reply = turn_of(&received, received.len() - 1, "stopped");
    assert_eq!(reply.index, 2);
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.find_turn(reply.id).unwrap().parent, Some(sent));
    assert_eq!(chat.leaf(), Some(reply.id), "the reply the leaf");
    assert_idle(&runtime, &id);
}

#[test]
fn stopping_before_any_text_discards_the_reply() {
    let runtime = Arc::new(runtime("stop-empty"));
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_holding(&[]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    let mut received = Vec::new();
    while !matches!(received.last(), Some(StreamEvent::Start { .. })) {
        received.push(events.recv_timeout(WAIT).unwrap());
    }
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    let events: Vec<StreamEvent> = received.into_iter().chain(events.try_iter()).collect();
    let sent = tail_turn(&runtime, &id).id;
    let reply = match &events[2] {
        StreamEvent::Start { turn, .. } => turn.id,
        event => panic!("{event:?}"),
    };
    assert_eq!(sequence(&events), [("append", sent), ("update", sent), ("start", reply), ("discarded", Uuid::nil())]);
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
}

#[test]
fn stopping_a_swipe_or_continue_still_preparing_sends_nothing_and_leaves_the_chat_as_it_was() {
    for continued in [false, true] {
        let runtime = runtime(&format!("stop-preparing-{continued}"));
        stage(&runtime, json!({}));
        let (port, requests) = koboldcpp_tokens(&["Another take."]);
        let id = brief_koboldcpp_chat(&runtime, port);
        add_user_turn(&runtime, &id, "Hello there.");
        add_model_turn(&runtime, &id, "First take.  \n");
        let first = path(&runtime, &id)[0].id;
        runtime.branch(&id, &Branching::Delete(vec![first])).unwrap();
        assert_eq!(runtime.flush(), Vec::<String>::new());
        let before = live_chat(&runtime, &id).turns.clone();
        let turn = path(&runtime, &id).remove(0);
        let generation = match continued {
            false => runtime.prepare_chat_swipe(&id, turn.id),
            true => runtime.prepare_chat_continue(&id, turn.id),
        };
        runtime.stop_streaming(&id).unwrap();
        let events = run(&runtime, generation.unwrap());
        assert!(
            matches!(outcome(&events), StreamEvent::Discarded { turn: Some(kept), stopped: true, .. } if kept.id == turn.id)
        );
        assert_eq!(live_chat(&runtime, &id).turns, before, "continued {continued}: the shared turn as it was");
        assert!(!live_chat(&runtime, &id).unsaved(), "continued {continued}: nothing to write");
        assert!(requests.try_iter().all(|(path, _)| path != "/api/extra/generate/stream"));
        assert_idle(&runtime, &id);
    }
}

#[test]
fn stopping_a_send_gathering_from_an_unanswering_backend_discards_it_at_once() {
    let runtime = Arc::new(runtime("stop-gathering"));
    stage(&runtime, json!({}));
    let (listener, _filling) = unanswering_listener();
    let id = brief_koboldcpp_chat(&runtime, listener.local_addr().unwrap().port());
    let mark = logs::mark();
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    thread::sleep(Duration::from_millis(200));
    let stopped = std::time::Instant::now();
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(1), "{:?}", stopped.elapsed());
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(
        matches!(&received[..], [StreamEvent::Append { .. }, StreamEvent::Discarded { turn: None, stopped: true, .. }]),
        "{received:?}"
    );
    assert_idle(&runtime, &id);
    assert_eq!(logs::reports_since(mark, &id), Vec::<String>::new());
}

#[test]
fn stopping_a_send_while_its_prompt_is_planned_sends_nothing_and_discards_it() {
    let runtime = Arc::new(runtime("stop-planning"));
    stage(&runtime, json!({}));
    let planning = Arc::new(Mutex::new(None::<String>));
    let (stopper, stopping) = (Arc::clone(&runtime), Arc::clone(&planning));
    let (port, requests) = serve(move |path, body| match path {
        "/api/v1/model" => Answer::Body(200, r#"{"result":"koboldcpp/stub-model"}"#.to_owned()),
        "/api/extra/tokencount" => {
            let body: Value = serde_json::from_str(body).unwrap();
            let prompt = body["prompt"].as_str().unwrap();
            if prompt.ends_with("Assistant:\n")
                && let Some(id) = &*stopping.lock().unwrap()
            {
                stopper.cancel_streaming(id).unwrap();
            }
            Answer::Body(200, json!({"value": prompt.chars().count() + 1}).to_string())
        }
        _ => events(koboldcpp_stream(&["Never sent."])),
    });
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, |chat| populate_long_transcript(chat, 2_000));
    *planning.lock().unwrap() = Some(id.clone());
    let events = send(&runtime, &id, "Hello there.");
    let sent = tail_turn(&runtime, &id).id;
    assert_eq!(sequence(&events), [("append", sent), ("update", sent), ("discarded", Uuid::nil())]);
    assert!(paths(&requests).iter().all(|path| path != "/api/extra/generate/stream"));
    assert_eq!(live_chat(&runtime, &id).item_count(), 4_002);
    assert_idle(&runtime, &id);
}

#[test]
fn a_send_copies_none_of_the_chats_turns() {
    let runtime = runtime("send-uncopied");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["Hello."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    let stale = add_user_turn(&runtime, &id, "Earlier.");
    populate(&runtime, &id, |chat| {
        let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[0]);
        turn.alternates[0].stamp_content_tokens(99, chat::hash("Once."));
    });
    let turns = |runtime: &Runtime| runtime.with_chat(&id, |chat| Arc::as_ptr(&chat.turns)).unwrap();
    let before = turns(&runtime);
    let events = send(&runtime, &id, "Hi.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    assert_eq!(turns(&runtime), before, "the turns were copied on write");
    let restamped = live_chat(&runtime, &id).find_message(stale).unwrap().content_tokens().0;
    assert_eq!(restamped, Some(8));
}

#[test]
fn a_streaming_chat_refuses_another_generation_and_closing() {
    let runtime = Arc::new(runtime("streaming-refusals"));
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_holding(&["Partial."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "Hi.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_chat_send(&id, "Go on.").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    let refused = [
        runtime.prepare_chat_send(&id, "Again.").unwrap_err(),
        runtime.prepare_chat_swipe(&id, turn.id).unwrap_err(),
        runtime.prepare_chat_continue(&id, turn.id).unwrap_err(),
        runtime.branch(&id, &Branching::Delete(vec![turn.id])).unwrap_err(),
    ];
    for error in refused {
        assert_eq!(error.to_string(), "Streaming in progress.");
    }
    let error = runtime.close_chat(&id).unwrap_err();
    assert_eq!(error.to_string(), "Cannot close chat while streaming is in progress.");
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    runtime.close_chat(&id).unwrap();
}

#[test]
fn deleting_a_streaming_chat_stops_it_first() {
    let runtime = Arc::new(runtime("streaming-delete"));
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_holding(&["Partial."]);
    let id = brief_koboldcpp_chat(&runtime, port);
    add_user_turn(&runtime, &id, "Hello there.");
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    open_refreshed(&runtime, &id);
    let generation = runtime.prepare_chat_send(&id, "").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    runtime.delete_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    assert_quiet_stop(&events);
}

fn assert_quiet_stop(events: &Receiver<StreamEvent>) {
    let events = events.try_iter().filter(|e| !matches!(e, StreamEvent::Delta { .. }));
    let events: Vec<StreamEvent> = events.collect();
    match &events[..] {
        [StreamEvent::Stopped { .. } | StreamEvent::Discarded { turn: None, .. }] => {}
        events => panic!("{events:?}"),
    }
}

#[test]
fn shutting_down_ends_a_stream_or_a_gathering_send_quietly() {
    let (streaming, requests) = koboldcpp_holding(&["Partial."]);
    let (listener, _filling) = unanswering_listener();
    let gathering = listener.local_addr().unwrap().port();
    for (name, port) in [("streaming-shutdown", streaming), ("gathering-shutdown", gathering)] {
        let runtime = Arc::new(runtime(name));
        stage(&runtime, json!({}));
        let id = brief_koboldcpp_chat(&runtime, port);
        let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
        if port == streaming {
            until_delta(&events);
        }
        let mark = logs::mark();
        runtime.cancel_streaming(&id).unwrap();
        runtime.stop();
        worker.join().unwrap();
        let received: Vec<StreamEvent> = events.try_iter().collect();
        let ended = outcome(&received);
        assert!(matches!(ended, StreamEvent::Stopped { .. } | StreamEvent::Discarded { turn: None, .. }), "{ended:?}");
        let label = format!("127.0.0.1:{port}");
        let reports: Vec<String> = [logs::reports_since(mark, &id), logs::reports_since(mark, &label)].concat();
        assert_eq!(reports, Vec::<String>::new(), "{name}");
    }
    assert!(!paths(&requests).iter().any(|path| path == "/api/extra/abort"));
}

#[test]
fn shutting_down_ends_a_stopped_replys_count_on_a_dead_backend_at_once() {
    let runtime = Arc::new(runtime("stopped-count-shutdown"));
    stage(&runtime, json!({}));
    let dead = Arc::new(AtomicBool::new(false));
    let (hung, hangs) = mpsc::channel();
    let dying = Arc::clone(&dead);
    let (port, _requests) = serve(move |path, body| {
        if path == "/api/extra/tokencount" && dying.load(Ordering::SeqCst) {
            let _ = hung.send(());
            thread::sleep(Duration::from_secs(60));
        }
        koboldcpp_answer(path, body).unwrap_or_else(|| held_stream(&["Partial reply."]))
    });
    let id = brief_koboldcpp_chat(&runtime, port);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    dead.store(true, Ordering::SeqCst);
    runtime.stop_streaming(&id).unwrap();
    hangs.recv_timeout(WAIT).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(!worker.is_finished(), "the stop alone leaves the count waiting on the backend");
    let stopped = std::time::Instant::now();
    runtime.stop();
    worker.join().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(3), "{:?}", stopped.elapsed());
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(matches!(outcome(&received), StreamEvent::Stopped { .. }), "{received:?}");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.content_tokens), ("Partial reply.", None));
    assert_idle(&runtime, &id);
}

#[test]
fn discarding_a_streaming_temporary_chat_stops_it_first() {
    let runtime = Arc::new(runtime("streaming-discard"));
    stage(&runtime, json!({}));
    let (port, requests) = koboldcpp_holding(&["Partial."]);
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(connection_provider: Some(Some(koboldcpp::KEY)));
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(&runtime, &id, json!({"address": "127.0.0.1", "port": port, "context_size": 8192}));
    let generation = runtime.prepare_chat_send(&id, "Hello there.").unwrap();
    let (events, worker) = spawn(&runtime, generation);
    until_delta(&events);
    runtime.discard_temporary_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
    assert_quiet_stop(&events);
}

#[test]
fn a_refusal_fails_the_generation_with_the_providers_message_unretried() {
    let runtime = runtime("failure-refusal");
    stage(&runtime, json!({}));
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let (port, _requests) = koboldcpp(move || {
        *counted.lock().unwrap() += 1;
        Answer::Body(400, KOBOLDCPP_ERROR_BODY.to_owned())
    });
    let id = brief_koboldcpp_chat(&runtime, port);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(failure(&events), "Model failed to load.");
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
    let error = fixture("openrouter/error.json");
    let (port, _requests, calls) = openrouter(move |_| Answer::Body(404, error.clone()));
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "No endpoints found matching your data policy.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_idle(&runtime, &id);
}

const HTML: &str = "<html>\n<body><h1>501 Not Implemented</h1></body>\n</html>";

#[test]
fn an_unreadable_rejection_fails_naming_the_provider_and_status() {
    let runtime = runtime("failure-not-json");
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp(|| Answer::Body(501, HTML.to_owned()));
    let id = brief_koboldcpp_chat(&runtime, port);
    let mark = logs::mark();
    let message = "KoboldCPP answered 501 with no readable error.";
    assert_eq!(failure(&send(&runtime, &id, "Hello there.")), message);
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports, [format!("ERROR ashyo::runtime::streaming Generation in chat {id} failed: {message}")]);
    let log = logs::lines_since(mark).join("\n");
    assert_eq!(log.matches(HTML).count(), 1, "{log}");
    let line = log[..log.find(HTML).unwrap()].rsplit('\n').next().unwrap();
    assert!(line.starts_with("TRACE ashyo::transport::http POST "), "{line}");
    let (port, _requests, _calls) = openrouter(|_| Answer::Body(501, HTML.to_owned()));
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    let message = "OpenRouter answered 501 with no readable error.";
    assert_eq!(failure(&send_openrouter(&runtime, &id, port)), message);
    let (backend, _requests) = codex_backend(|_| Answer::Body(501, HTML.to_owned()));
    let id = logged_in_codex_chat(&runtime);
    let message = "OpenAI Codex answered 501 with no readable error.";
    assert_eq!(failure(&send_codex(&runtime, &id, backend, closed_port())), message);
}

#[test]
fn a_send_fills_a_missing_context_size() {
    let name = "retrieval-send";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests) = koboldcpp_tokens(&["OK."]);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let size = live_chat(&runtime, &id).setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, json!(13312));
    let message = tail_model_message(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["budget"]["context_size"], 13312);
    assert!(itemize(&runtime, &id, message.id).prompt.unwrap().budget.is_some());
}

#[test]
fn a_send_without_a_window_fails() {
    let runtime = runtime("retrieval-refuses");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(|path, _| match path {
        "/api/extra/true_max_context_length" => Answer::Body(200, "not json at all".to_owned()),
        _ => Answer::Body(404, String::new()),
    });
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(failure(&events).contains("context window"));
    let size = live_chat(&runtime, &id).setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, Value::Null);
    assert_idle(&runtime, &id);
}

fn compatible_events(chunks: &[Value]) -> Answer {
    let mut chunks: Vec<String> = chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect();
    chunks.push("data: [DONE]\n\n".to_owned());
    events(chunks)
}

#[test]
fn an_openai_compatible_reply_counts_the_reasoning_its_usage_leaves_out() {
    let runtime = runtime("openai-compatible-reasoning");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(|_, _| {
        compatible_events(&[
            json!({"choices": [{"delta": {"reasoning_content": "A greeting."}}]}),
            json!({"choices": [{"delta": {"content": "Hi."}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 20, "completion_tokens": 40}}),
        ])
    });
    let connection = json!({"model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, &format!("http://127.0.0.1:{port}/v1"), connection);
    send(&runtime, &id, "Hello there.");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.reasoning.as_str()), ("Hi.", "A greeting."));
    let reasoning = u32::try_from(runtime.vocabulary("llama3").unwrap().count("A greeting.").unwrap()).unwrap();
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (40 - reasoning, reasoning));
}

#[test]
fn an_openai_compatible_text_reply_counts_the_reasoning_its_stream_held_to_the_end() {
    let runtime = runtime("openai-compatible-text");
    stage(&runtime, json!({}));
    stage_instruct(&runtime, json!({"reasoning_prefix": "<think>", "reasoning_suffix": "</think>"}));
    let (port, requests) = serve(|_, _| {
        compatible_events(&[json!({"choices": [{"text": "<think>"}]}), json!({"choices": [{"text": "</th"}]})])
    });
    let connection = json!({"protocol": "text_completions", "model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, &format!("http://127.0.0.1:{port}/v1"), connection);
    send(&runtime, &id, "Think it over.");
    let held = u32::try_from(runtime.vocabulary("llama3").unwrap().count("</th").unwrap()).unwrap();
    assert_eq!(tail_model_message(&runtime, &id).reasoning_tokens, held);
    assert_eq!(paths(&requests), ["/v1/completions"]);
}

#[test]
fn a_chat_reply_loses_the_characters_leading_name_and_the_personas_line_unless_switched_off() {
    let runtime = runtime("reply-cleanup");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(|_, _| {
        compatible_events(&[
            json!({"choices": [{"delta": {"content": "Assistant: Hi."}}]}),
            json!({"choices": [{"delta": {"content": "\nUser: Bye."}, "finish_reason": "stop"}]}),
        ])
    });
    let connection = json!({"model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, &format!("http://127.0.0.1:{port}/v1"), connection);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("Hi.", "")]);
    assert_eq!(*tail_model_message(&runtime, &id).content, "Hi.");
    stage_context(&runtime, json!({"strip_character_name": false, "end_at_persona_line": false}));
    send(&runtime, &id, "Again.");
    assert_eq!(*tail_model_message(&runtime, &id).content, "Assistant: Hi.\nUser: Bye.");
}

#[test]
fn a_send_without_a_base_url_fails_before_its_window_is_sought() {
    let runtime = runtime("base-url-refuses");
    stage(&runtime, json!({}));
    let id = open_chat(&runtime, openai_compatible::KEY, None, json!({"model": "m"}));
    assert_eq!(failure(&send(&runtime, &id, "Hello there.")), "Base URL is required.");
    assert_idle(&runtime, &id);
}

fn rejection(message: &str, status: u16) -> Answer {
    Answer::Body(status, json!({"error": {"message": message}}).to_string())
}

#[test]
fn an_overflow_is_retried_once_and_recorded() {
    let name = "overflow-retry";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests, calls) = openrouter(|call| match call {
        1 => rejection("Maximum context length exceeded.", 400),
        _ => events(openrouter_stream("Recovered.", None, None)),
    });
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    let events = send_openrouter(&runtime, &id, port);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Recovered.");
    assert_eq!(message.provider.as_deref(), Some("OpenRouter"));
    assert_eq!(message.model.as_deref(), Some("test/model-1"));
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["overflow_retry"], "Maximum context length exceeded.");
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let overflow_retry = itemization.prompt.unwrap().snapshot.overflow_retry;
    assert_eq!(overflow_retry.as_deref(), Some("Maximum context length exceeded."));
    assert_idle(&runtime, &id);
    let (port, _requests, calls) = openrouter(|_| rejection("Still over the window.", 400));
    let events = send_openrouter(&runtime, &id, port);
    assert_eq!(failure(&events), "Still over the window.");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a second overflow surfaces");
    assert_idle(&runtime, &id);
}

#[test]
fn an_overflow_retry_rolls_the_sysgen_prompt_again() {
    let runtime = runtime("overflow-reroll");
    stage(&runtime, json!({}));
    let (port, requests, calls) = openrouter(|call| match call {
        1 => rejection("Maximum context length exceeded.", 400),
        _ => events(openrouter_stream("Recovered.", None, None)),
    });
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    let generation = runtime.prepare_chat_sysgen(&id, "Roll {{roll::1d1000000000}}.").unwrap();
    let config = loopback_openrouter_config(&runtime, port);
    Connection::new(&runtime, &live_chat(&runtime, &id), &config).unwrap().stream(generation);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let rolls: Vec<String> = (requests.try_iter())
        .filter(|(path, _)| path.ends_with("/chat/completions"))
        .map(|(_, body)| body.split("Roll ").nth(1).unwrap().split('.').next().unwrap().to_owned())
        .collect();
    assert!(rolls.len() == 2 && rolls[0] != rolls[1], "{rolls:?}");
}

#[test]
fn openrouter_usage_is_stored_with_the_record() {
    let name = "usage";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (port, _requests, _calls) = openrouter(|_| {
        let usage = json!({"prompt_tokens": 112});
        events(openrouter_served("OK.", Some(usage), Some("DeepInfra"), Some("test/model-1b")))
    });
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    send_openrouter(&runtime, &id, port);
    let message = tail_model_message(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["backend_count"], 112);
    assert_eq!(record["served_model"], "test/model-1b");
    assert_eq!(record["served_provider"], "DeepInfra");
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let snapshot = itemization.prompt.unwrap().snapshot;
    assert_eq!(snapshot.backend_count, Some(112));
    assert_eq!(snapshot.served_model.as_deref(), Some("test/model-1b"));
    assert_eq!(snapshot.served_provider.as_deref(), Some("DeepInfra"));
    let (port, _requests, _calls) = openrouter(|_| events(openrouter_stream("OK.", None, None)));
    send_openrouter(&runtime, &id, port);
    let message = tail_model_message(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["backend_count"], Value::Null);
    assert_eq!(itemize(&runtime, &id, message.id).prompt.unwrap().snapshot.backend_count, None);
}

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
    .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
    .collect()
}

fn codex_backend(generate: impl Fn(usize) -> Answer + Send + Sync + 'static) -> (u16, Receiver<http::Request>) {
    let calls = AtomicUsize::new(0);
    serve_whole(move |path, _| match path {
        "/backend-api/codex/responses" => generate(calls.fetch_add(1, Ordering::SeqCst) + 1),
        _ => Answer::Body(404, String::new()),
    })
}

fn codex_issuer() -> (u16, Receiver<(String, String)>) {
    serve(|path, _| match path {
        "/oauth/token" => Answer::Body(200, codex_support::issued("access-2", "refresh-2")),
        _ => Answer::Body(404, String::new()),
    })
}

fn send_codex(runtime: &Runtime, id: &str, backend: u16, issuer: u16) -> Vec<StreamEvent> {
    let config = codex_support::loopback_codex_config(runtime, backend, issuer);
    let events = runtime.stream_events();
    let generation = runtime.prepare_chat_send(id, "Hello there.").unwrap();
    Connection::new(runtime, &live_chat(runtime, id), &config).unwrap().stream(generation);
    events.try_iter().collect()
}

#[test]
fn a_codex_generation_streams_and_learns_from_the_usage() {
    let name = "codex-stream";
    let runtime = runtime(name);
    stage(&runtime, json!({}));
    let (backend, requests) = codex_backend(|_| Answer::Body(200, codex_stream("Hi there.")));
    let id = logged_in_codex_chat(&runtime);
    let margin = |runtime: &Runtime| {
        let connection = runtime.connection(&id).unwrap();
        let snapshot =
            connection.freeze_prompt_snapshot(&live_chat(runtime, &id), RequestType::Completion, None, None, None);
        let snapshot = snapshot.unwrap();
        snapshot.budget.unwrap().margin
    };
    assert_eq!(margin(&runtime), 500);
    let events = send_codex(&runtime, &id, backend, closed_port());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(deltas(&events), [("", "Thinking."), ("Hi there.", "")]);
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Hi there.");
    assert_eq!(message.reasoning.as_str(), "Thinking.");
    assert_eq!(message.finish_reason.as_deref(), Some("stop"));
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (15, 25));
    assert_eq!(message.model.as_deref(), Some("gpt-5.3-codex"));
    let sent = live_chat(&runtime, &id)
        .turns
        .iter()
        .filter_map(|turn| turn.active())
        .find(|m| m.content() == "Hello there.")
        .cloned();
    let (tokens, hash) = sent.as_ref().unwrap().content_tokens();
    assert!(tokens.is_some_and(|tokens| tokens > 0), "the sent message's tokenizer count is stored");
    assert_eq!(hash, Some(chat::hash("Hello there.")));
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["backend_count"], 120);
    assert_eq!(record["served_provider"], "openai");
    assert_ne!(margin(&runtime), 500, "the parity is learned from the reported count");
    let request = requests.try_iter().next().unwrap();
    assert_eq!(request.bearer().as_deref(), Some("access-1"));
    let head = request.head.to_lowercase();
    assert!(head.contains("content-type: application/json"), "{head}");
    assert!(head.contains(&format!("session-id: {id}")), "{head}");
}

#[test]
fn a_codex_generation_ends_at_its_completed_event() {
    let runtime = runtime("codex-completed-held");
    stage(&runtime, json!({}));
    let (backend, _requests) = codex_backend(|_| {
        let chunks = vec![(Duration::ZERO, codex_stream("Held."))];
        Answer::Events(chunks, Duration::from_secs(30))
    });
    let id = logged_in_codex_chat(&runtime);
    let started = std::time::Instant::now();
    let events = send_codex(&runtime, &id, backend, closed_port());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert!(started.elapsed() < Duration::from_secs(10), "finished at the event, not at the connection's close");
    assert_eq!(*tail_model_message(&runtime, &id).content, "Held.");
    assert_idle(&runtime, &id);
}

#[test]
fn a_codex_401_refreshes_the_login_and_resends_once() {
    let runtime = runtime("codex-resend");
    stage(&runtime, json!({}));
    let (issuer, refreshes) = codex_issuer();
    let (backend, requests) = codex_backend(|call| match call {
        1 => rejection("Unauthorized.", 401),
        2 => rejection("Your input exceeds the context window: context_length_exceeded.", 400),
        _ => Answer::Body(200, codex_stream("Recovered.")),
    });
    let id = logged_in_codex_chat(&runtime);
    let events = send_codex(&runtime, &id, backend, issuer);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let bearers: Vec<Option<String>> = requests.try_iter().map(|r| r.bearer()).collect();
    let (old, new) = (Some("access-1".into()), Some("access-2".into()));
    assert_eq!(bearers, [old, new.clone(), new]);
    let refreshed: Vec<String> = refreshes.try_iter().map(|(path, _)| path).collect();
    assert_eq!(refreshed, ["/oauth/token"]);
    assert_eq!(*tail_model_message(&runtime, &id).content, "Recovered.");
    assert_idle(&runtime, &id);
}

#[test]
fn a_codex_401_after_its_resend_fails_the_generation() {
    let runtime = runtime("codex-resend-twice");
    stage(&runtime, json!({}));
    let (issuer, refreshes) = codex_issuer();
    let (backend, requests) = codex_backend(|_| rejection("Unauthorized.", 401));
    let id = logged_in_codex_chat(&runtime);
    let events = send_codex(&runtime, &id, backend, issuer);
    assert_eq!(failure(&events), "Unauthorized.");
    assert_eq!(requests.try_iter().count(), 2, "exactly one resend");
    assert_eq!(refreshes.try_iter().count(), 1, "exactly one refresh");
    assert_idle(&runtime, &id);
}

#[derive(Debug, Clone, Copy)]
enum End {
    Finish,
    Stop,
    Failure,
}

type During = fn(&Runtime, &Chat);

fn stream_to_the_end(continued: bool, end: End, during: Option<During>) {
    let name = match during {
        Some(_) => "stream-held".to_owned(),
        None => format!("stream-{continued}-{end:?}"),
    };
    let runtime = Arc::new(runtime(&name));
    stage(&runtime, json!({}));
    let last = match end {
        End::Failure => r#"data: {"error":{"message":"The model fell over."}}"#.to_owned() + "\n\n",
        End::Finish | End::Stop => "data: {}\n\n".to_owned(),
    };
    let (port, _requests) = koboldcpp(move || {
        let token = |token: &str| format!("data: {}\n\n", json!({"token": token}));
        let gap = Duration::from_millis(400);
        Answer::Events(vec![(Duration::ZERO, token(" Brightly")), (gap, token(" glowing.")), (gap, last.clone())], gap)
    });
    let id = brief_koboldcpp_chat(&runtime, port);
    populate(&runtime, &id, populate_standard_transcript);
    let path = scratch::saved(&runtime, &id);
    let before = fs::read(&path).unwrap();
    let tail = tail_turn(&runtime, &id).id;
    let (events, worker) = if continued {
        spawn(&runtime, runtime.prepare_chat_continue(&id, tail).unwrap())
    } else {
        spawn_send(&runtime, &id, "Shine on.")
    };
    until_delta(&events);
    if let Some(during) = during {
        during(&runtime, &live_chat(&runtime, &id));
    }
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(fs::read(&path).unwrap() == before, "{name}: nothing written mid-stream");
    if let End::Stop = end {
        runtime.stop_streaming(&id).unwrap();
    }
    worker.join().unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert_eq!(Store::new(&path).open().unwrap(), live_chat(&runtime, &id).to_bundle(), "{name}: the end as it stands");
}

#[test]
fn nothing_is_written_while_a_reply_streams_and_all_of_it_after() {
    let ends = [false, true].into_iter().flat_map(|continued| {
        [End::Finish, End::Stop, End::Failure].map(|end| thread::spawn(move || stream_to_the_end(continued, end, None)))
    });
    for streamed in ends.collect::<Vec<_>>() {
        streamed.join().unwrap();
    }
}

#[test]
fn changes_during_a_continue_are_written_once_it_ends() {
    stream_to_the_end(
        true,
        End::Finish,
        Some(|runtime, chat| {
            let (first, held) = (&chat.turns[0], &chat.turns[3]);
            runtime.set_turns_enabled(&chat.id, std::slice::from_ref(&held.id), false).unwrap();
            runtime.label_turn(&chat.id, &Spot::owned(held.id), "held").unwrap();
            runtime.label_turn(&chat.id, &Spot::owned(first.id), "first").unwrap();
            runtime.edit_message(&chat.id, first.id, first.alternates[0].id(), "Hello again.").unwrap();
        }),
    );
}
