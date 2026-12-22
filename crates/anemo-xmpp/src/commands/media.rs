//! Loading attachments, pictures and what links point at.

use anemo_core::{ConversationId, MediaCommand, MediaEvent, Protocol};
use anyhow::Result;

use crate::{Session, preview};

impl Session {
    pub(super) async fn media_command(&mut self, command: MediaCommand) -> Result<()> {
        match command {
            MediaCommand::FetchMedia {
                conversation,
                message_id,
                thumbnail,
            } => self.fetch_media(conversation, message_id, thumbnail)?,
            MediaCommand::SaveMedia {
                conversation,
                message_id,
                path,
            } => self.save_media(conversation, message_id, path),
            MediaCommand::FetchAvatar(key) => self.fetch_avatar(key).await?,
            MediaCommand::FetchLinkPreview {
                conversation,
                url,
                asked,
            } => self.fetch_link_preview(conversation, url, asked).await?,
            command @ (MediaCommand::ListImagePacks(_) | MediaCommand::FetchImage(_)) => {
                anemo_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }

    async fn fetch_link_preview(
        &mut self,
        conversation: ConversationId,
        url: String,
        asked: bool,
    ) -> Result<()> {
        // This device loads the page, which tells the site the
        // user's address: only when the user asks.
        if !asked {
            self.ctx.events.send(MediaEvent::LinkPreview {
                conversation,
                url,
                result: anemo_core::LinkPreviewResult::AskFirst,
            });
            return Ok(());
        }
        let http = self.http.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let result = preview::fetch(&http, &url).await;
            events.send(MediaEvent::LinkPreview {
                conversation,
                url,
                result,
            });
        });
        Ok(())
    }
}
