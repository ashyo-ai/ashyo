use crate::chat::{Message, hash, hex};

pub fn hash_context_content(content: &str) -> String {
    hex(&hash(content))
}

pub fn stamped_content_tokens(message: &Message) -> Option<u32> {
    let (Some(count), Some(hash)) = (message.content_tokens, message.content_hash) else {
        return None;
    };
    message.content.matches(&hash).then_some(count)
}
