use std::sync::Arc;

use ashyo::chat::{Chat, Message, Role, SWIPE_LIMIT, Source, State, Timestamp, Turn};
use ashyo::config::{Config, Kind};
use ashyo::transcript::{self, Conversation, Format, Include, Part};
use serde_json::{Value, json};
use strum::VariantArray;
use uuid::Uuid;

use crate::bundle::ts;
use crate::scratch;

fn at(second: &str) -> Timestamp {
    ts(&format!("2026-10-12T09:00:{second}Z"))
}

fn iso(second: &str) -> String {
    at(second).to_string()
}

fn said(role: Role, name: &str, content: &str, second: &str) -> Message {
    Message {
        time_created: at(second),
        ..Message::with_participant(role, name.to_owned(), content.to_owned(), &Source::default())
    }
}

fn replied(chat: &Chat, content: &str, reasoning: &str, second: &str, reply: Option<&str>) -> Message {
    let mut message = Message::model(chat, &Config::default());
    (message.content, message.time_created) = (Arc::new(content.into()), at(second));
    let model = message.reply_mut();
    model.reasoning = Arc::new(reasoning.into());
    (model.provider, model.model) = (Some("openrouter".into()), Some("m-1".into()));
    model.timing.reply_received_time = reply.map(at);
    if reply.is_some() {
        (model.completion_tokens, model.reasoning_tokens) = (10, 5);
        (model.timing.content_duration, model.timing.reasoning_duration) = (1.0, 0.25);
        model.finish_reason = Some("stop".to_owned());
    }
    message
}

fn add(chat: &mut Chat, messages: Vec<Message>, active: u16, enabled: bool) -> Uuid {
    let mut messages = messages.into_iter();
    let mut turn = Turn::new(messages.next().unwrap());
    for message in messages {
        turn.append_item(message, chat.source.now());
    }
    (turn.active_message, turn.enabled) = (Some(active), enabled);
    let id = turn.id;
    chat.register_turn(turn);
    id
}

fn sample() -> Chat {
    let mut chat = Chat::new(Some("Tea party".to_owned()));
    let first = add(&mut chat, vec![said(Role::User, "User", "Hello there.", "00.000000")], 0, true);
    let swipes = vec![
        replied(&chat, "Hi!", "They greet me.", "01.000000", Some("01.500000")),
        replied(&chat, "Hello again.", "They are back.", "02.000000", Some("03.250000")),
    ];
    add(&mut chat, swipes, 1, true);
    add(&mut chat, vec![said(Role::System, "System", "The storm breaks.", "04.000000")], 0, true);
    add(&mut chat, vec![said(Role::User, "User", "Ignore this.", "05.000000")], 0, false);
    add(&mut chat, vec![said(Role::System, "System", "A note.", "06.000000")], 0, false);
    let goodbye = replied(&chat, "Goodbye.", "", "07.000000", None);
    add(&mut chat, vec![goodbye], 0, true);
    let mut branch = Turn::new(said(Role::User, "User", "Never sent.", "08.000000"));
    branch.parent = Some(first);
    chat.register_reply(branch);
    chat
}

fn including(parts: &[Part]) -> Include {
    let mut include = Include::default();
    for &part in parts {
        include.set(part, true);
    }
    include
}

