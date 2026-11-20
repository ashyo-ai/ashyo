use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ashyo::chat::{self, Chat, Message, Patch, Role, Spot, Turn};
use ashyo::config::{GenerationType, Kind};
use ashyo::context::{Itemization, ItemizationStatus};
use ashyo::provider::{koboldcpp, openai_compatible};
use ashyo::runtime::{Branching, Connection, Error, Generate, Generation, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::storage::{Name, Storage};
use ashyo::view::{ContextUsage, TurnView};
use serde_json::{Value, json};

use crate::bundle;
use crate::http;
use crate::logs;
use crate::memory::Memory;
use crate::runtime::record_reply;
use crate::scratch;
use crate::staging;
use crate::transcript;

use bundle::contents;
use http::{Answer, Gate, Routes, received};
use staging::{
    STUB_ACCOUNT, STUB_KEY, add_model_turn, add_user_turn, brief_koboldcpp_chat, fixture, koboldcpp_chat, live_chat,
    open_chat, populate, rain_trigger, roll_rain, scalar, set_connection, stage_book, stage_context, stage_rows,
    stage_stub_account, staged, test_model_chat, turn_view, wait_refreshed,
};
use transcript::populate_standard_transcript;
use uuid::Uuid;

const KOBOLDCPP: &str = "127.0.0.1:5001";

const OPENROUTER: &str = "openrouter.ai";

fn routed() -> (Runtime, Routes) {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    staging::stage(&runtime, json!({}));
    (runtime, routes)
}

fn connection(runtime: &Runtime, chat_id: &str) -> rusqlite::Connection {
    runtime.flush();
    scratch::backing().connection(&scratch::listed(runtime, chat_id).unwrap().name)
}

fn read_record(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Option<Value> {
    runtime.flush();
    scratch::backing().store(&scratch::listed(runtime, chat_id)?.name).records().unwrap()?.record(message_id).unwrap()
}

fn itemize(runtime: &Runtime, chat_id: &str, message_id: Uuid) -> Itemization {
    runtime.read_message_itemization(chat_id, message_id).unwrap()
}

fn asked_to_abort(requests: &http::Requests) -> bool {
    while let Ok(request) = requests.recv_timeout(Duration::from_secs(10)) {
        if request.path == "/api/extra/abort" {
            return true;
        }
    }
    false
}

fn paths(requests: &http::Requests) -> Vec<String> {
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

fn koboldcpp(routes: &Routes, generate: impl Fn() -> Answer + Send + Sync + 'static) -> http::Requests {
    routes.route(KOBOLDCPP, move |path, body| koboldcpp_answer(path, body).unwrap_or_else(&generate))
}

fn koboldcpp_tokens(routes: &Routes, tokens: &'static [&'static str]) -> http::Requests {
    koboldcpp(routes, move || Answer::Events(koboldcpp_stream(tokens)))
}

fn replying_chat(tokens: &'static [&'static str]) -> (Runtime, String, http::Requests) {
    let (runtime, routes) = routed();
    let requests = koboldcpp_tokens(&routes, tokens);
    let id = brief_koboldcpp_chat(&runtime);
    (runtime, id, requests)
}

fn openrouter(routes: &Routes, generate: impl Fn(usize) -> Answer + Send + Sync + 'static) -> http::Requests {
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
    let events = staging::stream_events(runtime);
    runtime.stream(generation);
    events.try_iter().collect()
}

fn send(runtime: &Runtime, id: &str, content: &str) -> Vec<StreamEvent> {
    let events = staging::stream_events(runtime);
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

const DELTA: (&str, Uuid) = ("delta", Uuid::nil());

fn sequence(events: &[StreamEvent]) -> Vec<(&'static str, Uuid)> {
    events
        .iter()
        .map(|event| match event {
            StreamEvent::Start { turn, .. } => ("start", turn.id),
            StreamEvent::Append { turn, .. } => ("append", turn.id),
            StreamEvent::Update { turn, .. } => ("update", turn.id),
            StreamEvent::Delta { .. } => DELTA,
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
    events.last().expect("a terminal event")
}

fn assert_idle(runtime: &Runtime, id: &str) {
    let chat = live_chat(runtime, id);
    assert!(!chat.streaming);
}

struct Sent {
    runtime: Runtime,
    id: String,
    requests: http::Requests,
    events: Vec<StreamEvent>,
    stale: Uuid,
    logged: Vec<String>,
    copied: bool,
}

fn sent() -> Sent {
    let (runtime, id, requests) = replying_chat(&["Hello", " there."]);
    let stale = add_user_turn(&runtime, &id, "Earlier.");
    populate(&runtime, &id, |chat| {
        let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[0]);
        turn.alternates[0].stamp_content_tokens(99, chat::hash("Once."));
    });
    let turns = |runtime: &Runtime| runtime.with_chat(&id, |chat| Arc::as_ptr(&chat.turns)).unwrap();
    let before = turns(&runtime);
    let mark = logs::mark();
    let events = send(&runtime, &id, "Hi.");
    let (logged, copied) = (logs::lines_since(mark), turns(&runtime) != before);
    Sent { runtime, id, requests, events, stale, logged, copied }
}

#[test]
fn a_send_writes_neither_the_prompt_nor_the_reply_to_the_log() {
    let Sent { logged, .. } = sent();
    assert!(!logged.iter().any(|line| line.contains("Hi.") || line.contains("Hello")));
}

#[test]
fn a_send_leaves_the_turns_it_was_given_unchanged() {
    let Sent { copied, .. } = sent();
    assert!(!copied, "the turns were copied on write");
}

#[test]
fn a_send_streams_its_events_in_order_for_its_chat() {
    let Sent { runtime, id, events, .. } = sent();
    let [earlier, sent, reply] = turn_ids(&runtime, &id)[..] else {
        panic!("an earlier turn, a sent turn and a reply");
    };
    let expected =
        [("append", sent), ("update", sent), ("start", reply), ("update", earlier), DELTA, DELTA, ("finished", reply)];
    assert_eq!(sequence(&events), expected);
    assert_eq!(deltas(&events), [("Hello", ""), (" there.", "")]);
    let ids = events.iter().filter_map(|event| match event {
        StreamEvent::Delta { chat_id, .. } | StreamEvent::Finished { chat_id, .. } => Some(chat_id),
        _ => None,
    });
    assert!(ids.into_iter().all(|chat_id| *chat_id == id));
}

#[test]
fn a_send_adds_the_sent_message_counted_and_restamps_a_stale_earlier_one() {
    let Sent { runtime, id, stale, .. } = sent();
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.item_count(), 3);
    assert_eq!(chat.find_message(stale).unwrap().content_tokens, Some(8), "the stale stamp counted again");
    let said = &chat.turns[1].alternates[0];
    assert_eq!((said.reply.is_none(), said.content.as_str(), said.content_tokens), (true, "Hi.", Some(3)));
}

#[test]
fn a_reply_is_the_characters_model_message_with_its_provider_model_counts_and_timing() {
    let Sent { runtime, id, logged, .. } = sent();
    let character = live_chat(&runtime, &id).state.selection(Kind::Character).map(str::to_owned);
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    let spoken = (message.content.as_str(), message.role, Some(message.participant.to_string()));
    assert_eq!(spoken, ("Hello there.", Role::Assistant, character));
    assert_eq!((model.provider.as_deref(), model.model.as_deref()), (Some("KoboldCPP"), Some("stub-model")));
    let counts = (model.completion_tokens, message.content_tokens, message.content_hash.is_some());
    assert_eq!((counts, model.reasoning_tokens, model.reasoning_hash), ((12, Some(12), true), 0, None));
    assert!(model.timing.reply_received_time.is_some() && model.timing.generation_duration > 0.0);
    let summary = format!(" content tokens; {:.3} s of generation", model.timing.generation_duration);
    assert!(logged.iter().any(|line| line.starts_with("INFO ") && line.ends_with(&summary)), "{logged:#?}");
}

#[test]
fn a_finished_reply_whose_token_count_fails_is_kept_uncounted() {
    let (runtime, routes) = routed();
    routes.route(KOBOLDCPP, |path, body| match path {
        "/api/extra/tokencount" if body.contains("Hello there.") => Answer::Body(500, "{}".to_owned()),
        _ => koboldcpp_answer(path, body).unwrap_or_else(|| Answer::Events(koboldcpp_stream(&["Hello", " there."]))),
    });
    let id = brief_koboldcpp_chat(&runtime);
    send(&runtime, &id, "Hi.");
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.reply.as_deref().unwrap().completion_tokens), ("Hello there.", 0));
}

