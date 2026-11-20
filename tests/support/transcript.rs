#![allow(dead_code)]

use std::sync::Arc;

use ashyo::chat::{Chat, Message, Role, SYSTEM_NAME, Source, Turn};
use ashyo::config::Config;
use uuid::Uuid;

pub const SYSTEM_PROMPT: &str = "You are a concise, imaginative storyteller.\nKeep replies under three sentences.";

fn reply(chat: &Chat, config: &Config, content: &str) -> Message {
    let mut message = Message::model(chat, config);
    message.content = Arc::new(content.into());
    message
}

pub fn model_message(chat: &Chat, content: &str) -> Message {
    reply(chat, &Config::default(), content)
}

pub fn turn(message: Message) -> Turn {
    Turn::with_source(message, &Source::default())
}

pub fn add_turn(chat: &mut Chat, message: impl FnOnce(&Chat) -> Message) -> Uuid {
    let message = message(chat);
    let id = message.id;
    chat.register_turn(turn(message));
    id
}

fn add_user_turn_with(chat: &mut Chat, config: &Config, content: &str) -> Uuid {
    add_turn(chat, |chat| Message::human(chat, config, content.to_owned()))
}

fn add_model_turn_with(chat: &mut Chat, config: &Config, content: &str) -> Uuid {
    add_turn(chat, |chat| reply(chat, config, content))
}

pub fn add_user_turn(chat: &mut Chat, content: &str) -> Uuid {
    add_user_turn_with(chat, &Config::default(), content)
}

pub fn add_model_turn(chat: &mut Chat, content: &str) -> Uuid {
    add_model_turn_with(chat, &Config::default(), content)
}

pub fn add_system_turn(chat: &mut Chat, content: &str) -> Uuid {
    add_turn(chat, |_| Message::with_participant(Role::System, SYSTEM_NAME, content.to_owned(), &Source::default()))
}

pub fn tail_turn_id(chat: &Chat) -> Uuid {
    chat.turns.last().unwrap().id
}

pub fn populate_standard_transcript(chat: &mut Chat) {
    add_user_turn(chat, "Hello there. How are you today?");
    add_model_turn(chat, "I'm doing well, thank you! How can I help?  \n");
    add_user_turn(chat, "Tell me a story about a naïve café — with an émoji 😀.");
    add_model_turn(chat, "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself.");
}

pub fn populate_greeting_first_transcript(chat: &mut Chat) {
    add_model_turn(chat, "Welcome, traveler. The fire is warm.");
    add_user_turn(chat, "Thank you. May I sit?");
    add_model_turn(chat, "Of course. Rest your feet.");
}

pub fn populate_past_participant_transcript(chat: &mut Chat) {
    add_turn(chat, |chat| {
        let mut message = Message::human(chat, &Config::default(), "The road forks ahead.".to_owned());
        message.participant = "Wanderer".into();
        message
    });
    add_turn(chat, |chat| {
        let mut message = model_message(chat, "Take the left path, past the old mill.");
        message.participant = "Nyx".into();
        message
    });
    add_user_turn(chat, "And after the mill?");
    add_model_turn(chat, "A stone bridge, then the village.");
}

pub fn populate_long_transcript(chat: &mut Chat, pairs: usize) {
    let config = Config::default();
    for index in 1..=pairs {
        let question = format!("Question {index} about the road past the old mill.");
        add_user_turn_with(chat, &config, &question);
        let answer = format!("Answer {index}: it climbs toward the quiet village.");
        add_model_turn_with(chat, &config, &answer);
    }
    add_user_turn_with(chat, &config, "And what lies beyond the village?");
}
