// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Finding, making and managing group conversations.

use anyhow::Result;
use caelum_core::{Protocol, RoomCommand};

use crate::{Session, manage};

impl Session {
    pub(super) async fn room_command(&mut self, command: RoomCommand) -> Result<()> {
        match command {
            RoomCommand::CreateRoom {
                name,
                private,
                invite,
                space,
            } => self.create_room(&name, private, &invite, space).await?,
            RoomCommand::CreateSpace {
                name,
                private,
                invite,
                space,
            } => self.create_space(&name, private, &invite, space).await?,
            RoomCommand::SetInSpace {
                space,
                room,
                listed,
            } => self.set_in_space(space, room, listed).await?,
            RoomCommand::MoveInSpace { space, room, after } => {
                self.move_in_space(space, room, after).await?
            }
            RoomCommand::SetSuggested {
                space,
                room,
                suggested,
            } => self.set_suggested(space, room, suggested).await?,
            RoomCommand::PreviewRoom(target) => self.preview_room(target),
            RoomCommand::Invite {
                conversation,
                address,
            } => self.invite(&conversation, &address).await?,
            RoomCommand::Rename { conversation, name } => self.rename(&conversation, &name).await?,
            RoomCommand::SetTopic {
                conversation,
                topic,
            } => self.set_topic(&conversation, &topic).await?,
            RoomCommand::FindMembers {
                conversation,
                query,
            } => {
                self.find_members(conversation, query).await?;
            }
            RoomCommand::ListMembers(conversation) => {
                self.list_members(conversation).await?;
            }
            RoomCommand::ListSpaceRooms { space, more } => match &self.space_listing {
                Some(listing) if more && listing.space == space => listing.more(),
                _ => self.list_space(space).await?,
            },
            RoomCommand::Join(target) => self.join(target).await?,
            RoomCommand::FetchSettingsForm(conversation) => {
                self.fetch_permissions(conversation).await?
            }
            RoomCommand::SaveSettingsForm {
                conversation,
                changes,
            } => self.save_permissions(conversation, changes).await?,
            // Room nicknames are not offered.
            // Nor closing rooms, and who may write goes by their level.
            command @ (RoomCommand::SetNickname { .. }
            | RoomCommand::DestroyRoom(_)
            | RoomCommand::AskToWrite(_)
            | RoomCommand::AnswerAskToWrite { .. }
            | RoomCommand::SetVoice { .. }) => caelum_core::unsupported(Protocol::Matrix, &command),
            RoomCommand::SetRoomAvatar { conversation, path } => {
                self.set_room_avatar(&conversation, path).await?
            }
            RoomCommand::SetPinned {
                conversation,
                event_id,
                pinned,
            } => self.set_pinned(&conversation, &event_id, pinned).await?,
            RoomCommand::ListPublicRooms {
                server,
                query,
                more,
            } => self.list_public_rooms(server, query, more).await?,
            RoomCommand::Kick {
                conversation,
                user,
                reason,
            } => {
                self.moderate(&conversation, &user, manage::Moderation::Kick(reason))
                    .await?
            }
            RoomCommand::Ban {
                conversation,
                user,
                reason,
            } => {
                self.moderate(&conversation, &user, manage::Moderation::Ban(reason))
                    .await?
            }
            RoomCommand::Unban { conversation, user } => {
                self.moderate(&conversation, &user, manage::Moderation::Unban)
                    .await?
            }
            RoomCommand::SetPowerLevel {
                conversation,
                user,
                level,
            } => self.set_power_level(&conversation, &user, level).await?,
            RoomCommand::SetJoinRule {
                conversation,
                rule,
                spaces,
            } => self.set_join_rule(&conversation, rule, spaces).await?,
            RoomCommand::SetHistoryVisibility {
                conversation,
                visibility,
            } => {
                self.set_history_visibility(&conversation, visibility)
                    .await?
            }
            RoomCommand::SetPublished {
                conversation,
                published,
            } => self.set_published(&conversation, published).await?,
            RoomCommand::AddAlias {
                conversation,
                alias,
            } => self.add_alias(&conversation, &alias).await?,
            RoomCommand::RemoveAlias {
                conversation,
                alias,
            } => self.remove_alias(&conversation, &alias).await?,
            RoomCommand::SetMainAlias {
                conversation,
                alias,
            } => self.set_main_alias(&conversation, &alias).await?,
            RoomCommand::UpgradeRoom(conversation) => self.upgrade_room(&conversation).await?,
            RoomCommand::OpenSuccessor(conversation) => self.open_successor(&conversation).await?,
        }
        Ok(())
    }
}