#[test]
fn a_koboldcpp_reply_names_the_chats_model_as_it_records_it_without_its_prefix() {
    let Sent { runtime, id, .. } = sent();
    assert_eq!(runtime.chat_status(&id).unwrap().name.as_deref(), Some("stub-model"));
}

#[test]
fn a_finished_send_leaves_the_chat_idle_with_its_usage_and_a_record_of_the_send() {
    let Sent { runtime, id, .. } = sent();
    let message = tail_model_message(&runtime, &id);
    assert_idle(&runtime, &id);
    let total = itemize(&runtime, &id, message.id).prompt.map(|prompt| prompt.overview.total);
    assert_eq!(runtime.context_usage(&id).unwrap(), ContextUsage { used: total, size: Some(8192) });
    assert_eq!(read_record(&runtime, &id, message.id).unwrap()["request_type"], "send");
}

#[test]
fn a_send_streams_from_the_generate_endpoint_without_asking_for_the_window_it_has() {
    let Sent { requests, .. } = sent();
    let streamed = paths(&requests);
    assert!(streamed.contains(&"/api/extra/generate/stream".to_owned()));
    assert!(!streamed.contains(&"/api/extra/true_max_context_length".to_owned()));
}

#[test]
fn a_send_with_nothing_to_send_replies_to_the_transcript() {
    let Sent { runtime, id, .. } = sent();
    assert!(matches!(outcome(&send(&runtime, &id, "")), StreamEvent::Finished { .. }));
    assert_eq!(live_chat(&runtime, &id).item_count(), 4);
}

#[test]
fn enter_in_the_preview_sends_the_prompt_it_froze() {
    let (runtime, id, requests) = replying_chat(&["OK."]);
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
    let sent = live_chat(&runtime, &id).find_message(typed.id).unwrap().clone();
    assert_eq!((sent.content.as_str(), sent.time_created), (typed.content.as_str(), typed.time_created), "draft sent");
    let reply = tail_model_message(&runtime, &id);
    assert_eq!(itemize(&runtime, &id, reply.id).prompt.unwrap().snapshot.id, preview.prompt.snapshot.id);
}

