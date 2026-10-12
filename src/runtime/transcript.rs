use std::path::Path;
use std::thread;

use log::info;

use crate::chat::{self, Bundle, Chat, collapse_extra_whitespace};
use crate::files::write_atomic_unique;
use crate::transcript::{self, Format, Include};

use super::{Error, Result, Runtime, SWEEP_POLL, catalog};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub chats: Vec<String>,
    pub messages: usize,
}

impl Runtime {
    pub fn export_transcript(
        &self,
        id: &str,
        title: &str,
        format: Format,
        include: Include,
        path: &Path,
    ) -> Result<()> {
        let chat = self.chat_to_export(id)?;
        write_atomic_unique(path, &transcript::export(&chat, title, format, include))?;
        info!("Exported chat {id} as {} to {}", format.label(), path.display());
        Ok(())
    }

    fn chat_to_export(&self, id: &str) -> Result<Chat> {
        if let Some(chat) = self.lock().open_chat(id) {
            return Ok(chat.clone());
        }
        while self.lock().closing(id) {
            thread::sleep(SWEEP_POLL);
        }
        match Bundle::read(&self.paths.chats_dir.join(id)) {
            Err(chat::Error::NotAChat { .. }) => Err(Error::ChatNotFound),
            bundle => Ok(Chat::from_bundle(bundle?)),
        }
    }

    pub fn import_transcript(&self, name: &str, body: &[u8]) -> Result<Imported> {
        let text = std::str::from_utf8(body).map_err(|_| Error::NotATranscript)?;
        let conversations = transcript::read(text).ok_or(Error::NotATranscript)?;
        let config = self.config();
        let numbered = conversations.len() > 1;
        let mut imported = Imported { chats: Vec::new(), messages: 0 };
        for (number, conversation) in conversations.into_iter().enumerate() {
            let named = if numbered { format!("{name} {}", number + 1) } else { name.to_owned() };
            let named = Some(collapse_extra_whitespace(&named)).filter(|named| !named.is_empty());
            imported.messages += conversation.messages();
            let mut chat = transcript::chat(conversation, &config, named)?;
            catalog::save_chat(&self.paths.chats_dir, &mut self.lock().catalog, &mut chat)?;
            info!("Imported chat {} from a transcript", chat.id);
            imported.chats.push(chat.id);
        }
        Ok(imported)
    }
}
