use std::fmt::Write;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ashyo::chat::{self, Chat, Message, Patch, Role, Spot, Store, Turn};
use ashyo::config::{Backend, Config, Kind};
use ashyo::context::{Itemization, ItemizationStatus, RequestType};
use ashyo::provider::{koboldcpp, openai_compatible};
use ashyo::runtime::{Branching, Connection, Direction, Error, Generate, Generation, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::transport::{self, Delta, Event, Status};
use ashyo::view::{ContextUsage, TurnView};
use serde_json::{Value, json};

use crate::codex_support;
use crate::http;
use crate::json;
use crate::logs;
use crate::runtime::record_reply;
use crate::scratch;
use crate::staging;
use crate::transcript;

use http::{Answer, Gate, Routes, events, received};
use json::map;
use staging::{
    LLAMA, STUB_ACCOUNT, STUB_KEY, add_model_turn, add_turn, add_user_turn, brief_koboldcpp_chat, compatible_chat,
    fixture, koboldcpp_chat, live_chat, logged_in_codex_chat, open_chat, populate, rain_trigger, roll_rain,
    set_connection, stage_book, stage_context, stage_instruct, stage_rain_book, stage_rows, stage_stub_account, staged,
    test_model_chat, wait_for, wait_refreshed,
};
use transcript::populate_standard_transcript;
use uuid::Uuid;

const PORT: u16 = 5001;

const KOBOLDCPP: &str = "127.0.0.1:5001";

const OPENROUTER: &str = "openrouter.ai";

const COMPATIBLE: &str = "127.0.0.1:8000";

const CODEX: &str = "chatgpt.com";

const ISSUER: &str = "auth.openai.com";

fn routed(name: &str) -> (Runtime, Routes) {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(scratch::paths(name), &routes);
    staging::stage(&runtime, json!({}));
    (runtime, routes)
}

fn connection(runtime: &Runtime, chat_id: &str) -> rusqlite::Connection {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    rusqlite::Connection::open(scratch::listed(runtime, chat_id).unwrap().path).unwrap()
}

fn read_record(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Option<Value> {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    Store::new(scratch::listed(runtime, chat_id)?.path).records().unwrap()?.record(message_id).unwrap()
}

fn itemize(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Itemization {
    runtime.read_message_itemization(chat_id, message_id).unwrap()
}

fn asked_to_abort(requests: &Receiver<http::Request>) -> bool {
    while let Ok(request) = requests.recv_timeout(Duration::from_secs(10)) {
        if request.path == "/api/extra/abort" {
            return true;
        }
    }
    false
}

fn paths(requests: &Receiver<http::Request>) -> Vec<String> {
    requests.try_iter().map(|request| request.path).collect()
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

fn koboldcpp(routes: &Routes, generate: impl Fn() -> Answer + Send + Sync + 'static) -> Receiver<http::Request> {
    routes.route(KOBOLDCPP, move |path, body| koboldcpp_answer(path, body).unwrap_or_else(&generate))
}

fn koboldcpp_tokens(routes: &Routes, tokens: &'static [&'static str]) -> Receiver<http::Request> {
    koboldcpp(routes, move || events(koboldcpp_stream(tokens)))
}

fn replying_chat(name: &str, tokens: &'static [&'static str]) -> (Runtime, String, Receiver<http::Request>) {
    let (runtime, routes) = routed(name);
    let requests = koboldcpp_tokens(&routes, tokens);
    let id = brief_koboldcpp_chat(&runtime, PORT);
    (runtime, id, requests)
}

fn stepping_staged(name: &str) -> Runtime {
    let runtime = scratch::stepping(name);
    staging::stage(&runtime, json!({}));
    runtime
}

fn openrouter_stream(content: &str) -> Vec<String> {
    let event = json!({"choices": [{"delta": {"content": content}, "finish_reason": "stop"}]});
    vec![format!("data: {event}\n\n"), "data: [DONE]\n\n".to_owned()]
}

fn openrouter(routes: &Routes, generate: impl Fn(usize) -> Answer + Send + Sync + 'static) -> Receiver<http::Request> {
    let calls = AtomicUsize::new(0);
    routes.route(OPENROUTER, move |_, _| generate(calls.fetch_add(1, Ordering::SeqCst) + 1))
}

fn keyed_openrouter_chat(runtime: &Runtime) -> String {
    stage_stub_account(runtime);
    test_model_chat(runtime, Some("Be brief."), json!({"account": STUB_ACCOUNT, "context_size": 8192}))
}

fn tail_turn(runtime: &Runtime, id: &str) -> Turn {
    Turn::clone(live_chat(runtime, id).turns.last().unwrap())
}

fn tail_model_message(runtime: &Runtime, id: &str) -> Message {
    match tail_turn(runtime, id).active() {
        Some(message) if message.reply.is_some() => message.clone(),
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
    runtime.stream(runtime.prepare_stream(id, &Generate::Send(content.to_owned()), None).unwrap());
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
fn a_send_streams_a_new_turn_in_order_restamping_but_not_copying_earlier_turns_and_an_empty_one_replies_to_the_chat() {
    let (runtime, id, requests) = replying_chat("send", &["Hello", " there."]);
    let stale = add_user_turn(&runtime, &id, "Earlier.");
    populate(&runtime, &id, |chat| {
        let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[0]);
        turn.alternates[0].stamp_content_tokens(99, chat::hash("Once."));
    });
    let turns = |runtime: &Runtime| runtime.with_chat(&id, |chat| Arc::as_ptr(&chat.turns)).unwrap();
    let before = turns(&runtime);
    let events = send(&runtime, &id, "Hi.");
    assert_eq!(turns(&runtime), before, "the turns were copied on write");
    let [earlier, sent, reply] = turn_ids(&runtime, &id)[..] else {
        panic!("an earlier turn, a sent turn and a reply");
    };
    let expected = [
        ("append", sent),
        ("update", sent),
        ("start", reply),
        ("update", earlier),
        ("delta", reply),
        ("delta", reply),
        ("finished", reply),
    ];
    assert_eq!(sequence(&events), expected);
    assert_eq!(deltas(&events), [("Hello", ""), (" there.", "")]);
    match outcome(&events) {
        StreamEvent::Finished { chat_id, .. } => assert_eq!(chat_id, &id),
        event => panic!("{event:?}"),
    }
    assert!(events.iter().all(|event| match event {
        StreamEvent::Delta { chat_id, .. } => chat_id == &id,
        _ => true,
    }));
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.item_count(), 3);
    assert_eq!(chat.find_message(stale).unwrap().content_tokens, Some(8), "the stale stamp counted again");
    let said = &chat.turns[1].alternates[0];
    assert!(said.reply.is_none(), "the sent message is a human message");
    assert_eq!(*said.content, "Hi.");
    assert_eq!(said.content_tokens, Some(3));
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!(*message.content, "Hello there.");
    assert_eq!(message.role, Role::Assistant);
    assert_eq!(Some(&*message.participant), chat.state.selection(Kind::Character));
    assert_eq!(model.provider.as_deref(), Some("KoboldCPP"));
    assert_eq!(model.model.as_deref(), Some("stub-model"));
    assert_eq!(model.completion_tokens, 13);
    assert_eq!(message.content_tokens, Some(12));
    assert!(message.content_hash.is_some());
    assert_eq!((model.reasoning_tokens, model.reasoning_hash), (0, None));
    assert!(model.timing.reply_received_time.is_some());
    assert!(model.timing.content_duration >= 0.0);
    assert_eq!(model.finish_reason, None);
    assert_idle(&runtime, &id);
    let total = itemize(&runtime, &id, message.id).prompt.map(|prompt| prompt.overview.total);
    assert_eq!(runtime.context_usage(&id).unwrap(), ContextUsage { used: total, size: Some(8192) });
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion");
    assert_eq!(record["turn_id"], json!(reply));
    let streamed = paths(&requests);
    assert!(streamed.contains(&"/api/extra/generate/stream".to_owned()));
    assert!(!streamed.contains(&"/api/extra/true_max_context_length".to_owned()));
    assert!(matches!(outcome(&send(&runtime, &id, "")), StreamEvent::Finished { .. }));
    assert_eq!(live_chat(&runtime, &id).item_count(), 4, "a send with nothing to send replies to the transcript");
}

#[test]
fn a_sysgen_replies_as_the_system_to_a_prompt_it_does_not_keep() {
    let (runtime, id, requests) = replying_chat("sysgen", &["The storm ", "passes."]);
    add_user_turn(&runtime, &id, "Hello.");
    let sysgen = Generate::Sysgen("Describe the {{char}}.".to_owned());
    let events = run(&runtime, runtime.prepare_stream(&id, &sysgen, None).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let body = requests.try_iter().find(|request| request.path == "/api/extra/generate/stream").unwrap().body;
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
    let (runtime, id, requests) = replying_chat("preview-send", &["OK."]);
    let rolled = settings_patch!(system_prompt: Patch::Set("Roll {{roll::1d1000000000}}.".to_owned()));
    runtime.update_chat_settings(&id, &rolled).unwrap();
    let send = Generate::Send("I roll {{roll::1d1000000000}}.".to_owned());
    let preview = runtime.inspect(&id, &send).unwrap();
    let typed = preview.draft.as_ref().expect("a draft").alternates[0].clone();
    assert!(typed.content.starts_with("I roll ") && !typed.content.contains("{{"), "{}", typed.content.as_str());
    let events = run(&runtime, runtime.prepare_stream(&id, &send, Some(preview.clone())).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let body = requests.try_iter().find(|request| request.path == "/api/extra/generate/stream").unwrap().body;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["prompt"], preview.prompt.artifact.as_str());
    let chat = live_chat(&runtime, &id);
    let sent = chat.find_message(typed.id).unwrap();
    assert_eq!((sent.content.as_str(), sent.time_created), (typed.content.as_str(), typed.time_created), "draft sent");
    let reply = tail_model_message(&runtime, &id);
    assert_eq!(itemize(&runtime, &id, reply.id).prompt.unwrap().snapshot.id, preview.prompt.snapshot.id);

    stage_rain_book(&runtime);
    let id = koboldcpp_chat(&runtime, PORT, Some("Be brief."));
    let send = Generate::Send("Hi.".to_owned());
    let mut preview = runtime.inspect(&id, &send).unwrap();
    assert_eq!(preview.prompt.snapshot.budget, None);
    roll_rain(&mut preview.prompt.snapshot, 7);
    let events = run(&runtime, runtime.prepare_stream(&id, &send, Some(preview.clone())).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let sent = itemize(&runtime, &id, tail_model_message(&runtime, &id).id).prompt.unwrap().snapshot;
    assert!(sent.id != preview.prompt.snapshot.id && sent.budget.is_some(), "planned again within the window");
    assert_eq!(rain_trigger(&sent), "Constant, rolled 7 of 30%", "keeping the preview's lore rolls");
}

#[test]
fn a_reopened_chat_reads_its_lore_periods_from_the_file_for_previews_and_sends() {
    let runtime = staged("lore-timed-reopen");
    stage_rows(&runtime, &json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    stage_book(&runtime, &json!([{"keys": ["dragon"], "sticky": 4, "content": "A dragon circles."}]));
    let id = brief_koboldcpp_chat(&runtime, PORT);
    add_user_turn(&runtime, &id, "A dragon lands.");
    record_reply(&runtime, &id, "OK.");
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let refreshed = runtime.stream_events();
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&refreshed, &id);
    let sticky = "Sticky, 2 more messages";
    let preview = runtime.inspect(&id, &Generate::Send("Hello.".to_owned())).unwrap();
    assert_eq!(rain_trigger(&preview.prompt.snapshot), sticky, "the preview");
    add_user_turn(&runtime, &id, "Hello.");
    let chat = live_chat(&runtime, &id);
    let connection = Connection::new(&runtime, &chat, &runtime.config()).unwrap();
    let sent = connection.freeze_prompt_snapshot(&chat, RequestType::Completion, None, None, None).unwrap();
    assert_eq!(rain_trigger(&sent), sticky, "the send");
}

#[test]
fn a_send_needs_a_provider() {
    let runtime = scratch::runtime("send-no-provider");
    let id = runtime.create_chat(None, false);
    let error = runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    assert_eq!(live_chat(&runtime, &id).item_count(), 0);
}

#[test]
fn an_empty_reply_is_discarded_and_a_discarded_swipe_carries_the_swiped_turn_as_it_stands() {
    let (runtime, routes) = routed("discard");
    koboldcpp(&routes, || events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = brief_koboldcpp_chat(&runtime, PORT);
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
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id).id;
    let events = run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(turn), None).unwrap());
    let discarded = turn_of(&events, events.len() - 1, "discarded");
    assert_eq!((discarded, discarded.message_count()), (&runtime.turn_view(&id, turn).unwrap(), 1));
}

#[test]
fn the_context_usage_measures_the_last_recorded_prompt_against_the_window() {
    let runtime = stepping_staged("context-usage");
    let id = runtime.create_chat(None, false);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, None));
    let id = brief_koboldcpp_chat(&runtime, PORT);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, Some(8192)));
    add_user_turn(&runtime, &id, "Hello there.");
    let first = record_reply(&runtime, &id, "Hi.");
    let asked = add_user_turn(&runtime, &id, "And again, at more length than before.");
    let second = record_reply(&runtime, &id, "Hi.");
    let total = |message: Uuid| itemize(&runtime, &id, message).prompt.map(|prompt| prompt.overview.total);
    assert!(total(second) > total(first));
    let (earlier, latest) = (total(first), total(second));
    let [earlier, latest] = [earlier, latest].map(|used| ContextUsage { used, size: Some(8192) });
    runtime.close_chat(&id).unwrap();
    assert!(runtime.context_usage(&id).is_err());
    assert_eq!(runtime.flush(), Vec::<String>::new());
    runtime.open_chat(&id).unwrap();
    assert!(live_chat(&runtime, &id).prompt_snapshots.is_empty());
    assert_eq!(runtime.context_usage(&id).unwrap(), latest, "a reopened chat reads its last prompt from its records");
    let named = "UPDATE message SET record = (SELECT record FROM message WHERE id = ?2) WHERE id = ?1";
    let cleared = "UPDATE message SET record = NULL WHERE id = ?1";
    runtime.close_chat(&id).unwrap();
    let database = connection(&runtime, &id);
    database.execute(named, [asked.as_bytes(), second.as_bytes()]).unwrap();
    database.execute(cleared, [second.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), latest, "a record counts while a message besides its own names it");
    runtime.close_chat(&id).unwrap();
    connection(&runtime, &id).execute(cleared, [asked.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), earlier, "a record no message names is skipped for an older one");
    connection(&runtime, &id).execute("UPDATE record SET data = 'not a record'", []).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), earlier, "the total is held from the load, records not read again");
}