#[test]
fn a_preview_frozen_without_a_window_is_planned_again_within_it_keeping_its_lore_rolls() {
    let (runtime, _, _) = replying_chat(&["OK."]);
    stage_rows(&runtime, &json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    stage_book(&runtime, &json!([{"constant": true, "probability": 30, "content": "Rain falls."}]));
    let id = koboldcpp_chat(&runtime, Some("Be brief."));
    let send = Generate::Send("Hi.".to_owned());
    let mut preview = runtime.inspect(&id, &send).unwrap();
    assert_eq!(preview.prompt.snapshot.budget, None);
    roll_rain(&mut preview.prompt.snapshot, 7);
    let events = run(&runtime, runtime.prepare_stream(&id, &send, Some(preview.clone())).unwrap());
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    let sent = itemize(&runtime, &id, tail_model_message(&runtime, &id).id).prompt.unwrap().snapshot;
    assert!(sent.id != preview.prompt.snapshot.id && sent.budget.is_some(), "planned again within the window");
    assert_eq!(rain_trigger(&sent), "Constant, rolled 7 of 30%");
}

#[test]
fn a_reopened_chat_reads_its_lore_periods_from_the_file_for_previews_and_sends() {
    let runtime = staged();
    stage_rows(&runtime, &json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    stage_book(&runtime, &json!([{"keys": ["dragon"], "sticky": 4, "content": "A dragon circles."}]));
    let id = brief_koboldcpp_chat(&runtime);
    add_user_turn(&runtime, &id, "A dragon lands.");
    record_reply(&runtime, &id, "OK.");
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let refreshed = staging::stream_events(&runtime);
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&refreshed, &id);
    let sticky = "Sticky, 2 more messages";
    let preview = runtime.inspect(&id, &Generate::Send("Hello.".to_owned())).unwrap();
    assert_eq!(rain_trigger(&preview.prompt.snapshot), sticky, "the preview");
    add_user_turn(&runtime, &id, "Hello.");
    let chat = live_chat(&runtime, &id);
    let connection = Connection::new(&runtime, &chat, &runtime.config()).unwrap();
    let sent = connection.freeze_prompt_snapshot(&chat, GenerationType::Send, None, None).unwrap();
    assert_eq!(rain_trigger(&sent), sticky, "the send");
}

#[test]
fn a_send_needs_a_provider() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let error = runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    assert_eq!(live_chat(&runtime, &id).item_count(), 0);
}

fn empty_replies() -> (Runtime, String, Vec<StreamEvent>) {
    let (runtime, routes) = routed();
    koboldcpp(&routes, || Answer::Events(vec!["data: [DONE]\n\n".to_owned()]));
    let id = brief_koboldcpp_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    (runtime, id, events)
}

#[test]
fn an_empty_reply_is_discarded() {
    let (runtime, id, events) = empty_replies();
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
fn a_discarded_swipe_carries_the_swiped_turn_as_it_stands() {
    let (runtime, id, _) = empty_replies();
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id).id;
    let events = run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(turn), None).unwrap());
    let discarded = turn_of(&events, events.len() - 1, "discarded");
    assert_eq!((discarded, discarded.message_count()), (&turn_view(&runtime, &id, turn), 1));
}

#[test]
fn a_chat_without_a_record_has_no_usage_and_its_providers_window_as_its_size() {
    let runtime = scratch::runtime();
    staging::stage(&runtime, json!({}));
    let id = runtime.create_chat(false);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, None));
    let id = brief_koboldcpp_chat(&runtime);
    let usage = runtime.context_usage(&id).unwrap();
    assert_eq!((usage.used, usage.size), (None, Some(8192)));
}

struct Usages {
    runtime: Runtime,
    id: String,
    asked: Uuid,
    second: Uuid,
    earlier: ContextUsage,
    latest: ContextUsage,
}

fn usages() -> Usages {
    let runtime = staged();
    let id = brief_koboldcpp_chat(&runtime);
    add_user_turn(&runtime, &id, "Hello there.");
    let first = record_reply(&runtime, &id, "Hi.");
    let asked = add_user_turn(&runtime, &id, "And again, at more length than before.");
    let second = record_reply(&runtime, &id, "Hi.");
    let total = |message: Uuid| itemize(&runtime, &id, message).prompt.map(|prompt| prompt.overview.total);
    let [earlier, latest] = [total(first), total(second)].map(|used| ContextUsage { used, size: Some(8192) });
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    Usages { runtime, id, asked, second, earlier, latest }
}

#[test]
fn a_closed_chat_has_no_usage_and_a_reopened_one_reads_its_last_prompt_from_its_records() {
    let Usages { runtime, id, earlier, latest, .. } = usages();
    assert!(latest.used > earlier.used);
    assert!(runtime.context_usage(&id).is_err());
    runtime.open_chat(&id).unwrap();
    assert!(live_chat(&runtime, &id).prompt_snapshots.is_empty());
    assert_eq!(runtime.context_usage(&id).unwrap(), latest);
}

const NAMED: &str = "UPDATE message SET record = (SELECT record FROM message WHERE id = ?2) WHERE id = ?1";

const CLEARED: &str = "UPDATE message SET record = NULL WHERE id = ?1";

#[test]
fn a_record_counts_while_a_message_besides_its_own_names_it() {
    let Usages { runtime, id, asked, second, latest, .. } = usages();
    let database = connection(&runtime, &id);
    database.execute(NAMED, [asked.as_bytes(), second.as_bytes()]).unwrap();
    database.execute(CLEARED, [second.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), latest);
}

#[test]
fn a_record_no_message_names_is_skipped_for_an_older_one() {
    let Usages { runtime, id, second, earlier, .. } = usages();
    connection(&runtime, &id).execute(CLEARED, [second.as_bytes()]).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), earlier);
}

#[test]
fn the_usage_is_held_from_the_load_and_its_records_not_read_again() {
    let Usages { runtime, id, latest, .. } = usages();
    runtime.open_chat(&id).unwrap();
    connection(&runtime, &id).execute("UPDATE record SET data = 'not a record'", []).unwrap();
    assert_eq!(runtime.context_usage(&id).unwrap(), latest);
}

