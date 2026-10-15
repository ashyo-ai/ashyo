use crate::chat::{Message, hash, hex};

pub fn hash_context_content(content: &str) -> String {
    hex(&hash(content))
}

pub fn stamped_content_tokens(message: &Message) -> Option<u64> {
    let (Some(count), Some(hash)) = message.content_tokens() else {
        return None;
    };
    (hash == hash_context_content(message.content())).then_some(count)
}
