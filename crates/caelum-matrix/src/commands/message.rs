// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Sending messages, and acting on ones there are.

use std::time::Duration;

use anyhow::{Result, anyhow};
use caelum_core::{AttachmentKind, ConversationId, LocalFile, Member, MessageCommand};
use matrix_sdk::attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo};
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::ruma::events::room::message::{
    MessageType, RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::{OwnedEventId, UInt};
use matrix_sdk_ui::timeline::{AttachmentConfig, Timeline};

use crate::error::SdkResult as _;
use crate::{Session, find_event, mention, packs, poll, send_attachment, uploads};

impl Session {
    pub(super) async fn message_command(&mut self, command: MessageCommand) -> Result<()> {
        match command {
            MessageCommand::SendText {
                conversation,
                body,
                reply_to,
                mentions,
                thread,
            } => {
                self.send_text(conversation, body, reply_to, mentions, thread)
                    .await?
            }
            MessageCommand::ToggleReaction {
                conversation,
                message_id,
                key,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                timeline
                    .toggle_reaction(&event.identifier(), &key)
                    .await
                    .into_anyhow()?;
            }
            MessageCommand::SendFile {
                conversation,
                path,
                caption,
                reply_to,
                mentions,
                thread,
            } => {
                let text = (caption, mentions);
                self.send_file(conversation, path, text, reply_to, thread)
                    .await?
            }
            MessageCommand::SendVoice {
                conversation,
                path,
                duration_ms,
                waveform,
                thread,
            } => {
                self.send_voice(conversation, path, duration_ms, waveform, thread)
                    .await?
            }
            MessageCommand::CreatePoll {
                conversation,
                poll,
                thread,
            } => {
                let timeline = self.send_timeline(&conversation, thread).await?;
                let content = poll::start(&poll)?;
                timeline.send(content.into()).await.into_anyhow()?;
            }
            MessageCommand::EditPoll {
                conversation,
                message_id,
                poll,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                match poll::change(&event, &poll)? {
                    poll::Change::Edit(content) => timeline
                        .edit(&event.identifier(), *content)
                        .await
                        .into_anyhow()?,
                    poll::Change::Send(content) => {
                        timeline.room().send(*content).await.into_anyhow()?;
                    }
                }
            }
            MessageCommand::StartLiveLocation {
                conversation,
                duration_ms,
            } => {
                let room = self.room(&conversation)?;
                self.live_locations.start(&room, duration_ms).await?;
            }
            MessageCommand::StopLiveLocation(conversation) => {
                self.live_locations.stop(&self.room(&conversation)?);
            }
            MessageCommand::SendLocation {
                conversation,
                location,
                own,
                thread,
            } => {
                use matrix_sdk::ruma::events::location::AssetType;
                use matrix_sdk::ruma::events::room::message::LocationMessageEventContent;
                let timeline = self.send_timeline(&conversation, thread).await?;
                let uri = location.uri();
                // Its body is what clients that show no locations have.
                let body = match &location.description {
                    Some(description) => format!("Location: {description} ({uri})"),
                    None => format!("Location: {uri}"),
                };
                let mut content =
                    LocationMessageEventContent::new(body, uri).with_asset_type(if own {
                        AssetType::Self_
                    } else {
                        AssetType::Pin
                    });
                if let Some(place) = &mut content.location {
                    place.description = location.description;
                }
                let content = RoomMessageEventContent::new(MessageType::Location(content));
                timeline.send(content.into()).await.into_anyhow()?;
            }
            MessageCommand::VotePoll {
                conversation,
                message_id,
                answers,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                let poll = event
                    .event_id()
                    .ok_or_else(|| anyhow!("that poll is still sending"))?
                    .to_owned();
                let content = poll::vote(&event, answers, poll);
                timeline.send(content).await.into_anyhow()?;
            }
            MessageCommand::EndPoll {
                conversation,
                message_id,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                let poll = event
                    .event_id()
                    .ok_or_else(|| anyhow!("that poll is still sending"))?
                    .to_owned();
                let content = poll::end(&event, poll);
                timeline.send(content).await.into_anyhow()?;
            }
            MessageCommand::EditMessage {
                conversation,
                message_id,
                body,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                let emoticons =
                    Box::pin(packs::emoticons_for(timeline.room(), &self.spaces, &body)).await;
                let mut message = mention::message_type(body);
                packs::add_emoticons(&mut message, &emoticons);
                let content = RoomMessageEventContentWithoutRelation::new(message);
                timeline
                    .edit(&event.identifier(), EditedContent::RoomMessage(content))
                    .await
                    .into_anyhow()?;
            }
            MessageCommand::Forward {
                conversation,
                message_id,
                to,
            } => Box::pin(self.forward(conversation, message_id, to)).await?,
            MessageCommand::DeleteMessage {
                conversation,
                message_id,
            } => {
                let (timeline, event) = self.find_message(&conversation, &message_id).await?;
                timeline
                    .redact(&event.identifier(), None)
                    .await
                    .into_anyhow()?;
                if let Some(file) = event
                    .content()
                    .as_message()
                    .and_then(|message| uploads::file_of(message.msgtype()))
                {
                    self.uploads.cancel(file).await;
                }
            }
            MessageCommand::SendSticker {
                conversation,
                pack,
                shortcode,
                thread,
            } => {
                let timeline = self.send_timeline(&conversation, thread).await?;
                packs::send_sticker(&timeline, timeline.room(), &self.spaces, &pack, &shortcode)
                    .await?;
            }
        }
        Ok(())
    }

    async fn send_text(
        &mut self,
        conversation: ConversationId,
        body: String,
        reply_to: Option<String>,
        mentions: Vec<Member>,
        thread: Option<String>,
    ) -> Result<()> {
        let timeline = self.send_timeline(&conversation, thread).await?;
        let emoticons = Box::pin(packs::emoticons_for(timeline.room(), &self.spaces, &body)).await;
        let mut content = mention::text_message(body, &mentions);
        packs::add_emoticons(&mut content.msgtype, &emoticons);
        match reply_to {
            None => {
                timeline
                    .send(content.with_relation(None).into())
                    .await
                    .into_anyhow()?;
            }
            Some(id) => {
                let original = replied_to(&timeline, &id).await?;
                timeline.send_reply(content, original).await.into_anyhow()?;
            }
        }
        Ok(())
    }

    /// Sends a file with its caption, which may be empty, and the members
    /// that mentions.
    async fn send_file(
        &mut self,
        conversation: ConversationId,
        path: std::path::PathBuf,
        (caption, mentions): (String, Vec<Member>),
        reply_to: Option<String>,
        thread: Option<String>,
    ) -> Result<()> {
        let timeline = self.send_timeline(&conversation, thread).await?;
        let file = LocalFile::read(&path)?;
        let in_reply_to = match reply_to {
            Some(id) => Some(replied_to(&timeline, &id).await?),
            None => None,
        };
        let (caption, mentions) = if caption.is_empty() {
            (None, None)
        } else {
            let emoticons = Box::pin(packs::emoticons_for(
                timeline.room(),
                &self.spaces,
                &caption,
            ))
            .await;
            let (text, mentions) = mention::caption(caption, &mentions);
            let mut message = MessageType::Text(text);
            packs::add_emoticons(&mut message, &emoticons);
            match message {
                MessageType::Text(text) => (Some(text), Some(mentions)),
                _ => (None, None),
            }
        };
        let mime: mime::Mime = file.mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
        let size = UInt::try_from(file.size).ok();
        let config = AttachmentConfig {
            info: Some(match file.kind {
                AttachmentKind::Image => AttachmentInfo::Image(BaseImageInfo {
                    width: file.dimensions.map(|(w, _)| w.into()),
                    height: file.dimensions.map(|(_, h)| h.into()),
                    size,
                    ..Default::default()
                }),
                _ => AttachmentInfo::File(BaseFileInfo { size }),
            }),
            caption,
            mentions,
            in_reply_to,
            ..Default::default()
        };
        send_attachment(
            timeline,
            self.uploads.clone(),
            path,
            mime,
            config,
            file.name,
            &self.ctx.events,
        );
        Ok(())
    }

    async fn send_voice(
        &mut self,
        conversation: ConversationId,
        path: std::path::PathBuf,
        duration_ms: u64,
        waveform: Vec<u16>,
        thread: Option<String>,
    ) -> Result<()> {
        let timeline = self.send_timeline(&conversation, thread).await?;
        let file = LocalFile::read(&path)?;
        let mime: mime::Mime = file.mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
        let config = AttachmentConfig {
            info: Some(AttachmentInfo::Voice(BaseAudioInfo {
                duration: Some(Duration::from_millis(duration_ms)),
                size: UInt::try_from(file.size).ok(),
                waveform: Some(
                    waveform
                        .iter()
                        .map(|v| f32::from(*v) / f32::from(caelum_core::WAVEFORM_MAX))
                        .collect(),
                ),
            })),
            ..Default::default()
        };
        send_attachment(
            timeline,
            self.uploads.clone(),
            path,
            mime,
            config,
            file.name,
            &self.ctx.events,
        );
        Ok(())
    }
}

/// The event of the message `id` that something sent replies to.
async fn replied_to(timeline: &Timeline, id: &str) -> Result<OwnedEventId> {
    find_event(timeline, id)
        .await?
        .event_id()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow!("that message is still sending; reply once it is sent"))
}