#[test]
fn the_sent_content_and_the_finished_reply_are_formatted_and_the_reply_rewritten_once_while_the_stream_stays_raw() {
    let (runtime, routes) = routed("regex-reply");
    let formatting = json!({"normalize_whitespace": true, "trim_spaces": true, "trim_incomplete_sentences": true});
    stage_context(&runtime, formatting);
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
    koboldcpp_tokens(&routes, &["<think>Plan it.</think>Answer [mood]. And th"]);
    let id = brief_koboldcpp_chat(&runtime, PORT);
    let events = send(&runtime, &id, "  Hello [mood]\n\n\n\nthere.  ");
    assert_eq!(live_chat(&runtime, &id).turns[0].alternates[0].content.as_str(), "Hello [mood]\n\nthere.");
    assert_eq!(deltas(&events), [("Answer [mood]. And th", "Plan it.")], "streamed raw");
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!((message.content.as_str(), model.reasoning.as_str()), ("Answer!.", "Plan! it."));
    run(&runtime, runtime.prepare_stream(&id, &Generate::Continue(tail_turn(&runtime, &id).id), None).unwrap());
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    let continued = (message.content.as_str(), model.reasoning.as_str());
    assert_eq!(
        continued,
        ("Answer!.Answer.", "Plan! it.Plan it."),
        "the kept text is not rewritten again and anchors see the whole text"
    );
}

