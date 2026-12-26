// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Finding, making and managing group conversations.

use anyhow::{Result, anyhow};
use caelum_core::{Protocol, RoomCommand};
use tokio_xmpp::jid::BareJid;

use crate::Session;

impl Session {
    pub(super) async fn room_command(&mut self, command: RoomCommand) -> Result<()> {
        match command {
            RoomCommand::CreateRoom {
                name,
                private,
                invite,
                space: _,
            } => self.create_room(&name, private, &invite).await?,
            RoomCommand::Invite {
                conversation,
                address,
            } => {
                let room = BareJid::new(&conversation.0)?;
                self.invite_to_room(&room, &address).await?
            }
            RoomCommand::Rename { conversation, name } => {
                self.rename(&BareJid::new(&conversation.0)?, &name).await?
            }
            RoomCommand::SetNickname {
                conversation,
                nickname,
            } => {
                self.set_nickname(BareJid::new(&conversation.0)?, nickname)
                    .await?
            }
            RoomCommand::SetTopic {
                conversation,
                topic,
            } => {
                self.set_subject(&BareJid::new(&conversation.0)?, &topic)
                    .await?
            }
            RoomCommand::FindMembers {
                conversation,
                query,
            } => {
                self.find_members(conversation, query);
            }
            RoomCommand::ListMembers(conversation) => {
                self.list_members(conversation.clone());
                self.fetch_banned(&BareJid::new(&conversation.0)?).await?;
            }
            RoomCommand::Join(target) => {
                let room = BareJid::new(target.trim())
                    .map_err(|_| anyhow!("not a room address: {target}"))?;
                if room.node().is_none() {
                    anyhow::bail!("not a room address: {target}");
                }
                self.join_room(room, None, true).await?;
            }
            RoomCommand::SetRoomAvatar { conversation, path } => {
                self.publish_room_avatar(&conversation, path).await?
            }
            RoomCommand::FetchSettingsForm(conversation) => {
                self.fetch_settings_form(BareJid::new(&conversation.0)?)
                    .await?
            }
            RoomCommand::SaveSettingsForm {
                conversation,
                changes,
            } => {
                self.save_settings_form(&BareJid::new(&conversation.0)?, changes)
                    .await?
            }
            // Matrix spaces and previews.
            command @ (RoomCommand::ListSpaceRooms { .. }
            | RoomCommand::CreateSpace { .. }
            | RoomCommand::SetInSpace { .. }
            | RoomCommand::MoveInSpace { .. }
            | RoomCommand::SetSuggested { .. }
            | RoomCommand::PreviewRoom(_)) => caelum_core::unsupported(Protocol::Xmpp, &command),
            command @ (RoomCommand::SetPinned { .. }
            | RoomCommand::SetJoinRule { .. }
            | RoomCommand::SetHistoryVisibility { .. }
            | RoomCommand::SetPublished { .. }
            | RoomCommand::AddAlias { .. }
            | RoomCommand::RemoveAlias { .. }
            | RoomCommand::SetMainAlias { .. }
            | RoomCommand::UpgradeRoom(_)
            | RoomCommand::OpenSuccessor(_)) => caelum_core::unsupported(Protocol::Xmpp, &command),
            RoomCommand::ListPublicRooms {
                server,
                query,
                more,
            } => self.list_public_rooms(server, query, more).await?,
            RoomCommand::DestroyRoom(conversation) => {
                self.destroy_room(BareJid::new(&conversation.0)?).await?
            }
            RoomCommand::AskToWrite(conversation) => {
                self.ask_to_write(BareJid::new(&conversation.0)?).await?
            }
            RoomCommand::AnswerAskToWrite {
                conversation,
                user,
                allow,
            } => self.answer_ask_to_write(conversation, user, allow).await?,
            RoomCommand::SetVoice {
                conversation,
                user,
                voice,
            } => self.set_voice(conversation, user, voice).await?,
            RoomCommand::Kick {
                conversation,
                user,
                reason,
            } => self.kick(conversation, user, reason).await?,
            RoomCommand::Ban {
                conversation,
                user,
                reason,
            } => self.ban(conversation, user, reason).await?,
            RoomCommand::Unban { conversation, user } => self.unban(conversation, user).await?,
            RoomCommand::SetPowerLevel {
                conversation,
                user,
                level,
            } => self.set_rank(conversation, user, level).await?,
        }
        Ok(())
    }
}