#[test]
fn the_sent_content_and_the_finished_reply_are_formatted_while_the_stream_stays_raw() {
    let (runtime, routes) = routed();
    let formatting = json!({"normalize_whitespace": true, "trim_spaces": true, "trim_incomplete_sentences": true});
    stage_context(&runtime, formatting);
    koboldcpp_tokens(&routes, &["Answer. And th"]);
    let id = brief_koboldcpp_chat(&runtime);
    let events = send(&runtime, &id, "  Hello\n\n\n\nthere.  ");
    assert_eq!(live_chat(&runtime, &id).turns[0].alternates[0].content.as_str(), "Hello\n\nthere.");
    assert_eq!(deltas(&events), [("Answer. And th", "")], "streamed raw");
    assert_eq!(tail_model_message(&runtime, &id).content.as_str(), "Answer.");
}

struct FailedWrite {
    runtime: Runtime,
    id: String,
    name: String,
    reply: Uuid,
    events: Receiver<StreamEvent>,
    mark: usize,
    failures: Vec<String>,
}

fn failed_write() -> FailedWrite {
    let runtime = staged();
    let id = brief_koboldcpp_chat(&runtime);
    let name = scratch::saved(&runtime, &id);
    scratch::backing().fail(Name::Chat(&name), Some("unwritable"));
    add_user_turn(&runtime, &id, "Hi.");
    let reply = record_reply(&runtime, &id, "Kept.");
    let events = staging::stream_events(&runtime);
    let mark = logs::mark();
    let failures = runtime.flush();
    FailedWrite { runtime, id, name, reply, events, mark, failures }
}

#[test]
fn a_failed_write_is_reported_naming_its_chat() {
    let FailedWrite { id, name, events, failures, .. } = failed_write();
    assert_eq!(failures.len(), 1, "{failures:?}");
    let named = format!("Could not save {}: ", name.trim_end_matches(".db"));
    assert!(failures[0].starts_with(&named), "{}", failures[0]);
    let failed = events.try_iter().find_map(|event| match event {
        StreamEvent::WriteFailed { chat_id, error } => Some((chat_id, error.to_string())),
        _ => None,
    });
    assert_eq!(failed, Some((id, failures[0].clone())));
}

#[test]
fn a_failed_write_keeps_the_chat_to_retry_and_reports_and_logs_it_once() {
    let FailedWrite { runtime, id, events, mark, failures, .. } = failed_write();
    events.try_iter().for_each(drop);
    assert_eq!(runtime.flush(), failures, "retried on the next write");
    assert!(!events.try_iter().any(|event| matches!(event, StreamEvent::WriteFailed { .. })), "reported once");
    assert_eq!(logs::reports_since(mark, &id).len(), 1, "and logged once");
    assert!(live_chat(&runtime, &id).unsaved(), "kept to retry");
}

#[test]
fn a_chat_whose_write_failed_is_written_whole_once_it_can_be() {
    let FailedWrite { runtime, id, name, reply, .. } = failed_write();
    scratch::backing().fail(Name::Chat(&name), None);
    assert!(read_record(&runtime, &id, reply).is_some(), "written on the next try");
    assert_eq!(scratch::backing().store(&name).open().unwrap(), contents(&live_chat(&runtime, &id)));
}

fn swiped_tail() -> (Runtime, String, http::Requests, Uuid, Vec<Uuid>, Vec<StreamEvent>) {
    let (runtime, id, requests) = replying_chat(&["Another", " take."]);
    populate(&runtime, &id, populate_standard_transcript);
    let mut earlier = turn_ids(&runtime, &id);
    let swiped = earlier.pop().unwrap();
    let events = run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(swiped), None).unwrap());
    (runtime, id, requests, swiped, earlier, events)
}

#[test]
fn a_swipe_streams_another_alternate_of_the_tail_turn() {
    let (runtime, id, _, swiped, earlier, events) = swiped_tail();
    let mut expected = vec![("start", swiped)];
    expected.extend(earlier.iter().map(|&turn| ("update", turn)));
    expected.extend([DELTA, DELTA, ("finished", swiped)]);
    assert_eq!(sequence(&events), expected);
    let turn = tail_turn(&runtime, &id);
    assert_eq!((turn.id, turn.item_count(), turn.active_message), (swiped, 2, Some(1)));
}

#[test]
fn a_swipe_replies_as_the_character_from_a_prompt_without_the_swiped_turn() {
    let (runtime, id, requests, swiped, _, _) = swiped_tail();
    let message = tail_model_message(&runtime, &id);
    assert_eq!((message.content.as_str(), message.role), ("Another take.", Role::Assistant));
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!((&record["request_type"], &record["skipped_turn_id"]), (&json!("swipe"), &json!(swiped)));
    let prompt = requests.try_iter().find(|request| request.path == "/api/extra/generate/stream").unwrap().body;
    assert!(!prompt.contains("Once upon a time"));
}

#[test]
fn a_swipe_no_longer_at_the_tail_finishes_unsent() {
    let (runtime, routes) = routed();
    let id = brief_koboldcpp_chat(&runtime);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let turn = tail_turn(&runtime, &id);
    let generation = runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None).unwrap();
    add_user_turn(&runtime, &id, "Never mind.");
    let events = run(&runtime, generation);
    match &events[..] {
        [StreamEvent::Finished { turn: kept, .. }] => {
            assert_eq!(kept, &turn_view(&runtime, &id, turn.id));
        }
        events => panic!("{events:?}"),
    }
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.find_turn(turn.id).unwrap().item_count(), 1);
    assert_eq!(routes.requests(), 0);
}

fn moved_chat(runtime: &Runtime) -> String {
    let id = brief_koboldcpp_chat(runtime);
    for said in ["Hello.", "Again."] {
        add_user_turn(runtime, &id, said);
        record_reply(runtime, &id, "Hi.");
    }
    assert_eq!(runtime.flush(), Vec::<String>::new());
    id
}