#[test]
fn a_failed_write_keeps_the_reply_and_retries() {
    let runtime = staged("write-failure");
    let id = brief_koboldcpp_chat(&runtime, PORT);
    let path = scratch::saved(&runtime, &id);
    scratch::writable(&path, false);
    add_user_turn(&runtime, &id, "Hi.");
    let reply = record_reply(&runtime, &id, "Kept.");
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
    assert!(read_record(&runtime, &id, reply).is_some(), "written on the next try");
    let (saved, chat) = (Store::new(&path).open().unwrap(), live_chat(&runtime, &id));
    let stands = (chat.meta(), chat.state, chat.turns.to_vec(), chat.draft);
    assert_eq!((saved.meta, saved.state, saved.turns, saved.draft), stands);
}

#[test]
fn a_swipe_streams_another_alternate_of_the_tail_turn_from_its_preview_keeping_the_role_it_replaces() {
    let (runtime, id, requests) = replying_chat("swipe", &["Another", " take."]);
    populate(&runtime, &id, populate_standard_transcript);
    let ids = turn_ids(&runtime, &id);
    let &[ref earlier @ .., swiped] = &ids[..] else {
        panic!("turns");
    };
    let events = run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(swiped), None).unwrap());
    let mut expected = vec![("start", swiped)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([("delta", swiped), ("delta", swiped), ("finished", swiped)]);
    assert_eq!(sequence(&events), expected);
    let turn = tail_turn(&runtime, &id);
    assert_eq!((turn.id, turn.item_count(), turn.active_message), (swiped, 2, Some(1)));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "Another take.");
    assert_eq!(message.role, Role::Assistant);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion_swipe");
    assert_eq!(record["skipped_turn_id"], json!(swiped));
    let prompt = requests.try_iter().find(|request| request.path == "/api/extra/generate/stream").unwrap().body;
    assert!(!prompt.contains("Once upon a time"));
    add_user_turn(&runtime, &id, "Hello there.");
    let turn = tail_turn(&runtime, &id);
    run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None).unwrap());
    let message = tail_model_message(&runtime, &id);
    assert_eq!(message.role, Role::User);
    let chat = live_chat(&runtime, &id);
    assert_eq!(Some(&*message.participant), chat.state.selection(Kind::Persona));
}

