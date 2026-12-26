// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Creating group rooms, inviting people, and a room's settings: name,
//! topic, addresses, who may join and read it, encryption, upgrades,
//! pinned messages and moderation. Also the user's own grouping of rooms
//! (tags, marked unread) and reports to the server's administrators.

use crate::error::SdkResult as _;
use crate::permissions::current_levels;
use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{
    AccountEvent, BackendEvent, ConversationDetails, ConversationId, ConversationTag,
    HistoryVisibility, JoinRule, JoinSpace, MessageLifetime, OWNER_POWER, ReportTarget, RoomEvent,
    RoomSettings,
};
use matrix_sdk::Room;
use matrix_sdk::RoomState;
use matrix_sdk::ruma::api::client::directory::get_public_rooms_filtered::v3 as public_rooms;
use matrix_sdk::ruma::api::client::room::{Visibility, create_room, upgrade_room};
use matrix_sdk::ruma::directory::Filter;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility as MxHistory;
use matrix_sdk::ruma::events::room::join_rules::{
    AllowRule, JoinRule as MxJoinRule, Restricted, RoomJoinRulesEventContent,
};
use matrix_sdk::ruma::events::room::power_levels::{
    RoomPowerLevels, RoomPowerLevelsEventContent, UserPowerLevel,
};
use matrix_sdk::ruma::events::room::tombstone::RoomTombstoneEventContent;
use matrix_sdk::ruma::events::space::child::SpaceChildEventContent;
use matrix_sdk::ruma::events::space::parent::SpaceParentEventContent;
use matrix_sdk::ruma::events::tag::{TagInfo, TagName, UserTagName};
use matrix_sdk::ruma::events::{InitialStateEvent, StateEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    Int, OwnedEventId, OwnedRoomAliasId, OwnedRoomId, OwnedServerName, OwnedUserId, RoomAliasId,
    UInt, UserId,
};

use serde_json::json;

use crate::Session;

/// A user ID as the user typed it.
pub(crate) fn user_id(address: &str) -> Result<OwnedUserId> {
    UserId::parse(address.trim())
        .map_err(|_| anyhow!("enter a user ID like @friend:example.org, not {address:?}"))
}

/// The levels of a new group: what homeservers choose, as they replace all of
/// it or nothing, and everybody may join calls.
fn levels() -> serde_json::Value {
    json!({
        "events": {
            "m.room.name": 50,
            "m.room.avatar": 50,
            "m.room.canonical_alias": 50,
            "m.room.power_levels": 100,
            "m.room.history_visibility": 100,
            "m.room.tombstone": 100,
            "m.room.server_acl": 100,
            "m.room.encryption": 100,
            "org.matrix.msc3401.call.member": 0,
        },
    })
}

impl Session {
    /// The request for a room called `name` with these people invited.
    pub(crate) fn new_room(
        &self,
        name: &str,
        invite: &[String],
    ) -> Result<create_room::v3::Request> {
        let name = name.trim();
        if name.is_empty() {
            bail!("give the group chat a name");
        }
        let own = self.client.user_id().map(ToOwned::to_owned);
        let mut invited = Vec::new();
        for address in invite.iter().filter(|a| !a.trim().is_empty()) {
            let user = user_id(address)?;
            if Some(&user) != own.as_ref() && !invited.contains(&user) {
                invited.push(user);
            }
        }
        let mut request = create_room::v3::Request::new();
        request.name = Some(name.to_owned());
        request.invite = invited;
        Ok(request)
    }

    /// Creates a group room and invites people to it. A private one is
    /// invite-only and encrypted; a public one anyone can join by its ID.
    /// One in a `space` is listed there, and a private one lets the space's
    /// members in too.
    pub(crate) async fn create_room(
        &mut self,
        name: &str,
        private: bool,
        invite: &[String],
        space: Option<ConversationId>,
    ) -> Result<()> {
        let mut request = self.new_room(name, invite)?;
        let space = space.map(|space| self.room(&space)).transpose()?;
        request.preset = Some(match private {
            true => create_room::v3::RoomPreset::PrivateChat,
            false => create_room::v3::RoomPreset::PublicChat,
        });
        // Who is in a call says so in the room's state.
        request.power_level_content_override = Some(Raw::new(&levels())?.cast_unchecked());
        if private {
            request.initial_state.push(
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            );
        }
        self.create_in(request, name, private, space).await
    }