fn replying_moved_chat() -> (Runtime, String) {
    let (runtime, routes) = routed();
    koboldcpp_tokens(&routes, &["Hi."]);
    let id = moved_chat(&runtime);
    (runtime, id)
}

fn path(runtime: &Runtime, id: &str) -> Vec<Turn> {
    live_chat(runtime, id).path().into_iter().map(|turn| Turn::clone(turn)).collect()
}

struct MovedReply {
    runtime: Runtime,
    id: String,
    reply: Uuid,
    copy: Uuid,
    before: Itemization,
    rows: ([i64; 3], [i64; 3]),
}

fn moved_reply() -> MovedReply {
    let runtime = staged();
    let id = moved_chat(&runtime);
    let [_, reply, second, _] = <[Turn; 4]>::try_from(path(&runtime, &id)).unwrap();
    let reply = reply.alternates[0].id;
    let rows = |runtime: &Runtime| {
        let name = scratch::saved(runtime, &id);
        ["message", "text", "record"]
            .map(|table| scalar(&scratch::backing(), &name, &format!("SELECT count(*) FROM {table}")))
    };
    let earlier = rows(&runtime);
    let before = itemize(&runtime, &id, reply);
    runtime.branch(&id, &Branching::Move(vec![second.id], 1)).unwrap();
    let later = rows(&runtime);
    let copy = path(&runtime, &id)[2].alternates[0].id;
    MovedReply { runtime, id, reply, copy, before, rows: (earlier, later) }
}

#[test]
fn a_move_adds_two_copies_and_no_text_or_record() {
    let MovedReply { before, rows: ([messages, texts, records], later), .. } = moved_reply();
    assert!(!before.moved);
    assert_eq!(later, [messages + 2, texts, records], "two copies in, the tail shared, no new text or record");
}

#[test]
fn a_moved_replys_copy_is_marked_moved_and_shares_its_originals_itemization_and_record() {
    let MovedReply { runtime, id, reply, copy, before, .. } = moved_reply();
    let copied = itemize(&runtime, &id, copy);
    assert_eq!((copied.status, copied.moved), (ItemizationStatus::Recorded, true));
    let (copied, before) = (copied.prompt.unwrap(), before.prompt.unwrap());
    assert_eq!((copied.snapshot, copied.artifact), (before.snapshot, before.artifact));
    assert_eq!(read_record(&runtime, &id, copy).unwrap(), read_record(&runtime, &id, reply).unwrap());
}

#[test]
fn a_moved_replys_copy_is_saved_marked_moved() {
    let MovedReply { runtime, id, copy, .. } = moved_reply();
    let bundle = scratch::backing().store(&scratch::saved(&runtime, &id)).open().unwrap();
    let messages = bundle.turns.iter().flat_map(|turn| &turn.alternates);
    let saved_marks: Vec<(Uuid, bool)> = messages.map(|message| (message.id, message.moved)).collect();
    assert!(saved_marks.contains(&(copy, true)));
}

#[test]
fn a_swipe_of_a_shared_turn_changes_only_the_active_branch_s_copy_and_leaves_a_moved_copy_marked() {
    let said = |turn: &Turn| turn.alternates.iter().map(|message| message.content.to_string()).collect::<Vec<_>>();
    let (runtime, id) = replying_moved_chat();
    let reply = path(&runtime, &id)[1].id;
    runtime.branch(&id, &Branching::Delete(vec![reply])).unwrap();
    let shared = path(&runtime, &id).remove(2);
    run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(shared.id), None).unwrap());
    let own = path(&runtime, &id).remove(2);
    assert!(own.id != shared.id && said(&own) != said(&shared), "the change on a copy");
    let left = live_chat(&runtime, &id).find_turn(shared.id).unwrap().clone();
    assert_eq!(said(&left), said(&shared), "the branch it was shared with as it was");
    let (runtime, id) = replying_moved_chat();
    let reply = path(&runtime, &id)[1].id;
    runtime.branch(&id, &Branching::Move(vec![reply], 3)).unwrap();
    let moved = path(&runtime, &id).remove(3);
    let (copy, copy_id) = (moved.id, moved.alternates[0].id);
    run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(copy), None).unwrap());
    assert!(!tail_model_message(&runtime, &id).moved, "a swipe is a new message");
    assert!(live_chat(&runtime, &id).find_message(copy_id).unwrap().moved, "and leaves the copy marked");
}

fn koboldcpp_holding(routes: &Routes, tokens: &'static [&'static str]) -> (http::Requests, Gate) {
    let gate = Gate::default();
    let held = gate.clone();
    let requests = routes.route(KOBOLDCPP, move |path, body| {
        if path == "/api/extra/abort" {
            held.open();
        }
        let chunks = tokens.iter().map(|token| format!("data: {}\n\n", json!({"token": token})));
        koboldcpp_answer(path, body).unwrap_or_else(|| Answer::Held(chunks.collect(), held.clone()))
    });
    (requests, gate)
}

fn holding_chat(tokens: &'static [&'static str]) -> (Runtime, Routes, String, http::Requests, Gate) {
    let (runtime, routes) = routed();
    let (requests, gate) = koboldcpp_holding(&routes, tokens);
    let id = brief_koboldcpp_chat(&runtime);
    (runtime, routes, id, requests, gate)
}

const WAIT: Duration = Duration::from_secs(5);