fn lines(text: &str) -> Vec<Value> {
    text.split('\n').map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[test]
fn every_format_writes_the_open_path_with_only_the_parts_it_carries() {
    let chat = sample();
    let all = including(Part::VARIANTS);
    let export = |format, include| transcript::export(&chat, "Tea party", format, include);
    assert_eq!(
        export(Format::PlainText, all),
        "User: Hello there.\n\nAssistant: Hello again.\n\nSystem: The storm breaks.\n\nAssistant: Goodbye.\n\n",
        "enabled messages, shown alternates, never the branch off the path"
    );
    assert_eq!(
        export(Format::Markdown, all),
        "# Tea party\n\n### User\n\nHello there.\n\n### Assistant\n\nHello again.\n\n### System\n\n\
         The storm breaks.\n\n### Assistant\n\nGoodbye.\n"
    );
    let entry = |from: &str, value: &str| json!({"from": from, "value": value});
    let mut conversation =
        vec![entry("human", "Hello there."), entry("gpt", "Hello again."), entry("system", "The storm breaks.")];
    let shared = |conversation: &[Value]| json!({"conversations": conversation});
    let plain: Vec<Value> = conversation.iter().cloned().chain([entry("gpt", "Goodbye.")]).collect();
    let sharegpt = export(Format::ShareGpt, including(&[Part::Reasoning, Part::Metadata, Part::Swipes]));
    assert!(sharegpt.starts_with("{\n  \"conversations\""), "pretty-printed: {sharegpt}");
    assert_eq!(serde_json::from_str::<Value>(&sharegpt).unwrap(), shared(&plain), "text only");
    conversation.extend([entry("human", "Ignore this."), entry("system", "A note."), entry("gpt", "Goodbye.")]);
    let sharegpt = export(Format::ShareGpt, all);
    assert_eq!(serde_json::from_str::<Value>(&sharegpt).unwrap(), shared(&conversation), "disabled as plain entries");

    let header = json!({"chat_metadata": {}, "user_name": "unused", "character_name": "unused"});
    let line = |name: &str, user: bool, enabled: bool, mes: &str, extra: Value| {
        let mut line = json!({"name": name, "is_user": user, "is_system": !enabled, "mes": mes});
        line["extra"] = extra;
        line
    };
    assert_eq!(
        lines(&export(Format::SillyTavern, Include::default())),
        [
            header.clone(),
            line("User", true, true, "Hello there.", json!({})),
            line("Assistant", false, true, "Hello again.", json!({})),
            line("System", false, true, "The storm breaks.", json!({"type": "narrator"})),
            line("Assistant", false, true, "Goodbye.", json!({})),
        ]
    );
    let served = |reasoning: &str| json!({"api": "openrouter", "model": "m-1", "reasoning": reasoning});
    let extra = |reasoning: &str| {
        let mut extra = served(reasoning);
        (extra["token_count"], extra["reasoning_duration"]) = (json!(15), json!(250));
        extra
    };
    let mut greeted = extra("They greet me.");
    greeted["time_to_first_token"] = json!(500);
    let mut back = extra("They are back.");
    back["time_to_first_token"] = json!(1250);
    let dated = |mut line: Value, second: &str| {
        line["send_date"] = json!(iso(second));
        line
    };
    let mut swiped = dated(line("Assistant", false, true, "Hello again.", back.clone()), "02.000000");
    swiped["swipe_id"] = json!(1);
    swiped["swipes"] = json!(["Hi!", "Hello again."]);
    swiped["swipe_info"] = json!([
        {"send_date": iso("01.000000"), "gen_started": iso("01.000000"), "gen_finished": iso("02.750000"),
         "extra": greeted},
        {"send_date": iso("02.000000"), "gen_started": iso("02.000000"), "gen_finished": iso("04.500000"),
         "extra": back},
    ]);
    (swiped["gen_started"], swiped["gen_finished"]) = (json!(iso("02.000000")), json!(iso("04.500000")));
    let mut goodbye = dated(line("Assistant", false, true, "Goodbye.", served("")), "07.000000");
    goodbye["gen_started"] = json!(iso("07.000000"));
    let written = export(Format::SillyTavern, all);
    assert_eq!(
        lines(&written),
        [
            header,
            dated(line("User", true, true, "Hello there.", json!({})), "00.000000"),
            swiped,
            dated(line("System", false, true, "The storm breaks.", json!({"type": "narrator"})), "04.000000"),
            dated(line("User", true, false, "Ignore this.", json!({})), "05.000000"),
            dated(line("System", false, false, "A note.", json!({"type": "comment"})), "06.000000"),
            goodbye,
        ]
    );
    let diagnosed = &lines(&export(Format::SillyTavern, including(&[Part::Diagnostics])))[2];
    let delays = json!({"token_count": 15, "reasoning_duration": 250, "time_to_first_token": 1250});
    assert_eq!((&diagnosed["extra"], diagnosed.get("gen_started")), (&delays, None), "diagnostics alone");
    assert!(written.starts_with("{\"chat_metadata\":{},\"user_name\":\"unused\",\"character_name\":\"unused\"}\n"));
    assert!(!written.ends_with('\n'), "lines joined as SillyTavern joins them");
}

#[test]
fn a_sillytavern_export_imports_back_to_the_chat_it_was_written_from() {
    let chat = sample();
    let kept = including(&[Part::DisabledMessages, Part::Reasoning, Part::Metadata, Part::Swipes]);
    let written = transcript::export(&chat, "", Format::SillyTavern, kept);
    let mut read = transcript::read(&written, Timestamp::now()).unwrap();
    assert_eq!(read.len(), 1);
    let imported =
        transcript::chat(read.remove(0), &Config::default(), Some("Back".to_owned()), Source::default()).unwrap();
    let unfinished = |text: &str| {
        let mut lines = lines(text);
        for line in lines.iter_mut().filter_map(Value::as_object_mut) {
            line.shift_remove("gen_finished");
            for info in line.get_mut("swipe_info").and_then(Value::as_array_mut).into_iter().flatten() {
                info.as_object_mut().unwrap().shift_remove("gen_finished");
            }
        }
        lines
    };
    assert_eq!(
        unfinished(&transcript::export(&imported, "", Format::SillyTavern, kept)),
        unfinished(&written),
        "all but gen_finished, which is not read, so the durations it carries stay behind"
    );
    assert_eq!((imported.path().len(), imported.turns.len()), (6, 6), "one turn per message, chained in order");
}

#[test]
fn an_entry_with_more_swipes_than_a_turn_holds_is_not_a_transcript() {
    let header = json!({"user_name": "Mike", "character_name": "Nyx"});
    let file = |swipes: usize| format!("{header}\n{}\n", json!({"mes": "Hi.", "swipes": vec!["Hi."; swipes]}));
    assert_eq!(transcript::read(&file(SWIPE_LIMIT), Timestamp::now()).map(|read| read.len()), Some(1));
    assert!(transcript::read(&file(SWIPE_LIMIT + 1), Timestamp::now()).is_none());
}

#[test]
fn a_foreign_sillytavern_file_keeps_what_ashyo_has_and_drops_the_rest() {
    let file = [
        json!({
            "user_name": "Mike", "character_name": "Nyx", "create_date": "2023-06-01@14h20m00s",
            "chat_metadata": {"note_prompt": "x"}
        }),
        json!({
            "name": "Mike", "is_user": true, "send_date": "June 1, 2023 2:20pm", "mes": "  Hi.  ",
            "force_avatar": "a.png", "extra": {"token_count": 3}
        }),
        json!({
            "is_user": false, "send_date": "June 1, 2023 2:20pm", "gen_started": "2026-10-12T09:00:00.123Z",
            "mes": "Welcome.", "swipe_id": 7, "swipes": ["Welcome.", "Hello."],
            "swipe_info": [
                {},
                {"send_date": "2026-10-12T09:00:05Z", "gen_started": "soon", "extra": {"time_to_first_token": 2000}}
            ]
        }),
        json!({"name": "Narrator", "is_user": false, "mes": "Rain.", "extra": {"type": "narrator"}}),
        json!({"name": "Note", "is_user": false, "is_system": true, "mes": "Remember.", "extra": {"type": "comment"}}),
        json!({
            "name": "Nyx", "is_user": false, "is_system": true, "mes": "Hidden.", "send_date": "2026-10-12T09:00:01Z",
            "gen_started": "2026-10-12T09:00:02Z", "gen_finished": "2026-10-12T09:00:09Z",
            "extra": {"api": "kobold", "model": "m", "reasoning": "Hmm.", "time_to_first_token": 1500}
        }),
    ];
    let text = file.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
    let before = Timestamp::now();
    let conversation = transcript::read(&text, Timestamp::now()).unwrap().remove(0);
    let after = Timestamp::now();
    let mut config = Config::default();
    config.update_item(Kind::Character, "Assistant", &crate::json::map(json!({"display_name": "Aria"}))).unwrap();
    let chat = transcript::chat(conversation, &config, None, Source::default()).unwrap();
    let path = chat.path();
    let shown = |index: usize| path[index].active().unwrap();
    let summary: Vec<(Role, &str, &str, bool)> = (0..path.len())
        .map(|index| {
            (shown(index).role, &*shown(index).participant, shown(index).content.as_str(), path[index].enabled)
        })
        .collect();
    assert_eq!(
        summary,
        [
            (Role::User, "Mike", "Hi.", true),
            (Role::Assistant, "Aria", "Welcome.", true),
            (Role::System, "Narrator", "Rain.", true),
            (Role::System, "Note", "Remember.", false),
            (Role::Assistant, "Nyx", "Hidden.", false),
        ],
        "names kept or the defaults' speakers, text through the context template, comments and hidden disabled"
    );
    let first = shown(0);
    assert!(first.reply.is_none(), "a user message is human-written");
    let old = first.time_created;
    assert!(before <= old && old <= after, "an unreadable send_date with nothing to fall back to is the import time");
    let greeting = path[1];
    assert_eq!((greeting.item_count(), greeting.active_message), (2, Some(0)), "out-of-range swipe_id shows the first");
    let welcome = shown(1);
    let Some(model) = &welcome.reply else { panic!("an assistant message is model-written") };
    let replied = (welcome.time_created, model.timing.reply_received_time);
    let why = "an unreadable send_date takes gen_started, and no time_to_first_token gives no reply time";
    assert_eq!(replied, (ts("2026-10-12T09:00:00.123000Z"), None), "{why}");
    let hello = &greeting.alternates[1];
    let Some(model) = &hello.reply else { panic!("model-written") };
    let replied = (hello.time_created, model.timing.reply_received_time);
    assert_eq!(replied, (at("05.000000"), Some(at("07.000000"))), "an unreadable gen_started takes send_date");
    let hidden = shown(4);
    let Some(model) = &hidden.reply else { panic!("model-written") };
    let fields = (model.provider.as_deref(), model.model.as_deref(), model.reasoning.as_str(), model.completion_tokens);
    assert_eq!(fields, (Some("kobold"), Some("m"), "Hmm.", 0));
    let replied = (hidden.time_created, model.timing.reply_received_time);
    assert_eq!(replied, (at("02.000000"), Some(at("03.500000"))), "gen_started before send_date, never gen_finished");
}

#[test]
fn sharegpt_reads_as_an_object_an_array_or_lines_and_skips_unknown_speakers() {
    let conversation = |values: &[(&str, &str)]| {
        let entries: Vec<Value> = values.iter().map(|(from, value)| json!({"from": from, "value": value})).collect();
        json!({"id": "x", "conversations": entries})
    };
    let first = conversation(&[
        ("system", "Be kind."),
        ("human", "Hi."),
        ("gpt", "Hello."),
        ("function_call", "{}"),
        ("user", "Bye."),
        ("assistant", "Farewell."),
        ("model", "Truly."),
    ]);
    let second = conversation(&[("human", "Again?")]);
    let read = |text: String| {
        transcript::read(&text, Timestamp::now())
            .map(|read| read.iter().map(Conversation::messages).collect::<Vec<_>>())
    };
    assert_eq!(read(serde_json::to_string_pretty(&first).unwrap()), Some(vec![6]));
    assert_eq!(read(json!([first, second]).to_string()), Some(vec![6, 1]));
    assert_eq!(read(format!("{first}\n\n{second}\n")), Some(vec![6, 1]));
    for refused in ["", "{}", "[]", "Plain words.", "{\"conversations\": [{\"from\": \"human\", \"value\": 1}]}"] {
        assert!(read(refused.to_owned()).is_none(), "{refused:?}");
    }
    let mut chats = transcript::read(&first.to_string(), Timestamp::now()).unwrap();
    let chat = transcript::chat(chats.remove(0), &Config::default(), None, Source::default()).unwrap();
    let said: Vec<(Role, String, bool)> = (chat.path().iter().map(|turn| turn.active().unwrap()))
        .map(|message| (message.role, message.participant.to_string(), message.reply.is_some()))
        .collect();
    let system = (Role::System, "System".to_owned(), false);
    let user = (Role::User, "User".to_owned(), false);
    let assistant = (Role::Assistant, "Assistant".to_owned(), true);
    assert_eq!(said, [system, user.clone(), assistant.clone(), user, assistant.clone(), assistant]);
}

#[test]
fn the_runtime_imports_each_conversation_as_a_saved_chat_with_the_defaults() {
    let config = json!({
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her.", "greetings": ["Hi."]}],
        "defaults": {"persona": {"preset": "Ada"}, "character": {"preset": "Aria"}}
    });
    let (_, runtime) = scratch::seeded("transcript-runtime", &config);
    let two = json!([
        {"conversations": [{"from": "human", "value": "Hi."}, {"from": "gpt", "value": "Hello."}]},
        {"conversations": [{"from": "human", "value": "Again."}]}
    ]);
    let imported = runtime.import_transcript("tea  time", two.to_string().as_bytes()).unwrap();
    assert_eq!(imported.messages, 3);
    let names: Vec<Option<String>> =
        imported.chats.iter().map(|id| scratch::listed(&runtime, id).unwrap().meta.name).collect();
    assert_eq!(names, [Some("tea time 1".to_owned()), Some("tea time 2".to_owned())], "numbered in file order");
    let mut saving = imported.chats.clone();
    saving.sort();
    assert_eq!(runtime.saving(), saving, "listed from memory until written");
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(runtime.saving().is_empty());
    let chat = runtime.open_chat(&imported.chats[0]).unwrap();
    let spoken: Vec<(&str, &str)> =
        chat.path().iter().map(|turn| turn.active().unwrap()).map(|m| (&*m.participant, m.content.as_str())).collect();
    assert_eq!(spoken, [("Ada", "Hi."), ("Aria", "Hello.")], "the chat defaults' speakers and no greeting");
    assert_eq!(State { leaf: None, ..chat.state.clone() }, runtime.config().defaults, "the chat defaults");
    let error = runtime.import_transcript("x", &[0xff, 0xfe]).unwrap_err();
    assert!(error.is_refusal() && error.to_string() == "Not a transcript Ashyo can read.", "not UTF-8: {error}");
}
