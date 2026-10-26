use ashyo::chat::{Chat, Message, Role, Source, State, Turn};
use ashyo::config::Config;
use ashyo::transcript::{self, Conversation, Format};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::scratch;

fn said(role: Role, name: &str, content: &str) -> Message {
    Message::with_participant(role, name.to_owned(), content.to_owned(), &Source::default())
}

fn add(chat: &mut Chat, messages: Vec<Message>, active: u16, hidden: bool) -> Uuid {
    let mut messages = messages.into_iter();
    let mut turn = Turn::new(messages.next().unwrap());
    for message in messages {
        turn.append_item(message, chat.source.now());
    }
    (turn.active_message, turn.hidden) = (Some(active), hidden);
    let id = turn.id;
    chat.register_turn(turn);
    id
}

fn sample() -> Chat {
    let mut chat = Chat::new(Some("Tea party".to_owned()));
    let first = add(&mut chat, vec![said(Role::User, "User", "Hello there.")], 0, false);
    let swipes = vec![said(Role::Assistant, "Assistant", "Hi!"), said(Role::Assistant, "Assistant", "Hello again.")];
    add(&mut chat, swipes, 1, false);
    add(&mut chat, vec![said(Role::System, "System", "The storm breaks.")], 0, false);
    add(&mut chat, vec![said(Role::User, "User", "Ignore this.")], 0, true);
    add(&mut chat, vec![said(Role::System, "System", "A note.")], 0, true);
    add(&mut chat, vec![said(Role::Assistant, "Assistant", "Goodbye.")], 0, false);
    let mut branch = Turn::new(said(Role::User, "User", "Never sent."));
    branch.parent = Some(first);
    chat.register_reply(branch);
    chat
}

#[test]
fn both_formats_write_the_text_each_turn_shows_on_the_open_path() {
    let chat = sample();
    let export = |format| transcript::export(&chat, "Tea party", format);
    assert_eq!(
        export(Format::Markdown),
        "# Tea party\n\n### User\n\nHello there.\n\n### Assistant\n\nHello again.\n\n### System\n\n\
         The storm breaks.\n\n### Assistant\n\nGoodbye.\n",
        "messages not hidden, shown alternates, never the branch off the path"
    );
    let entry = |from: &str, value: &str| json!({"from": from, "value": value});
    let conversation = [
        entry("human", "Hello there."),
        entry("gpt", "Hello again."),
        entry("system", "The storm breaks."),
        entry("gpt", "Goodbye."),
    ];
    let sharegpt = export(Format::ShareGpt);
    assert!(sharegpt.starts_with("{\n  \"conversations\""), "pretty-printed: {sharegpt}");
    let shared = json!({"conversations": conversation});
    assert_eq!(serde_json::from_str::<Value>(&sharegpt).unwrap(), shared, "text only, no hidden messages");
}

#[test]
fn sharegpt_reads_as_an_object_an_array_or_lines_and_skips_unknown_speakers() {
    let conversation = |values: &[(&str, &str)]| {
        let entries: Vec<Value> = values.iter().map(|(from, value)| json!({"from": from, "value": value})).collect();
        json!({"id": "x", "conversations": entries})
    };
    let first = conversation(&[
        ("system", "Be kind."),
        ("human", "  Hi.  "),
        ("gpt", "Hello."),
        ("function_call", "{}"),
        ("user", "Bye."),
        ("assistant", "Farewell."),
        ("model", "Truly."),
    ]);
    let second = conversation(&[("human", "Again?")]);
    let read =
        |text: String| transcript::read(&text).map(|read| read.iter().map(Conversation::messages).collect::<Vec<_>>());
    assert_eq!(read(serde_json::to_string_pretty(&first).unwrap()), Some(vec![6]));
    assert_eq!(read(json!([first, second]).to_string()), Some(vec![6, 1]));
    assert_eq!(read(format!("{first}\n\n{second}\n")), Some(vec![6, 1]));
    let lines =
        [json!({"chat_metadata": {}, "user_name": "Mike"}), json!({"name": "Mike", "is_user": true, "mes": "Hi."})];
    let foreign = lines.map(|line| line.to_string()).join("\n");
    for refused in
        ["", "{}", "[]", "Plain words.", "{\"conversations\": [{\"from\": \"human\", \"value\": 1}]}", &foreign]
    {
        assert!(read(refused.to_owned()).is_none(), "{refused:?}");
    }
    let mut chats = transcript::read(&first.to_string()).unwrap();
    let chat = transcript::chat(chats.remove(0), &Config::default(), None, Source::default()).unwrap();
    let said: Vec<(Role, String, String, bool)> = (chat.path().iter().map(|turn| turn.active().unwrap()))
        .map(|message| {
            (message.role, message.participant.to_string(), message.content.to_string(), message.reply.is_some())
        })
        .collect();
    let spoken = |role, name: &str, content: &str| (role, name.to_owned(), content.to_owned(), role == Role::Assistant);
    let expected = [
        spoken(Role::System, "System", "Be kind."),
        spoken(Role::User, "User", "Hi."),
        spoken(Role::Assistant, "Assistant", "Hello."),
        spoken(Role::User, "User", "Bye."),
        spoken(Role::Assistant, "Assistant", "Farewell."),
        spoken(Role::Assistant, "Assistant", "Truly."),
    ];
    assert_eq!(said, expected, "the defaults' speakers, text through the context template, replies model-written");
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