fn start_send(runtime: &Runtime, id: &str, content: &str) -> Receiver<StreamEvent> {
    let events = staging::stream_events(runtime);
    runtime.start_stream(runtime.prepare_stream(id, &Generate::Send(content.to_owned()), None).unwrap());
    events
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

fn stopped() -> (Runtime, Routes, String, http::Requests, Vec<StreamEvent>) {
    let (runtime, routes, id, requests, _) = holding_chat(&["Partial reply."]);
    let events = start_send(&runtime, &id, "Hello there.");
    let mut received = until_delta(&events);
    runtime.stop_streaming(&id).unwrap();
    runtime.wait_idle();
    received.extend(events.try_iter());
    (runtime, routes, id, requests, received)
}

#[test]
fn a_stop_ends_the_stream_on_the_stopped_reply_as_it_stands() {
    let (runtime, _, id, _, received) = stopped();
    let [sent, reply] = turn_ids(&runtime, &id)[..] else {
        panic!("a sent turn and a reply");
    };
    let expected = [("append", sent), ("update", sent), ("start", reply), DELTA, ("stopped", reply)];
    assert_eq!(sequence(&received), expected);
    assert!(matches!(&received[4], StreamEvent::Stopped { chat_id, .. } if *chat_id == id));
    assert_eq!(turn_of(&received, 4, "stopped"), &turn_view(&runtime, &id, reply));
}

#[test]
fn a_stopped_reply_keeps_its_partial_text_counted_and_recorded() {
    let (runtime, _, id, _, _) = stopped();
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    assert_eq!(*message.content, "Partial reply.");
    assert_eq!((model.completion_tokens, message.content_tokens), (14, Some(14)), "a stopped reply is counted");
    assert!(read_record(&runtime, &id, message.id).is_some());
}

#[test]
fn a_stop_aborts_the_backend_and_leaves_the_chat_idle() {
    let (runtime, _, id, requests, _) = stopped();
    assert_idle(&runtime, &id);
    assert!(asked_to_abort(&requests));
}

#[test]
fn stopping_a_chat_that_is_not_streaming_is_refused() {
    let (runtime, _, id, _, _) = stopped();
    assert_eq!(runtime.stop_streaming(&id).unwrap_err().to_string(), "Chat is not streaming.");
}

#[test]
fn a_reply_stopped_before_any_text_is_discarded() {
    let (runtime, routes, id, _, _) = stopped();
    koboldcpp_holding(&routes, &[]);
    let events = start_send(&runtime, &id, "Hello again.");
    let mut received = until(&events, |event| matches!(event, StreamEvent::Start { .. }));
    runtime.stop_streaming(&id).unwrap();
    runtime.wait_idle();
    received.extend(events.try_iter());
    assert!(matches!(outcome(&received), StreamEvent::Discarded { turn: None, stopped: true, .. }), "{received:?}");
    assert_eq!(live_chat(&runtime, &id).item_count(), 3);
}

#[test]
fn a_reply_reaching_a_line_the_persona_speaks_ends_there_finished_and_aborts_the_backend() {
    let (runtime, _routes, id, requests, _) = holding_chat(&["Hi.", "\nUser", ": More.", " Even more."]);
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(deltas(&events), [("Hi.", "")]);
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }), "{events:?}");
    assert_eq!(tail_model_message(&runtime, &id).content.as_str(), "Hi.");
    assert!(asked_to_abort(&requests));
    assert_idle(&runtime, &id);
}

#[test]
fn stopping_a_swipe_still_preparing_sends_nothing_and_leaves_the_chat_as_it_was() {
    let (runtime, routes) = routed();
    let id = brief_koboldcpp_chat(&runtime);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "First take.");
    let first = path(&runtime, &id)[0].id;
    runtime.branch(&id, &Branching::Delete(vec![first])).unwrap();
    runtime.flush();
    let before = live_chat(&runtime, &id).turns.clone();
    let turn = path(&runtime, &id).remove(0);
    let generation = runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None);
    runtime.stop_streaming(&id).unwrap();
    let events = run(&runtime, generation.unwrap());
    assert!(
        matches!(outcome(&events), StreamEvent::Discarded { turn: Some(kept), stopped: true, .. } if kept.id == turn.id)
    );
    assert_eq!(live_chat(&runtime, &id).turns, before, "the shared turn as it was");
    assert!(!live_chat(&runtime, &id).unsaved(), "nothing to write");
    assert_eq!(routes.requests(), 0, "nothing sent");
    assert_idle(&runtime, &id);
}

#[test]
fn stopping_a_send_while_it_gathers_its_prompt_sends_nothing_and_discards_it_at_once() {
    let (runtime, routes) = routed();
    let ((arrive, arrivals), held) = (mpsc::channel(), Gate::default());
    let holding = held.clone();
    routes.route("127.0.0.1:5002", move |_, _| {
        let _ = arrive.send(());
        holding.wait();
        (500, String::new())
    });
    let id = brief_koboldcpp_chat(&runtime);
    set_connection(&runtime, &id, json!({"port": 5002}));
    let mark = logs::mark();
    let events = start_send(&runtime, &id, "Hello there.");
    arrivals.recv_timeout(WAIT).expect("the send never began gathering");
    runtime.stop_streaming(&id).unwrap();
    held.open();
    runtime.wait_idle();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(
        matches!(&received[..], [StreamEvent::Append { .. }, StreamEvent::Discarded { turn: None, stopped: true, .. }]),
        "{received:?}"
    );
    assert_idle(&runtime, &id);
    assert_eq!(logs::reports_since(mark, &id), Vec::<String>::new());
    let cut = |line: &String| line.contains("fell back a rung: The request was cancelled.");
    assert!(logs::lines_since(mark).iter().any(cut), "the stop cut the gathering short, not the server");
}