    /// Creates a room or space as `request` describes, listed in `space` if
    /// there is one, whose members may then join a private one.
    pub(crate) async fn create_in(
        &self,
        mut request: create_room::v3::Request,
        name: &str,
        private: bool,
        space: Option<Room>,
    ) -> Result<()> {
        let own_server = self.client.user_id().map(|u| u.server_name().to_owned());
        let via: Vec<OwnedServerName> = own_server.into_iter().collect();
        if let Some(space) = &space {
            let id = space.room_id().to_owned();
            if private {
                let members = AllowRule::room_membership(id.clone());
                request.initial_state.push(
                    InitialStateEvent::with_empty_state_key(RoomJoinRulesEventContent::restricted(
                        vec![members],
                    ))
                    .to_raw_any(),
                );
            }
            request.initial_state.push(
                InitialStateEvent::new(id, SpaceParentEventContent::new(via.clone())).to_raw_any(),
            );
        }
        let room = self
            .client
            .create_room(request)
            .await
            .into_anyhow()
            .with_context(|| format!("creating {}", name.trim()))?;
        if let Some(space) = space {
            space
                .send_state_event_for_key(room.room_id(), SpaceChildEventContent::new(via))
                .await
                .into_anyhow()
                .with_context(|| format!("listing {} in its space", name.trim()))?;
        }
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                room.room_id().to_string(),
            )));
        Ok(())
    }

    pub(crate) async fn invite(&self, conversation: &ConversationId, address: &str) -> Result<()> {
        let room = self.room(conversation)?;
        let user = user_id(address)?;
        room.invite_user_by_id(&user)
            .await
            .into_anyhow()
            .with_context(|| format!("inviting {user}"))?;
        Ok(())
    }

    pub(crate) async fn rename(&self, conversation: &ConversationId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a room needs a name");
        }
        self.room(conversation)?
            .set_name(name.to_owned())
            .await
            .into_anyhow()
            .context("renaming the room")?;
        Ok(())
    }

    pub(crate) async fn set_topic(&self, conversation: &ConversationId, topic: &str) -> Result<()> {
        self.room(conversation)?
            .set_room_topic(topic.trim())
            .await
            .into_anyhow()
            .context("setting the topic")?;
        Ok(())
    }

    /// Tells the UI what the user can see and change about an open room.
    /// A direct chat keeps to its two people, so it offers no renaming or
    /// inviting.
    pub(crate) async fn send_details(&self, room: &Room) {
        let Some(own) = self.client.user_id() else {
            return;
        };
        let levels = room.power_levels_or_default().await;
        let group = room.direct_targets_length() == 0;
        let published = self
            .published
            .lock()
            .ok()
            .and_then(|p| p.get(room.room_id()).copied());
        let default_version = self.default_room_version().await;
        let lifetime = self.retention.borrow().lifetime(room);
        self.ctx
            .events
            .send(RoomEvent::Details(ConversationDetails {
                conversation: ConversationId(room.room_id().to_string()),
                topic: room.topic().filter(|t| !t.trim().is_empty()),
                can_rename: group && levels.user_can_send_state(own, StateEventType::RoomName),
                can_set_topic: levels.user_can_send_state(own, StateEventType::RoomTopic),
                can_set_avatar: levels.user_can_send_state(own, StateEventType::RoomAvatar),
                can_invite: group && levels.user_can_invite(own),
                can_remove: false,
                can_configure: group && room.state() == RoomState::Joined,
                can_destroy: false,
                nickname: None,
                voice: Default::default(),
                room: (room.state() == RoomState::Joined)
                    .then(|| settings(room, own, &levels, published, default_version, lifetime)),
            }));
    }

    /// The room version the server makes new rooms with, asked once.
    async fn default_room_version(&self) -> Option<String> {
        if let Some(known) = self.default_room_version.lock().ok()?.clone() {
            return known;
        }
        let version = match self.client.homeserver_capabilities().room_versions().await {
            Ok(versions) => Some(versions.default.to_string()),
            Err(e) => {
                log::debug!("room versions: {e}");
                None
            }
        };
        *self.default_room_version.lock().ok()? = Some(version.clone());
        version
    }

    /// Learns whether a room is in the server's directory, for its
    /// details. Asked once per room while Anemo runs.
    pub(crate) async fn learn_published(&self, room: &Room) {
        if room.direct_targets_length() > 0
            || self
                .published
                .lock()
                .is_ok_and(|p| p.contains_key(room.room_id()))
        {
            return;
        }
        match room.privacy_settings().get_room_visibility().await {
            Ok(visibility) => {
                if let Ok(mut published) = self.published.lock() {
                    published.insert(room.room_id().to_owned(), visibility == Visibility::Public);
                }
            }
            Err(e) => log::debug!("directory visibility of {}: {e}", room.room_id()),
        }
    }

    /// Removes someone from a room, keeps them out, or lets them back.
    pub(crate) async fn moderate(
        &self,
        conversation: &ConversationId,
        user: &str,
        action: Moderation,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let user = user_id(user)?;
        fn reason(r: &Option<String>) -> Option<&str> {
            r.as_deref().map(str::trim).filter(|r| !r.is_empty())
        }
        match &action {
            Moderation::Kick(r) => room.kick_user(&user, reason(r)).await,
            Moderation::Ban(r) => room.ban_user(&user, reason(r)).await,
            Moderation::Unban => room.unban_user(&user, None).await,
        }
        .into_anyhow()
        .with_context(|| match &action {
            Moderation::Kick(_) => format!("removing {user}"),
            Moderation::Ban(_) => format!("banning {user}"),
            Moderation::Unban => format!("unbanning {user}"),
        })?;
        // The member list shows the change once sync brings it.
        Ok(())
    }

    pub(crate) async fn set_power_level(
        &self,
        conversation: &ConversationId,
        user: &str,
        level: i64,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let user = user_id(user)?;
        let level = Int::try_from(level).map_err(|_| anyhow!("that power level is too large"))?;
        let mut levels = current_levels(&room).await?;
        if level == levels.users_default {
            levels.users.remove(&user);
        } else {
            levels.users.insert(user.clone(), level);
        }
        room.send_state_event(RoomPowerLevelsEventContent::try_from(levels)?)
            .await
            .into_anyhow()
            .with_context(|| format!("changing the power level of {user}"))?;
        Ok(())
    }

    pub(crate) async fn set_join_rule(
        &self,
        conversation: &ConversationId,
        rule: JoinRule,
        spaces: Vec<ConversationId>,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let rule = match rule {
            JoinRule::Restricted | JoinRule::KnockRestricted => {
                let mut allow = Vec::new();
                for space in spaces {
                    let space = OwnedRoomId::try_from(space.0.as_str())
                        .map_err(|_| anyhow!("{space} is not a space"))?;
                    allow.push(AllowRule::room_membership(space));
                }
                // Conditions other than being in a space stay as they are.
                if let Some(MxJoinRule::Restricted(now) | MxJoinRule::KnockRestricted(now)) =
                    room.join_rule()
                {
                    allow.extend(
                        now.allow
                            .into_iter()
                            .filter(|rule| !matches!(rule, AllowRule::RoomMembership(_))),
                    );
                }
                if allow.is_empty() {
                    bail!("choose a space whose members may join");
                }
                match rule {
                    JoinRule::Restricted => MxJoinRule::Restricted(Restricted::new(allow)),
                    _ => MxJoinRule::KnockRestricted(Restricted::new(allow)),
                }
            }
            JoinRule::Invite => MxJoinRule::Invite,
            JoinRule::Public => MxJoinRule::Public,
            JoinRule::Knock => MxJoinRule::Knock,
            JoinRule::Other => {
                bail!("Anemo cannot set that rule; change it in another client")
            }
        };
        room.privacy_settings()
            .update_join_rule(rule)
            .await
            .into_anyhow()
            .context("changing who can join")
    }

    pub(crate) async fn set_history_visibility(
        &self,
        conversation: &ConversationId,
        visibility: HistoryVisibility,
    ) -> Result<()> {
        let visibility = match visibility {
            HistoryVisibility::WorldReadable => MxHistory::WorldReadable,
            HistoryVisibility::Shared => MxHistory::Shared,
            HistoryVisibility::Invited => MxHistory::Invited,
            HistoryVisibility::Joined => MxHistory::Joined,
        };
        self.room(conversation)?
            .privacy_settings()
            .update_room_history_visibility(visibility)
            .await
            .into_anyhow()
            .context("changing who can read the history")
    }

    pub(crate) async fn set_published(
        &self,
        conversation: &ConversationId,
        published: bool,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let visibility = if published {
            Visibility::Public
        } else {
            Visibility::Private
        };
        room.privacy_settings()
            .update_room_visibility(visibility)
            .await
            .into_anyhow()
            .context("changing the room's directory listing")?;
        if let Ok(mut known) = self.published.lock() {
            known.insert(room.room_id().to_owned(), published);
        }
        self.send_details(&room).await;
        Ok(())
    }

    /// An address as the user typed it: a full alias, or a name for one on
    /// the user's own server.
    fn alias(&self, alias: &str) -> Result<OwnedRoomAliasId> {
        let alias = alias.trim();
        let full = if alias.contains(':') {
            alias.to_owned()
        } else {
            let server = self
                .client
                .user_id()
                .map(|u| u.server_name().to_owned())
                .context("not signed in")?;
            format!("#{}:{server}", alias.trim_start_matches('#'))
        };
        let full = if full.starts_with('#') {
            full
        } else {
            format!("#{full}")
        };
        RoomAliasId::parse(&full).map_err(|_| anyhow!("{alias:?} is not a room address"))
    }

    /// Makes a new address for a room and lists it in the room. The first
    /// becomes the main one.
    pub(crate) async fn add_alias(&self, conversation: &ConversationId, alias: &str) -> Result<()> {
        let room = self.room(conversation)?;
        let alias = self.alias(alias)?;
        let privacy = room.privacy_settings();
        if !privacy
            .publish_room_alias_in_room_directory(&alias)
            .await
            .into_anyhow()
            .with_context(|| format!("making the address {alias}"))?
        {
            bail!("{alias} is already taken");
        }
        let (main, mut alt) = (room.canonical_alias(), room.alt_aliases());
        let main = match main {
            Some(main) => {
                if !alt.contains(&alias) {
                    alt.push(alias);
                }
                Some(main)
            }
            None => Some(alias),
        };
        privacy
            .update_canonical_alias(main, alt)
            .await
            .into_anyhow()
            .context("listing the address in the room")
    }

    /// Removes an address from the room and frees it on the server.
    pub(crate) async fn remove_alias(
        &self,
        conversation: &ConversationId,
        alias: &str,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let alias = RoomAliasId::parse(alias.trim())
            .map_err(|_| anyhow!("{alias:?} is not a room address"))?;
        let privacy = room.privacy_settings();
        let main = room.canonical_alias().filter(|main| main != &alias);
        let alt: Vec<_> = room
            .alt_aliases()
            .into_iter()
            .filter(|a| a != &alias)
            .collect();
        if main != room.canonical_alias() || alt.len() != room.alt_aliases().len() {
            privacy
                .update_canonical_alias(main, alt)
                .await
                .into_anyhow()
                .context("removing the address from the room")?;
        }
        // Another room's address, or one on another server, is not ours to
        // free.
        let ours = self
            .client
            .resolve_room_alias(&alias)
            .await
            .is_ok_and(|r| r.room_id == room.room_id());
        if ours && let Err(e) = privacy.remove_room_alias_from_room_directory(&alias).await {
            log::warn!("freeing {alias}: {e}");
        }
        Ok(())
    }

    pub(crate) async fn set_main_alias(
        &self,
        conversation: &ConversationId,
        alias: &str,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let alias = RoomAliasId::parse(alias.trim())
            .map_err(|_| anyhow!("{alias:?} is not a room address"))?;
        let mut alt: Vec<_> = room
            .alt_aliases()
            .into_iter()
            .filter(|a| a != &alias)
            .collect();
        if let Some(old) = room.canonical_alias().filter(|old| old != &alias) {
            alt.insert(0, old);
        }
        room.privacy_settings()
            .update_canonical_alias(Some(alias), alt)
            .await
            .into_anyhow()
            .context("choosing the main address")
    }

    pub(crate) async fn enable_encryption(&self, conversation: &ConversationId) -> Result<()> {
        self.room(conversation)?
            .enable_encryption()
            .await
            .into_anyhow()
            .context("turning on encryption")
    }

    /// Replaces a room with a new one on the server's preferred room
    /// version, which its members are told to move to.
    pub(crate) async fn upgrade_room(&self, conversation: &ConversationId) -> Result<()> {
        let room = self.room(conversation)?;
        let version = self
            .client
            .homeserver_capabilities()
            .room_versions()
            .await
            .into_anyhow()
            .context("asking the server for its room versions")?
            .default;
        if room.version().as_ref() == Some(&version) {
            bail!("this room already uses the server's preferred version, {version}");
        }
        let request = upgrade_room::v3::Request::new(room.room_id().to_owned(), version);
        let response = self
            .client
            .send(request)
            .await
            .into_anyhow()
            .context("upgrading the room")?;
        // Members of an invite-only room cannot join the new one without
        // an invitation, so they get one, as in other clients.
        if matches!(
            room.join_rule(),
            None | Some(MxJoinRule::Invite | MxJoinRule::Private | MxJoinRule::Knock)
        ) {
            let client = self.client.clone();
            let replacement = response.replacement_room.clone();
            caelum_core::rt::spawn(async move {
                use matrix_sdk::ruma::api::client::membership::invite_user::v3::{
                    InviteUserId, Request,
                };
                let members = match room
                    .members(
                        matrix_sdk::RoomMemberships::JOIN | matrix_sdk::RoomMemberships::INVITE,
                    )
                    .await
                {
                    Ok(members) => members,
                    Err(e) => {
                        log::warn!("listing members to invite to {replacement}: {e}");
                        return;
                    }
                };
                for member in members.iter().filter(|m| m.user_id() != room.own_user_id()) {
                    let invite = InviteUserId::new(member.user_id().to_owned());
                    if let Err(e) = client
                        .send(Request::new(replacement.clone(), invite.into()))
                        .await
                    {
                        log::warn!("inviting {} to {replacement}: {e}", member.user_id());
                    }
                }
            });
        }
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                response.replacement_room.to_string(),
            )));
        Ok(())
    }

    /// Goes to the room that replaced this one, joining it through the
    /// server of whoever replaced it if the user is not in it yet.
    pub(crate) async fn open_successor(&self, conversation: &ConversationId) -> Result<()> {
        let room = self.room(conversation)?;
        let successor = room
            .successor_room()
            .ok_or_else(|| anyhow!("this room was not replaced"))?
            .room_id;
        let joined = self
            .client
            .get_room(&successor)
            .is_some_and(|r| r.state() == RoomState::Joined);
        if !joined {
            let mut via: Vec<OwnedServerName> = Vec::new();
            if let Ok(Some(event)) = room
                .get_state_event_static::<RoomTombstoneEventContent>()
                .await
                && let Ok(event) = event.deserialize()
            {
                via.push(event.sender().server_name().to_owned());
            }
            if let Some(own) = self.client.user_id() {
                via.push(own.server_name().to_owned());
            }
            via.dedup();
            self.client
                .join_room_by_id_or_alias(
                    <&matrix_sdk::ruma::RoomOrAliasId>::from(&*successor),
                    &via,
                )
                .await
                .into_anyhow()
                .context("joining the new room")?;
        }
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                successor.to_string(),
            )));
        Ok(())
    }

    pub(crate) async fn set_tag(
        &self,
        conversation: &ConversationId,
        tag: ConversationTag,
        on: bool,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        match tag {
            ConversationTag::Favourite => room.set_is_favourite(on, None).await,
            ConversationTag::LowPriority => room.set_is_low_priority(on, None).await,
            ConversationTag::User(name) => {
                let name = name.trim();
                if name.is_empty() {
                    bail!("give the group a name");
                }
                let tag: UserTagName = format!("u.{name}")
                    .parse()
                    .map_err(|_| anyhow!("{name:?} cannot name a group"))?;
                let tag = TagName::User(tag);
                if on {
                    room.set_tag(tag, TagInfo::new()).await.map(drop)
                } else {
                    room.remove_tag(tag).await.map(drop)
                }
            }
        }
        .into_anyhow()
        .context("changing the room's groups")
    }

    pub(crate) async fn set_pinned(
        &self,
        conversation: &ConversationId,
        event_id: &str,
        pinned: bool,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        let event_id = OwnedEventId::try_from(event_id)
            .map_err(|_| anyhow!("that message is still sending"))?;
        if pinned {
            room.pin_event(&event_id).await
        } else {
            room.unpin_event(&event_id).await
        }
        .into_anyhow()
        .context(if pinned { "pinning" } else { "unpinning" })?;
        Ok(())
    }

    pub(crate) async fn report(&self, target: ReportTarget, reason: String) -> Result<()> {
        let reason = reason.trim().to_owned();
        match target {
            ReportTarget::Message {
                conversation,
                event_id,
            } => {
                let event_id = OwnedEventId::try_from(event_id.as_str())
                    .map_err(|_| anyhow!("that message is still sending"))?;
                self.room(&conversation)?
                    .report_content(event_id, Some(reason).filter(|r| !r.is_empty()))
                    .await
                    .into_anyhow()
                    .context("reporting the message")?;
            }
            ReportTarget::Room(conversation) => {
                self.room(&conversation)?
                    .report_room(reason)
                    .await
                    .into_anyhow()
                    .context("reporting the room")?;
            }
            ReportTarget::User(user) => {
                let user = user_id(&user)?;
                self.client
                    .report_user(&user, reason)
                    .await
                    .into_anyhow()
                    .with_context(|| format!("reporting {user}"))?;
            }
        }
        self.ctx.events.send(BackendEvent::Done(
            "Reported. Your server's administrators will look into it.".into(),
        ));
        Ok(())
    }

    /// Answers `ListPublicRooms`: the first page of a server's directory,
    /// or the next one.
    pub(crate) async fn list_public_rooms(
        &mut self,
        server: Option<String>,
        query: String,
        more: bool,
    ) -> Result<()> {
        let server = server
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let query = query.trim().to_owned();
        let continuing = more
            && self
                .directory
                .as_ref()
                .is_some_and(|d| d.server == server && d.query == query && d.next.is_some());
        if !continuing {
            self.directory = Some(Directory {
                server: server.clone(),
                query: query.clone(),
                rooms: Vec::new(),
                via: Vec::new(),
                next: None,
            });
        }
        let directory = self.directory.as_mut().expect("set above");
        let mut request = public_rooms::Request::new();
        request.limit = Some(UInt::from(DIRECTORY_PAGE));
        request.since = directory.next.clone();
        request.server = match &server {
            Some(name) => Some(
                OwnedServerName::try_from(name.as_str())
                    .map_err(|_| anyhow!("{name:?} is not a server name"))?,
            ),
            None => None,
        };
        let mut filter = Filter::new();
        filter.generic_search_term = Some(query.clone()).filter(|q| !q.is_empty());
        request.filter = filter;
        let result = self.client.public_rooms_filtered(request).await;
        let directory = self.directory.as_mut().expect("set above");
        let error = match result {
            Ok(response) => {
                for chunk in response.chunk {
                    let joined = self
                        .client
                        .get_room(&chunk.room_id)
                        .is_some_and(|r| r.state() == RoomState::Joined);
                    directory.via.push(chunk.room_id.clone());
                    directory.rooms.push(caelum_core::SpaceChild {
                        id: ConversationId(chunk.room_id.to_string()),
                        name: chunk
                            .name
                            .clone()
                            .or_else(|| chunk.canonical_alias.as_ref().map(|a| a.to_string()))
                            .unwrap_or_else(|| chunk.room_id.to_string()),
                        topic: chunk.topic.clone(),
                        avatar: chunk.avatar_url.as_ref().map(|u| u.to_string()),
                        members: chunk.num_joined_members.into(),
                        joined,
                        space: chunk
                            .room_type
                            .as_ref()
                            .is_some_and(|t| *t == matrix_sdk::ruma::room::RoomType::Space),
                        suggested: false,
                        alias: chunk.canonical_alias.as_ref().map(|a| a.to_string()),
                    });
                }
                directory.next = response.next_batch;
                None
            }
            Err(e) => Some(format!("{e}")),
        };
        self.ctx.events.send(RoomEvent::PublicRooms {
            server: directory.server.clone(),
            query: directory.query.clone(),
            rooms: directory.rooms.clone(),
            more: directory.next.is_some(),
            error,
        });
        Ok(())
    }

    /// Answers `SearchUsers` from the server's user directory.
    pub(crate) fn search_users(&self, query: String) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            let term = query.trim();
            let (users, error) = if term.is_empty() {
                (Vec::new(), None)
            } else {
                match client.search_users(term, USERS_FOUND).await {
                    Ok(response) => (
                        response
                            .results
                            .into_iter()
                            .filter(|u| Some(u.user_id.as_ref()) != client.user_id())
                            .map(|u| caelum_core::Member {
                                name: u
                                    .display_name
                                    .filter(|n| !n.trim().is_empty())
                                    .unwrap_or_else(|| u.user_id.to_string()),
                                id: u.user_id.to_string(),
                                avatar: u.avatar_url.map(|url| url.to_string()),
                                ..Default::default()
                            })
                            .collect(),
                        None,
                    ),
                    Err(e) => (Vec::new(), Some(e.to_string())),
                }
            };
            events.send(AccountEvent::UserMatches {
                query,
                users,
                error,
            });
        });
    }

    /// The servers to join a room listed in the directory through.
    pub(crate) fn directory_via(&self, room: &str) -> Vec<OwnedServerName> {
        match &self.directory {
            Some(d) if d.via.iter().any(|id| id.as_str() == room) => d
                .server
                .as_deref()
                .and_then(|s| OwnedServerName::try_from(s).ok())
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Rooms listed per page of a directory.
const DIRECTORY_PAGE: u32 = 30;
/// People listed at most from the user directory.
const USERS_FOUND: u64 = 20;

/// A server's room directory as the user browses it.
pub(crate) struct Directory {
    server: Option<String>,
    query: String,
    rooms: Vec<caelum_core::SpaceChild>,
    /// The rooms listed, to join them through the server listing them.
    via: Vec<OwnedRoomId>,
    next: Option<String>,
}

/// What a moderator does to a member.
pub(crate) enum Moderation {
    Kick(Option<String>),
    Ban(Option<String>),
    Unban,
}

/// A power level as a number: creators of rooms from version 12 on are
/// above all.
pub(crate) fn power(level: UserPowerLevel) -> i64 {
    match level {
        UserPowerLevel::Int(level) => level.into(),
        _ => OWNER_POWER,
    }
}

/// A joined room's settings, and what the user may change.
fn settings(
    room: &Room,
    own: &UserId,
    levels: &RoomPowerLevels,
    published: Option<bool>,
    default_version: Option<String>,
    message_lifetime: Option<MessageLifetime>,
) -> RoomSettings {
    let can = |kind: StateEventType| levels.user_can_send_state(own, kind);
    let join_rule = match room.join_rule() {
        None | Some(MxJoinRule::Invite | MxJoinRule::Private) => JoinRule::Invite,
        Some(MxJoinRule::Public) => JoinRule::Public,
        Some(MxJoinRule::Knock) => JoinRule::Knock,
        Some(MxJoinRule::Restricted(_)) => JoinRule::Restricted,
        Some(MxJoinRule::KnockRestricted(_)) => JoinRule::KnockRestricted,
        Some(_) => JoinRule::Other,
    };
    let history = match room.history_visibility_or_default() {
        MxHistory::WorldReadable => HistoryVisibility::WorldReadable,
        MxHistory::Invited => HistoryVisibility::Invited,
        MxHistory::Joined => HistoryVisibility::Joined,
        _ => HistoryVisibility::Shared,
    };
    let join_spaces = match room.join_rule() {
        Some(MxJoinRule::Restricted(rule) | MxJoinRule::KnockRestricted(rule)) => rule
            .allow
            .into_iter()
            .filter_map(|rule| match rule {
                AllowRule::RoomMembership(space) => Some(JoinSpace {
                    name: room
                        .client()
                        .get_room(&space.room_id)
                        .and_then(|space| space.name()),
                    id: ConversationId(space.room_id.to_string()),
                }),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let rules = room
        .version()
        .and_then(|version| version.rules())
        .map(|rules| rules.authorization);
    let encrypted = room.encryption_state().is_encrypted();
    let can_aliases = can(StateEventType::RoomCanonicalAlias);
    let change_power = levels
        .events
        .get(&StateEventType::RoomPowerLevels.into())
        .copied()
        .unwrap_or(levels.state_default);
    RoomSettings {
        main_alias: room.canonical_alias().map(|a| a.to_string()),
        alt_aliases: room.alt_aliases().iter().map(|a| a.to_string()).collect(),
        can_change_aliases: can_aliases,
        published,
        can_publish: can_aliases,
        join_rule,
        can_change_join_rule: can(StateEventType::RoomJoinRules),
        join_spaces,
        can_restrict: rules.as_ref().is_some_and(|r| r.restricted_join_rule),
        can_knock_restrict: rules.as_ref().is_some_and(|r| r.knock_restricted_join_rule),
        history,
        can_change_history: can(StateEventType::RoomHistoryVisibility),
        encrypted,
        can_encrypt: !encrypted && can(StateEventType::RoomEncryption),
        // Upgrading moves a room to the version the server makes new rooms
        // with, which it may already have.
        can_upgrade: can(StateEventType::RoomTombstone)
            && default_version.is_none_or(|d| Some(d) != room.version().map(|v| v.to_string())),
        version: room.version().map(|v| v.to_string()).unwrap_or_default(),
        successor: room
            .successor_room()
            .map(|s| (ConversationId(s.room_id.to_string()), s.reason)),
        predecessor: room
            .predecessor_room()
            .map(|p| ConversationId(p.room_id.to_string())),
        pinned: room
            .pinned_event_ids()
            .unwrap_or_default()
            .iter()
            .map(|id| id.to_string())
            .collect(),
        can_pin: can(StateEventType::RoomPinnedEvents),
        own_power: power(levels.for_user(own)),
        kick_power: levels.kick.into(),
        ban_power: levels.ban.into(),
        change_power: change_power.into(),
        can_give_voice: false,
        redact_power: Some(levels.redact.into()),
        message_lifetime,
    }
}
