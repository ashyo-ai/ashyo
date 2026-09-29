
#![allow(dead_code)]

use ashyo::chat::{Chat, HumanMessage, Message, ModelMessage, Turn};

pub const SYSTEM_PROMPT: &str =
    "You are a concise, imaginative storyteller.\nKeep replies under three sentences.";

/// A model message of `chat` holding `content`.
pub fn model_message(chat: &Chat, content: &str) -> ModelMessage {
    let mut message = ModelMessage::new(chat);
    message.content = content.to_owned();
    message
}

/// Add a turn of the one message `message` makes for the chat; the message's id.
pub fn add_turn(chat: &mut Chat, message: impl FnOnce(&Chat) -> Message) -> String {
    let message = message(chat);
    let id = message.id().to_owned();
    chat.register_turn(Turn::new(message));
    id
}

/// Add a turn of one user message holding `content`; the message's id.
pub fn add_user_turn(chat: &mut Chat, content: &str) -> String {
    add_turn(chat, |chat| {
        Message::Human(HumanMessage::new(chat, content.to_owned()))
    })
}

/// Add a turn of one model message holding `content`; the message's id.
pub fn add_model_turn(chat: &mut Chat, content: &str) -> String {
    add_turn(chat, |chat| Message::Model(model_message(chat, content)))
}

/// The id of the chat's last turn.
pub fn tail_turn_id(chat: &Chat) -> String {
    chat.turns.last().unwrap().id.clone()
}

pub fn populate_standard_transcript(chat: &mut Chat) {
    add_user_turn(chat, "Hello there. How are you today?");
    add_model_turn(chat, "I'm doing well, thank you! How can I help?  \n");
    add_user_turn(
        chat,
        "Tell me a story about a naïve café — with an émoji 😀.",
    );
    add_model_turn(
        chat,
        "Once upon a time, a café opened at dawn.\nIts first customer was the sunrise itself.",
    );
}

pub fn populate_greeting_first_transcript(chat: &mut Chat) {
    add_model_turn(chat, "Welcome, traveler. The fire is warm.");
    add_user_turn(chat, "Thank you. May I sit?");
    add_model_turn(chat, "Of course. Rest your feet.");
}

pub fn populate_past_participant_transcript(chat: &mut Chat) {
    add_turn(chat, |chat| {
        let mut message = HumanMessage::new(chat, "The road forks ahead.".to_owned());
        message.participant = "Wanderer".to_owned();
        Message::Human(message)
    });
    add_turn(chat, |chat| {
        let mut message = model_message(chat, "Take the left path, past the old mill.");
        message.participant = "Nyx".to_owned();
        Message::Model(message)
    });
    add_user_turn(chat, "And after the mill?");
    add_model_turn(chat, "A stone bridge, then the village.");
}

/// `pairs` numbered questions and answers about the road, then a last question.
pub fn populate_long_transcript(chat: &mut Chat, pairs: usize) {
    for index in 1..=pairs {
        let question = format!("Question {index} about the road past the old mill.");
        add_user_turn(chat, &question);
        let answer = format!("Answer {index}: it climbs toward the quiet village.");
        add_model_turn(chat, &answer);
    }
    add_user_turn(chat, "And what lies beyond the village?");
}