#[test]
fn a_swipe_no_longer_at_the_tail_finishes_unsent() {
    let (runtime, routes) = routed("swipe-not-tail");
    let id = brief_koboldcpp_chat(&runtime, PORT);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None).unwrap();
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
    assert_eq!(routes.requests(), 0);
}

#[test]
fn a_continue_streams_on_from_the_trimmed_message_in_place_and_grows_its_usage() {
    let (runtime, id, _requests) = replying_chat("continue", &[" The dawn ", "lingered."]);
    populate(&runtime, &id, populate_standard_transcript);
    let message_id = add_turn(&runtime, &id, |chat| {
        let mut message = Message::model(chat, &Config::default());
        message.content = Arc::new("  It was late.  \n".into());
        message.reply_mut().timing.content_duration = 5.0;
        message
    });
    let ids = turn_ids(&runtime, &id);
    let &[ref earlier @ .., continued] = &ids[..] else {
        panic!("turns");
    };
    let turn_count = live_chat(&runtime, &id).item_count();
    let events = run(&runtime, runtime.prepare_stream(&id, &Generate::Continue(continued), None).unwrap());
    let mut expected = vec![("start", continued)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([("delta", continued), ("delta", continued), ("finished", continued)]);
    assert_eq!(sequence(&events), expected);
    assert_eq!(turn_of(&events, 0, "start").active().unwrap().content.as_str(), "It was late.");
    let message = tail_model_message(&runtime, &id);
    assert_eq!(*message.content, "It was late. The dawn lingered.");
    assert_eq!(message.id, message_id);
    assert!(message.time_modified.is_some());
    assert!(message.reply.as_deref().unwrap().timing.content_duration >= 5.0);
    assert_eq!(live_chat(&runtime, &id).item_count(), turn_count);
    assert_eq!(tail_turn(&runtime, &id).item_count(), 1);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["request_type"], "completion_continue");
}

fn moved_chat(runtime: &Runtime) -> String {
    let id = brief_koboldcpp_chat(runtime, PORT);
    for said in ["Hello.", "Again."] {
        add_user_turn(runtime, &id, said);
        record_reply(runtime, &id, "Hi.");
    }
    assert_eq!(runtime.flush(), Vec::<String>::new());
    id
}

fn replying_moved_chat(name: &str) -> (Runtime, String) {
    let (runtime, routes) = routed(name);
    koboldcpp_tokens(&routes, &["Hi."]);
    let id = moved_chat(&runtime);
    (runtime, id)
}

fn path(runtime: &Runtime, id: &str) -> Vec<Turn> {
    live_chat(runtime, id).path().into_iter().map(|turn| Turn::clone(turn)).collect()
}

#[test]
fn a_move_keeps_each_replys_record_under_its_marked_copy() {
    let runtime = staged("move-copies");
    let id = moved_chat(&runtime);
    let [_, reply, second, _] = <[Turn; 4]>::try_from(path(&runtime, &id)).unwrap();
    let reply_id = reply.alternates[0].id;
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
    let copy_id = moved[2].alternates[0].id;
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let copied = itemize(&runtime, &id, copy_id);
    assert_eq!(copied.status, ItemizationStatus::Recorded);
    assert!(copied.moved);
    let (copied, before) = (copied.prompt.unwrap(), before.prompt.unwrap());
    assert_eq!((copied.snapshot, copied.artifact), (before.snapshot, before.artifact));
    let record = read_record(&runtime, &id, copy_id).unwrap();
    assert_eq!(record, read_record(&runtime, &id, reply_id).unwrap(), "the copy shares the original's record");
    let bundle = Store::new(scratch::saved(&runtime, &id)).open().unwrap();
    let messages = bundle.turns.iter().flat_map(|turn| &turn.alternates);
    let saved_marks: Vec<(Uuid, bool)> = messages.map(|message| (message.id, message.moved)).collect();
    assert!(saved_marks.contains(&(copy_id, true)));
}

#[test]
fn a_swipe_or_continue_of_a_shared_turn_changes_only_the_active_branch_s_copy_and_unmarks_only_what_it_generates() {
    let said = |turn: &Turn| turn.alternates.iter().map(|message| message.content.to_string()).collect::<Vec<_>>();
    for continued in [false, true] {
        let (runtime, id) = replying_moved_chat(&format!("shared-target-{continued}"));
        let tail = path(&runtime, &id)[3].clone();
        let tail = (tail.id, tail.alternates[0].id);
        let spaced = |live: &mut Message, _| {
            if live.reply.is_some() {
                live.content = Arc::new("Hi.  \n".into());
            }
        };
        runtime.with_chat(&id, |chat| chat.change_message(tail.0, tail.1, spaced)).unwrap().unwrap();
        let reply = path(&runtime, &id)[1].id;
        runtime.branch(&id, &Branching::Delete(vec![reply])).unwrap();
        let shared = path(&runtime, &id).remove(2);
        let generate = if continued { Generate::Continue(shared.id) } else { Generate::Swipe(shared.id) };
        let generation = runtime.prepare_stream(&id, &generate, None);
        let events = run(&runtime, generation.unwrap());
        let own = path(&runtime, &id).remove(2);
        assert!(own.id != shared.id && said(&own) != said(&shared), "continued {continued}: the change on a copy");
        if continued {
            let at = events.iter().rposition(|event| matches!(event, StreamEvent::Start { .. })).unwrap();
            let StreamEvent::Start { turn: copy, .. } = &events[at] else { unreachable!() };
            let mut shown = copy.active().unwrap().content.to_string();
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
    let (runtime, id) = replying_moved_chat("move-generation");
    let reply = path(&runtime, &id)[1].id;
    runtime.branch(&id, &Branching::Move(vec![reply], 3)).unwrap();
    let moved = path(&runtime, &id).remove(3);
    let (copy, copy_id) = (moved.id, moved.alternates[0].id);
    run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(copy), None).unwrap());
    assert!(!tail_model_message(&runtime, &id).moved, "a swipe is a new message");
    assert!(live_chat(&runtime, &id).find_message(copy_id).unwrap().moved, "and leaves the copy marked");
    runtime.swipe_turn(&id, copy, Direction::Left).unwrap();
    run(&runtime, runtime.prepare_stream(&id, &Generate::Continue(copy), None).unwrap());
    let continued = tail_model_message(&runtime, &id);
    assert_eq!((continued.id, continued.moved), (copy_id, false), "a continue unmarks the copy");
}

