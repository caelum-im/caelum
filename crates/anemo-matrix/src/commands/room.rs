//! Finding, making and managing group conversations.

use anemo_core::{BackendEvent, ConversationId, Protocol, RoomCommand, RoomEvent};
use anyhow::{Result, anyhow};
use matrix_sdk::ruma::RoomOrAliasId;
use matrix_sdk::ruma::api::error::ErrorKind;

use crate::error::SdkResult as _;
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
            } => self.create_space(&name, private, &invite).await?,
            RoomCommand::SetInSpace {
                space,
                room,
                listed,
            } => self.set_in_space(space, room, listed).await?,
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
            // Room nicknames are not offered, and settings have their own
            // commands.
            command @ (RoomCommand::SetNickname { .. }
            | RoomCommand::FetchSettingsForm(_)
            | RoomCommand::SaveSettingsForm { .. }) => {
                anemo_core::unsupported(Protocol::Matrix, &command)
            }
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

    async fn join(&mut self, target: String) -> Result<()> {
        let target = <&RoomOrAliasId>::try_from(target.trim())
            .map_err(|_| anyhow!("not a room ID or alias: {target}"))?;
        // A room listed in a space joins through the servers the
        // space named for it.
        let mut via = self
            .space_listing
            .as_ref()
            .map(|listing| listing.via(target.as_str()))
            .unwrap_or_default();
        via.extend(self.directory_via(target.as_str()));
        let room = match self.client.join_room_by_id_or_alias(target, &via).await {
            Ok(room) => room,
            // A room that takes requests to join refuses the join
            // itself: ask to join instead. A room that takes no
            // requests refuses that too, and the join's error says
            // why.
            Err(e) if e.client_api_error_kind() == Some(&ErrorKind::Forbidden) => {
                match self.client.knock(target.to_owned(), None, via).await {
                    Ok(room) => {
                        self.ctx.events.send(BackendEvent::Done(
                            "Asked to join. You can read and write there once a \
                             member lets you in."
                                .to_owned(),
                        ));
                        room
                    }
                    Err(knock) => {
                        log::debug!("knocking on {target}: {knock}");
                        return Err(e).into_anyhow();
                    }
                }
            }
            Err(e) => return Err(e).into_anyhow(),
        };
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                room.room_id().to_string(),
            )));
        Ok(())
    }
}