#[test]
fn stopping_a_send_while_it_plans_its_prompt_sends_nothing_and_discards_it_at_once() {
    let (runtime, routes) = routed();
    let runtime = Arc::new(runtime);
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
        _ => Answer::Events(koboldcpp_stream(&["Never sent."])),
    });
    let id = brief_koboldcpp_chat(&runtime);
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
    let runtime = staged();
    let id = brief_koboldcpp_chat(&runtime);
    add_user_turn(&runtime, &id, "Hello there.");
    add_model_turn(&runtime, &id, "Hi.");
    let (earlier, turn) = (live_chat(&runtime, &id).turns[0].id, tail_turn(&runtime, &id));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Go on.".to_owned()), None).unwrap();
    let refused = [
        runtime.prepare_stream(&id, &Generate::Send("Again.".to_owned()), None).unwrap_err(),
        runtime.prepare_stream(&id, &Generate::Swipe(turn.id), None).unwrap_err(),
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
fn deleting_a_streaming_chat_stops_it_first() {
    let (runtime, _routes, id, requests, _) = holding_chat(&["Partial."]);
    add_user_turn(&runtime, &id, "Hello there.");
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let refreshed = staging::stream_events(&runtime);
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&refreshed, &id);
    let events = start_send(&runtime, &id, "");
    until_delta(&events);
    runtime.delete_chat(&id).unwrap();
    runtime.wait_idle();
    assert!(asked_to_abort(&requests));
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    assert_quiet_stop(&events);
}

#[test]
fn closing_a_streaming_temporary_chat_that_lost_its_provider_aborts_its_backend_and_drops_it() {
    let (runtime, routes) = routed();
    let (requests, _) = koboldcpp_holding(&routes, &["Partial."]);
    let id = runtime.create_chat(true);
    runtime.update_chat_settings(&id, &settings_patch!(connection_provider: Patch::Set(koboldcpp::KEY))).unwrap();
    set_connection(&runtime, &id, json!({"context_size": 8192}));
    let events = start_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    runtime.update_chat_settings(&id, &settings_patch!(connection_provider: Patch::Clear)).unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.wait_idle();
    assert!(asked_to_abort(&requests), "the server that holds the reply");
    assert_quiet_stop(&events);
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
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
    let (runtime, _routes, id, requests, gate) = holding_chat(&["Partial."]);
    let events = start_send(&runtime, &id, "Hello there.");
    until_delta(&events);
    let mark = logs::mark();
    runtime.cancel_streaming(&id).unwrap();
    gate.open();
    runtime.stop();
    let received: Vec<StreamEvent> = events.try_iter().collect();
    assert!(matches!(outcome(&received), StreamEvent::Stopped { .. }), "{received:?}");
    let reports: Vec<String> = [logs::reports_since(mark, &id), logs::reports_since(mark, KOBOLDCPP)].concat();
    assert_eq!(reports, Vec::<String>::new());
    assert!(!paths(&requests).iter().any(|path| path == "/api/extra/abort"));
}

fn refused_send() -> (Runtime, String, http::Requests, usize, Vec<StreamEvent>) {
    let (runtime, routes) = routed();
    let error = fixture("openrouter/error.json");
    let requests = openrouter(&routes, move |_| Answer::Body(404, error.clone()));
    let mark = logs::mark();
    let id = keyed_openrouter_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    (runtime, id, requests, mark, events)
}

const REFUSED: &str = "No endpoints found matching your data policy.";

#[test]
fn a_refusal_fails_the_generation_with_the_providers_message_unretried() {
    let (runtime, id, requests, _, events) = refused_send();
    assert_eq!(failure(&events), REFUSED);
    assert_eq!(received(&requests).len(), 1, "unretried");
    assert_eq!(live_chat(&runtime, &id).item_count(), 1);
    assert_idle(&runtime, &id);
}

#[test]
fn a_refusal_is_logged_once_without_the_api_key() {
    let (_, id, _, mark, _) = refused_send();
    let reports = logs::reports_since(mark, REFUSED);
    assert_eq!(reports, [format!("ERROR ashyo::runtime::streaming Generation in chat {id} failed: {REFUSED}")]);
    assert!(logs::lines_since(mark).iter().all(|line| !line.contains(STUB_KEY)));
}

#[test]
fn a_send_fills_a_missing_context_size_and_records_its_budget() {
    let (runtime, routes) = routed();
    koboldcpp_tokens(&routes, &["OK."]);
    let id = koboldcpp_chat(&runtime, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    let size = live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, json!(13312));
    let message = tail_model_message(&runtime, &id);
    assert_eq!(read_record(&runtime, &id, message.id).unwrap()["budget"]["context_size"], 13312);
    assert!(itemize(&runtime, &id, message.id).prompt.unwrap().budget.is_some());
}

#[test]
fn a_send_without_a_window_fails_and_leaves_the_context_size_unset() {
    let (runtime, routes) = routed();
    routes.route(KOBOLDCPP, |path, _| match path {
        "/api/extra/true_max_context_length" => Answer::Body(200, "not json at all".to_owned()),
        _ => Answer::Body(404, String::new()),
    });
    let id = koboldcpp_chat(&runtime, Some("Be brief."));
    let events = send(&runtime, &id, "Hello there.");
    assert!(failure(&events).contains("context window"));
    let size = live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, Value::Null);
    assert_idle(&runtime, &id);
}

#[test]
fn a_send_without_a_base_url_fails_before_its_window_is_sought() {
    let runtime = staged();
    let id = open_chat(&runtime, openai_compatible::KEY, None, json!({"model": "m"}));
    assert_eq!(failure(&send(&runtime, &id, "Hello there.")), "Base URL is required.");
    assert_idle(&runtime, &id);
}

fn rejection(message: &str, status: u16) -> Answer {
    Answer::Body(status, json!({"error": {"message": message}}).to_string())
}