#[test]
fn a_continue_refuses_an_unsupported_connection_or_message() {
    let runtime = staged("continue-refusals");
    let continue_failure = |runtime: &Runtime, id: &str| {
        runtime.prepare_stream(id, &Generate::Continue(tail_turn(runtime, id).id), None).unwrap_err().to_string()
    };
    let id = test_model_chat(&runtime, None, json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(continue_failure(&runtime, &id), "Continuing a message requires a text-completions connection.");
    let id = brief_koboldcpp_chat(&runtime, PORT);
    populate(&runtime, &id, populate_standard_transcript);
    let older = live_chat(&runtime, &id).turns[1].id;
    let error = runtime.prepare_stream(&id, &Generate::Continue(older), None).unwrap_err();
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

fn held_stream(tokens: &[&str], gate: &Gate) -> Answer {
    let chunks = tokens.iter().map(|token| format!("data: {}\n\n", json!({"token": token})));
    Answer::Held(chunks.collect(), gate.clone())
}

fn koboldcpp_holding(routes: &Routes, tokens: &'static [&'static str]) -> Receiver<http::Request> {
    let gate = Gate::default();
    routes.route(KOBOLDCPP, move |path, body| {
        if path == "/api/extra/abort" {
            gate.open();
        }
        koboldcpp_answer(path, body).unwrap_or_else(|| held_stream(tokens, &gate))
    })
}

fn holding_chat(
    name: &str,
    tokens: &'static [&'static str],
) -> (Arc<Runtime>, Routes, String, Receiver<http::Request>) {
    let (runtime, routes) = routed(name);
    let requests = koboldcpp_holding(&routes, tokens);
    let id = brief_koboldcpp_chat(&runtime, PORT);
    (Arc::new(runtime), routes, id, requests)
}

const WAIT: Duration = Duration::from_secs(5);

fn spawn_send(runtime: &Arc<Runtime>, id: &str, content: &str) -> (Receiver<StreamEvent>, thread::JoinHandle<()>) {
    let events = runtime.stream_events();
    let generation = runtime.prepare_stream(id, &Generate::Send(content.to_owned()), None).unwrap();
    let streaming = Arc::clone(runtime);
    let worker = thread::spawn(move || streaming.stream(generation));
    (events, worker)
}

fn until(events: &Receiver<StreamEvent>, done: fn(&StreamEvent) -> bool) -> Vec<StreamEvent> {
    let mut received = Vec::new();
    while !received.last().is_some_and(done) {
        received.push(events.recv_timeout(WAIT).unwrap());
    }
    received
}

fn until_delta(events: &Receiver<StreamEvent>) -> Vec<StreamEvent> {
    until(events, |event| matches!(event, StreamEvent::Delta { .. }))
}

#[test]
fn stopping_keeps_the_partial_reply_and_aborts_the_backend_and_discards_a_reply_stopped_before_any_text() {
    let (runtime, routes, id, requests) = holding_chat("stop", &["Partial reply."]);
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
    let model = message.reply.as_deref().unwrap();
    assert_eq!(*message.content, "Partial reply.");
    assert_eq!(model.finish_reason.as_deref(), Some("stop"));
    assert_eq!((model.completion_tokens, message.content_tokens), (15, Some(14)), "a stopped reply is counted");
    assert!(read_record(&runtime, &id, message.id).is_some());
    assert_idle(&runtime, &id);
    assert!(asked_to_abort(&requests));
    let error = runtime.stop_streaming(&id).unwrap_err();
    assert_eq!(error.to_string(), "Chat is not streaming.");
    koboldcpp_holding(&routes, &[]);
    let (events, worker) = spawn_send(&runtime, &id, "Hello again.");
    let mut received = until(&events, |event| matches!(event, StreamEvent::Start { .. }));
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    received.extend(events.try_iter());
    assert!(matches!(outcome(&received), StreamEvent::Discarded { turn: None, stopped: true, .. }), "{received:?}");
    assert_eq!(live_chat(&runtime, &id).item_count(), 3, "the reply stopped before any text is discarded");
}

#[test]
fn a_reply_reaching_a_line_the_persona_speaks_ends_there_finished_and_aborts_the_backend() {
    let (runtime, _routes, id, requests) = holding_chat("persona-line", &["Hi.", "\nUser", ": More.", " Even more."]);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("Hi.", "")]);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!((message.content.as_str(), model.finish_reason.as_deref()), ("Hi.", Some("stop")));
    assert!(asked_to_abort(&requests));
    assert_idle(&runtime, &id);
}

