// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Loading attachments, pictures and what links point at.

use anyhow::Result;
use caelum_core::{ConversationId, MediaCommand, MediaEvent};
use tokio_xmpp::jid::BareJid;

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
                early,
            } => self.save_media(conversation, message_id, path, early),
            MediaCommand::FetchAvatar(key) => self.fetch_avatar(key).await?,
            MediaCommand::FetchLinkPreview {
                conversation,
                url,
                asked,
            } => self.fetch_link_preview(conversation, url, asked).await?,
            MediaCommand::FetchImage(key) => self.fetch_sticker(key),
            MediaCommand::ListImagePacks(conversation) => self.list_stickers(conversation).await?,
            MediaCommand::CreatePack { name, pictures, .. } => {
                self.create_pack(name, pictures).await?
            }
            MediaCommand::ChangePack { pack, change, .. } => self.change_pack(pack, change).await?,
            MediaCommand::AddStickerPack {
                conversation,
                message_id,
            } => {
                self.add_sticker_pack(BareJid::new(&conversation.0)?, &message_id)
                    .await?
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
                result: caelum_core::LinkPreviewResult::AskFirst,
            });
            return Ok(());
        }
        let http = self.http.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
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
