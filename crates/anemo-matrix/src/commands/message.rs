//! Sending messages, and acting on ones there are.

use std::time::Duration;

use anemo_core::{AttachmentKind, ConversationId, LocalFile, Member, MessageCommand};
use anyhow::{Result, anyhow};
use matrix_sdk::attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo};
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::ruma::UInt;
use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContentWithoutRelation;
use matrix_sdk_ui::timeline::AttachmentConfig;

use crate::error::SdkResult as _;
use crate::{Session, find_event, mention, packs, send_attachment};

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
                thread,
            } => self.send_file(conversation, path, thread).await?,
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
                let content = UnstablePollResponseEventContent::new(answers, poll);
                timeline.send(content.into()).await.into_anyhow()?;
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
                let content = UnstablePollEndEventContent::new("The poll has ended.", poll);
                timeline.send(content.into()).await.into_anyhow()?;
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
                let original = find_event(&timeline, &id).await?;
                let event_id = original.event_id().ok_or_else(|| {
                    anyhow!("that message is still sending; reply once it is sent")
                })?;
                timeline
                    .send_reply(content, event_id.to_owned())
                    .await
                    .into_anyhow()?;
            }
        }
        Ok(())
    }

    async fn send_file(
        &mut self,
        conversation: ConversationId,
        path: std::path::PathBuf,
        thread: Option<String>,
    ) -> Result<()> {
        let timeline = self.send_timeline(&conversation, thread).await?;
        let file = LocalFile::read(&path)?;
        let mime: mime::Mime = file.mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
        let size = UInt::try_from(file.size).ok();
        let image = file.kind == AttachmentKind::Image;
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
            ..Default::default()
        };
        send_attachment(
            timeline,
            path,
            mime,
            config,
            image,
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
                        .map(|v| f32::from(*v) / f32::from(anemo_core::WAVEFORM_MAX))
                        .collect(),
                ),
            })),
            ..Default::default()
        };
        send_attachment(
            timeline,
            path,
            mime,
            config,
            false,
            file.name,
            &self.ctx.events,
        );
        Ok(())
    }
}