#[test]
fn stopping_a_swipe_or_continue_still_preparing_sends_nothing_and_leaves_the_chat_as_it_was() {
    for continued in [false, true] {
        let (runtime, routes) = routed(&format!("stop-preparing-{continued}"));
        let id = brief_koboldcpp_chat(&runtime, PORT);
        add_user_turn(&runtime, &id, "Hello there.");
        add_model_turn(&runtime, &id, "First take.  \n");
        let first = path(&runtime, &id)[0].id;
        runtime.branch(&id, &Branching::Delete(vec![first])).unwrap();
        assert_eq!(runtime.flush(), Vec::<String>::new());
        let before = live_chat(&runtime, &id).turns.clone();
        let turn = path(&runtime, &id).remove(0);
        let generate = if continued { Generate::Continue(turn.id) } else { Generate::Swipe(turn.id) };
        let generation = runtime.prepare_stream(&id, &generate, None);
        runtime.stop_streaming(&id).unwrap();
        let events = run(&runtime, generation.unwrap());
        assert!(
            matches!(outcome(&events), StreamEvent::Discarded { turn: Some(kept), stopped: true, .. } if kept.id == turn.id)
        );
        assert_eq!(live_chat(&runtime, &id).turns, before, "continued {continued}: the shared turn as it was");
        assert!(!live_chat(&runtime, &id).unsaved(), "continued {continued}: nothing to write");
        assert_eq!(routes.requests(), 0, "continued {continued}: nothing sent");
        assert_idle(&runtime, &id);
    }
}

#[test]
fn stopping_a_send_while_it_gathers_or_plans_its_prompt_sends_nothing_and_discards_it_at_once() {
    let (runtime, routes) = routed("stop-gathering");
    let runtime = Arc::new(runtime);
    let (gathering, held) = ("127.0.0.1:5002", Gate::default());
    routes.hold_probes(gathering, &held);
    let id = brief_koboldcpp_chat(&runtime, 5002);
    let mark = logs::mark();
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    let probing =
        || runtime.transport_status().endpoints.iter().any(|e| e.label == gathering && e.status == Status::Probing);
    wait_for(probing, "the send never began gathering");
    runtime.stop_streaming(&id).unwrap();
    worker.join().unwrap();
    held.open();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(
        matches!(&received[..], [StreamEvent::Append { .. }, StreamEvent::Discarded { turn: None, stopped: true, .. }]),
        "{received:?}"
    );
    assert_idle(&runtime, &id);
    assert_eq!(logs::reports_since(mark, &id), Vec::<String>::new());
    let cut = |line: &String| line.contains("fell back a rung: The request was cancelled.");
    assert!(logs::lines_since(mark).iter().any(cut), "the stop cut the gathering short, not the gate's deadline");

    let planning = Arc::new(Mutex::new(None::<String>));
    let (stopper, stopping) = (Arc::clone(&runtime), Arc::clone(&planning));
    let requests = routes.route(KOBOLDCPP, move |path, body| match path {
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
        _ => http::events(koboldcpp_stream(&["Never sent."])),
    });
    let id = brief_koboldcpp_chat(&runtime, PORT);
    *planning.lock().unwrap() = Some(id.clone());
    let events = send(&runtime, &id, "Hello there.");
    let sent = tail_turn(&runtime, &id).id;
    assert_eq!(sequence(&events), [("append", sent), ("update", sent), ("discarded", Uuid::nil())]);
    assert!(paths(&requests).iter().all(|path| path != "/api/extra/generate/stream"));
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn a_streaming_chat_refuses_another_generation_a_switch_a_restart_and_closing() {
    let runtime = staged("streaming-refusals");
    let id = brief_koboldcpp_chat(&runtime, PORT);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "Hi.");
    let (earlier, turn) = (live_chat(&runtime, &id).turns[0].id, tail_turn(&runtime, &id));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Go on.".to_owned()), None).unwrap();
    let refused = [
        runtime.prepare_stream(&id, &Generate::Send("Again.".to_owned()), None).unwrap_err(),
        runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None).unwrap_err(),
        runtime.prepare_stream(&id, &Generate::Continue(turn.id), None).unwrap_err(),
        runtime.branch(&id, &Branching::Delete(vec![turn.id])).unwrap_err(),
    ];
    for error in refused {
        assert_eq!(error.to_string(), "Streaming in progress.");
    }
    let refused = |result: ashyo::runtime::Result<()>| matches!(result, Err(Error::Chat(e)) if e.is_refusal());
    assert!(refused(runtime.switch_leaf(&id, Some(&Spot::owned(earlier)))), "a switch");
    assert!(refused(runtime.restart_chat(&id)), "a restart");
    let error = runtime.close_chat(&id).unwrap_err();
    assert_eq!(error.to_string(), "Cannot close chat while streaming is in progress.");
    runtime.cancel_streaming(&id).unwrap();
    runtime.stream(generation);
    runtime.close_chat(&id).unwrap();
}

#[test]
fn deleting_a_streaming_chat_or_discarding_a_streaming_temporary_chat_stops_it_first() {
    let (runtime, routes, id, requests) = holding_chat("streaming-delete", &["Partial."]);
    add_user_turn(&runtime, &id, "Hello there.");
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let refreshed = runtime.stream_events();
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&refreshed, &id);
    let (events, worker) = spawn(&runtime, runtime.prepare_stream(&id, &Generate::Send(String::new()), None).unwrap());
    until_delta(&events);
    runtime.delete_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    assert_quiet_stop(&events);
    let requests = koboldcpp_holding(&routes, &["Partial."]);
    let id = runtime.create_chat(None, true);
    let patch = settings_patch!(connection_provider: Patch::Set(koboldcpp::KEY));
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(&runtime, &id, json!({"address": "127.0.0.1", "port": PORT, "context_size": 8192}));
    let (events, worker) =
        spawn(&runtime, runtime.prepare_stream(&id, &Generate::Send("Hello there.".to_owned()), None).unwrap());
    until_delta(&events);
    runtime.discard_temporary_chat(&id).unwrap();
    worker.join().unwrap();
    assert!(asked_to_abort(&requests));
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
fn shutting_down_ends_a_stream_quietly() {
    let (runtime, _routes, id, requests) = holding_chat("streaming-shutdown", &["Partial."]);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    let mark = logs::mark();
    runtime.cancel_streaming(&id).unwrap();
    runtime.stop();
    worker.join().unwrap();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(matches!(outcome(&received), StreamEvent::Stopped { .. }), "{received:?}");
    let reports: Vec<String> = [logs::reports_since(mark, &id), logs::reports_since(mark, KOBOLDCPP)].concat();
    assert_eq!(reports, Vec::<String>::new());
    assert!(!paths(&requests).iter().any(|path| path == "/api/extra/abort"));
}