fn overflowing(routes: &Routes, then: &'static str) -> http::Requests {
    openrouter(routes, move |call| {
        if call == 1 {
            return rejection("Maximum context length exceeded.", 400);
        }
        let event = json!({"choices": [{"delta": {"content": then}}]});
        Answer::Events(vec![format!("data: {event}\n\n"), "data: [DONE]\n\n".to_owned()])
    })
}

fn recovered() -> (Runtime, Routes, String, http::Requests, Vec<StreamEvent>) {
    let (runtime, routes) = routed();
    let requests = overflowing(&routes, "Recovered.");
    let id = keyed_openrouter_chat(&runtime);
    let events = send(&runtime, &id, "Hello there.");
    (runtime, routes, id, requests, events)
}

#[test]
fn an_overflow_is_retried_once_and_the_reply_finishes() {
    let (runtime, _, id, requests, events) = recovered();
    assert!(matches!(outcome(&events), StreamEvent::Finished { .. }));
    assert_eq!(received(&requests).len(), 2);
    let message = tail_model_message(&runtime, &id);
    let model = message.reply.as_deref().unwrap();
    let read = (message.content.as_str(), model.provider.as_deref(), model.model.as_deref());
    assert_eq!(read, ("Recovered.", Some("OpenRouter"), Some("test/model-1")));
}

#[test]
fn an_overflow_retry_is_recorded_with_its_reply() {
    let (runtime, _, id, _, _) = recovered();
    let message = tail_model_message(&runtime, &id);
    let record = read_record(&runtime, &id, message.id).unwrap();
    assert_eq!(record["overflow_retry"], "Maximum context length exceeded.");
    let itemization = itemize(&runtime, &id, message.id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let overflow_retry = itemization.prompt.unwrap().snapshot.overflow_retry;
    assert_eq!(overflow_retry.as_deref(), Some("Maximum context length exceeded."));
}

#[test]
fn an_overflow_retry_keeps_the_settings_its_reply_started_with() {
    let (runtime, routes) = routed();
    let id = keyed_openrouter_chat(&runtime);
    let (changer, chat) = (runtime.clone(), id.clone());
    let requests = openrouter(&routes, move |call| {
        if call == 1 {
            let patch = settings_patch!(sampler_overrides: crate::json::map(json!({"temperature": 0.25})));
            changer.update_chat_settings(&chat, &patch).unwrap();
            return rejection("Maximum context length exceeded.", 400);
        }
        let event = json!({"choices": [{"delta": {"content": "Recovered."}}]});
        Answer::Events(vec![format!("data: {event}\n\n"), "data: [DONE]\n\n".to_owned()])
    });
    send(&runtime, &id, "Hello there.");
    let retried = received(&requests).pop().unwrap().body;
    assert!(!retried.contains("0.25"), "{retried}");
}

#[test]
fn a_swipes_overflow_retry_leaves_out_the_reply_it_swipes() {
    let (runtime, routes, id, _, _) = recovered();
    let requests = overflowing(&routes, "Again.");
    let swiped = tail_turn(&runtime, &id).id;
    run(&runtime, runtime.prepare_stream(&id, &Generate::Swipe(swiped), None).unwrap());
    let retried = received(&requests).pop().unwrap().body;
    assert!(!retried.contains("Recovered."), "{retried}");
    assert_eq!(*tail_model_message(&runtime, &id).content, "Again.");
}

#[test]
fn a_second_overflow_surfaces_and_leaves_the_chat_idle() {
    let (runtime, routes, id, _, _) = recovered();
    let requests = openrouter(&routes, |_| rejection("Still over the window.", 400));
    let events = send(&runtime, &id, "Hello there.");
    assert_eq!(failure(&events), "Still over the window.");
    assert_eq!(received(&requests).len(), 2);
    assert_idle(&runtime, &id);
}

enum End {
    Finish,
    Stop,
    Failure,
}

fn stream_to_the_end(end: &End, during: Option<fn(&Runtime, &Chat)>) {
    let (runtime, routes) = routed();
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
    let id = brief_koboldcpp_chat(&runtime);
    populate(&runtime, &id, populate_standard_transcript);
    let chat = scratch::saved(&runtime, &id);
    let stamp = || scratch::backing().stamp(Name::Chat(&chat));
    let before = stamp();
    let events = start_send(&runtime, &id, "Shine on.");
    until_delta(&events);
    if let Some(during) = during {
        during(&runtime, &live_chat(&runtime, &id));
    }
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(stamp() == before, "nothing written mid-stream");
    match end {
        End::Stop => runtime.stop_streaming(&id).unwrap(),
        End::Finish | End::Failure => gate.open(),
    }
    runtime.wait_idle();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let ended = scratch::backing().store(&chat).open().unwrap();
    assert_eq!(ended, contents(&live_chat(&runtime, &id)), "the end as it stands");
}

#[test]
fn nothing_is_written_while_a_reply_streams_and_all_of_it_once_it_is_stopped() {
    stream_to_the_end(&End::Stop, None);
}

#[test]
fn nothing_is_written_while_a_reply_streams_and_all_of_it_once_it_fails() {
    stream_to_the_end(&End::Failure, None);
}

#[test]
fn the_changes_made_while_a_reply_streams_are_written_with_it_once_it_ends() {
    stream_to_the_end(
        &End::Finish,
        Some(|runtime, chat| {
            let (first, last) = (&chat.turns[0], &chat.turns[3]);
            runtime.set_turns_hidden(&chat.id, std::slice::from_ref(&last.id), true).unwrap();
            runtime.label_turn(&chat.id, &Spot::owned(last.id), "last").unwrap();
            runtime.label_turn(&chat.id, &Spot::owned(first.id), "first").unwrap();
            runtime.edit_message(&chat.id, first.id, first.alternates[0].id, "Hello again.").unwrap();
        }),
    );
}