#[test]
fn shutting_down_ends_a_stopped_replys_count_on_a_dead_backend() {
    let (runtime, routes) = routed("stopped-count-shutdown");
    let runtime = Arc::new(runtime);
    let dead = Arc::new(AtomicBool::new(false));
    let (hung, hangs) = mpsc::channel();
    let (dying, hold, gate) = (Arc::clone(&dead), Gate::default(), Gate::default());
    let held = hold.clone();
    routes.route(KOBOLDCPP, move |path, body| {
        if path == "/api/extra/abort" {
            gate.open();
        }
        if path == "/api/extra/tokencount" && dying.load(Ordering::SeqCst) {
            let _ = hung.send(());
            held.wait();
        }
        koboldcpp_answer(path, body).unwrap_or_else(|| held_stream(&["Partial reply."], &gate))
    });
    let id = brief_koboldcpp_chat(&runtime, PORT);
    let (events, worker) = spawn_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    dead.store(true, Ordering::SeqCst);
    runtime.stop_streaming(&id).unwrap();
    hangs.recv_timeout(WAIT).unwrap();
    assert!(!worker.is_finished(), "the stop alone leaves the count waiting on the backend");
    runtime.stop();
    worker.join().unwrap();
    hold.open();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(matches!(outcome(&received), StreamEvent::Stopped { .. }), "{received:?}");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.content_tokens), ("Partial reply.", None));
    assert_idle(&runtime, &id);
}

#[test]
fn a_refusal_fails_the_generation_with_the_providers_message_unretried_and_logged_once_without_the_api_key() {
    let (runtime, routes) = routed("failure-refusal");
    let error = fixture("openrouter/error.json");
    let requests = openrouter(&routes, move |_| Answer::Body(404, error.clone()));
    let mark = logs::mark();
    let id = keyed_openrouter_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    let message = "No endpoints found matching your data policy.";
    assert_eq!(failure(&events), message);
    assert_eq!(received(&requests).len(), 1, "unretried");
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
    let reports = logs::reports_since(mark, message);
    assert_eq!(reports, [format!("ERROR ashyo::runtime::streaming Generation in chat {id} failed: {message}")]);
    assert!(logs::lines_since(mark).iter().all(|line| !line.contains(STUB_KEY)));
}

#[test]
fn a_send_fills_a_missing_context_size_and_fails_without_a_window() {
    let (runtime, routes) = routed("retrieval-send");
    koboldcpp_tokens(&routes, &["OK."]);
    let id = koboldcpp_chat(&runtime, PORT, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let size = live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, json!(13312));
    let message = tail_model_message(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["budget"]["context_size"], 13312);
    assert!(itemize(&runtime, &id, message.id).prompt.unwrap().budget.is_some());
    routes.route(KOBOLDCPP, |path, _| match path {
        "/api/extra/true_max_context_length" => Answer::Body(200, "not json at all".to_owned()),
        _ => Answer::Body(404, String::new()),
    });
    let id = koboldcpp_chat(&runtime, PORT, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(failure(&events).contains("context window"));
    let size = live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, Value::Null);
    assert_idle(&runtime, &id);
}

fn compatible_events(chunks: &[Value]) -> Answer {
    let mut chunks: Vec<String> = chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect();
    chunks.push("data: [DONE]\n\n".to_owned());
    events(chunks)
}

#[test]
fn a_send_without_a_base_url_fails_before_its_window_is_sought() {
    let runtime = staged("base-url-refuses");
    let id = open_chat(&runtime, openai_compatible::KEY, None, json!({"model": "m"}));
    assert_eq!(failure(&send(&runtime, &id, "Hello there.")), "Base URL is required.");
    assert_idle(&runtime, &id);
}

fn rejection(message: &str, status: u16) -> Answer {
    Answer::Body(status, json!({"error": {"message": message}}).to_string())
}

#[test]
fn an_overflow_is_retried_once_and_recorded_and_a_retried_continue_still_grows_its_usage() {
    let (runtime, routes) = routed("overflow-retry");
    let requests = openrouter(&routes, |call| match call {
        1 => rejection("Maximum context length exceeded.", 400),
        _ => events(openrouter_stream("Recovered.")),
    });
    let id = keyed_openrouter_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(received(&requests).len(), 2);
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!(*message.content, "Recovered.");
    assert_eq!(model.provider.as_deref(), Some("OpenRouter"));
    assert_eq!(model.model.as_deref(), Some("test/model-1"));
    assert_eq!(model.finish_reason.as_deref(), Some("stop"));
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["overflow_retry"], "Maximum context length exceeded.");
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let overflow_retry = itemization.prompt.unwrap().snapshot.overflow_retry;
    assert_eq!(overflow_retry.as_deref(), Some("Maximum context length exceeded."));
    assert_idle(&runtime, &id);
    let requests = openrouter(&routes, |_| rejection("Still over the window.", 400));
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(failure(&events), "Still over the window.");
    assert_eq!(received(&requests).len(), 2, "a second overflow surfaces");
    assert_idle(&runtime, &id);
    let calls = AtomicUsize::new(0);
    routes.route(COMPATIBLE, move |_, _| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => rejection("Maximum context length exceeded.", 400),
        _ => compatible_events(&[
            json!({"choices": [{"text": " More."}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 20, "completion_tokens": 3}}),
        ]),
    });
    let connection = json!({"protocol": "text_completions", "model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, &format!("http://{COMPATIBLE}/v1"), connection);
    add_user_turn(&runtime, &id, "Hello there.");
    add_turn(&runtime, &id, |chat| {
        let mut message = Message::model(chat, &Config::default());
        message.content = Arc::new("Some.".into());
        message.reply_mut().timing.content_duration = 5.0;
        message.reply_mut().completion_tokens = 7;
        message
    });
    run(&runtime, runtime.prepare_stream(&id, &Generate::Continue(tail_turn(&runtime, &id).id), None).unwrap());
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!(*message.content, "Some. More.");
    assert_eq!(model.completion_tokens, 10);
    assert!(model.timing.content_duration >= 5.0);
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
    .fold(String::new(), |mut stream, event| {
        write!(stream, "event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()).unwrap();
        stream
    })
}

fn codex_backend(
    routes: &Routes,
    generate: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> Receiver<http::Request> {
    let calls = AtomicUsize::new(0);
    routes.route(CODEX, move |path, _| match path {
        "/backend-api/codex/responses" => generate(calls.fetch_add(1, Ordering::SeqCst) + 1),
        _ => Answer::Body(404, String::new()),
    })
}

fn codex_mini_chat(runtime: &Runtime) -> String {
    let id = logged_in_codex_chat(runtime);
    set_connection(runtime, &id, json!({"model": "codex-mini"}));
    id
}

#[test]
fn a_codex_401_refreshes_the_login_and_resends_once_and_a_second_401_fails_the_generation() {
    let (runtime, routes) = routed("codex-resend");
    let refreshes = routes.route(ISSUER, |path, _| match path {
        "/oauth/token" => (200, codex_support::issued("access-2", "refresh-2")),
        _ => (404, String::new()),
    });
    let requests = codex_backend(&routes, |call| match call {
        1 => rejection("Unauthorized.", 401),
        2 => rejection("Your input exceeds the context window: context_length_exceeded.", 400),
        _ => Answer::Body(200, codex_stream("Recovered.")),
    });
    let id = codex_mini_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let bearers: Vec<Option<String>> = requests.try_iter().map(|r| r.bearer()).collect();
    let (old, new) = (Some("access-1".into()), Some("access-2".into()));
    assert_eq!(bearers, [old, new.clone(), new]);
    let refreshed: Vec<String> = refreshes.try_iter().map(|request| request.path).collect();
    assert_eq!(refreshed, ["/oauth/token"]);
    assert_eq!(*tail_model_message(&runtime, &id).content, "Recovered.");
    assert_idle(&runtime, &id);
    let requests = codex_backend(&routes, |_| rejection("Unauthorized.", 401));
    let id = codex_mini_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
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
    let (runtime, routes) = routed(&name);
    let runtime = Arc::new(runtime);
    let last = match end {
        End::Failure => r#"data: {"error":{"message":"The model fell over."}}"#.to_owned() + "\n\n",
        End::Finish | End::Stop => "data: {}\n\n".to_owned(),
    };
    let token = |token: &str| format!("data: {}\n\n", json!({"token": token}));
    let gate = Gate::default();
    let held = gate.clone();
    routes.route(KOBOLDCPP, move |path, body| {
        if path == "/api/extra/abort" {
            held.open();
        }
        let rest = vec![token(" glowing.") + &last];
        koboldcpp_answer(path, body).unwrap_or_else(|| Answer::Paused(vec![token(" Brightly")], held.clone(), rest))
    });
    let id = brief_koboldcpp_chat(&runtime, PORT);
    populate(&runtime, &id, populate_standard_transcript);
    let path = scratch::saved(&runtime, &id);
    let before = fs::read(&path).unwrap();
    let tail = tail_turn(&runtime, &id).id;
    let (events, worker) = if continued {
        spawn(&runtime, runtime.prepare_stream(&id, &Generate::Continue(tail), None).unwrap())
    } else {
        spawn_send(&runtime, &id, "Shine on.")
    };
    until_delta(&events);
    if let Some(during) = during {
        during(&runtime, &live_chat(&runtime, &id));
    }
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(fs::read(&path).unwrap() == before, "{name}: nothing written mid-stream");
    match end {
        End::Stop => runtime.stop_streaming(&id).unwrap(),
        End::Finish | End::Failure => gate.open(),
    }
    worker.join().unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let (saved, chat) = (Store::new(&path).open().unwrap(), live_chat(&runtime, &id));
    let stands = (chat.meta(), chat.state, chat.turns.to_vec(), chat.draft);
    assert_eq!((saved.meta, saved.state, saved.turns, saved.draft), stands, "{name}: the end as it stands");
}

#[test]
fn nothing_is_written_while_a_reply_streams_and_all_of_it_after_with_the_changes_made_during_a_continue() {
    let ends = [false, true].into_iter().flat_map(|continued| {
        [End::Finish, End::Stop, End::Failure].map(|end| thread::spawn(move || stream_to_the_end(continued, end, None)))
    });
    let mut streams: Vec<_> = ends.collect();
    streams.push(thread::spawn(|| {
        stream_to_the_end(
            true,
            End::Finish,
            Some(|runtime, chat| {
                let (first, held) = (&chat.turns[0], &chat.turns[3]);
                runtime.set_turns_enabled(&chat.id, std::slice::from_ref(&held.id), false).unwrap();
                runtime.label_turn(&chat.id, &Spot::owned(held.id), "held").unwrap();
                runtime.label_turn(&chat.id, &Spot::owned(first.id), "first").unwrap();
                runtime.edit_message(&chat.id, first.id, first.alternates[0].id, false, "Hello again.").unwrap();
            }),
        );
    }));
    for streamed in streams {
        streamed.join().unwrap();
    }
}

#[test]
fn a_stream_ends_at_its_last_event_while_the_connection_stays_open() {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(scratch::paths("stream-last"), &routes);
    let hold = Gate::default();
    let held = hold.clone();
    let chunks = || vec!["data: first\n\n".to_owned(), "data: last\n\n".to_owned()];
    routes.route(KOBOLDCPP, move |_, _| Answer::Held(chunks(), held.clone()));
    let url = format!("http://{KOBOLDCPP}/x");
    let request =
        transport::Request::new(&Backend::default(), "Stub", &url, Vec::new(), String::new(), |_| String::new());
    let request = request.decoding(|event| {
        let delta = Delta { content: event.unwrap_or_default().to_owned(), ..Delta::default() };
        Ok(if event == Some("last") { Event::Last(delta) } else { Event::Delta(delta) })
    });
    let mut contents = Vec::new();
    runtime.run_request_stream(&request, |delta| contents.push(delta.content.clone())).unwrap();
    assert_eq!(contents, ["first", "last"], "ended with the connection held open");
    hold.open();
}
