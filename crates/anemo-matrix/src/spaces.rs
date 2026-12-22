//! Spaces: the groups of rooms the user joined, which the room list can
//! show one at a time, and the rooms a space lists, joined or not. Also
//! finding a room to join it: looking at it first, and through which servers.
use std::sync::Arc;

use anemo_core::{BackendEvent, RoomEvent, rt::JoinHandle};
use anemo_core::{ConversationId, EventSink, JoinRule, RoomPreview, Space, SpaceChild};
use anyhow::{Context as _, Result, anyhow};
use futures_util::StreamExt as _;
use matrix_sdk::room_preview::RoomPreview as SdkPreview;
use matrix_sdk::ruma::api::client::room::create_room;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::history_visibility::{
    HistoryVisibility, RoomHistoryVisibilityEventContent,
};
use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevels;
use matrix_sdk::ruma::events::{InitialStateEvent, StateEventType};
use matrix_sdk::ruma::room::{JoinRuleSummary, RoomType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, OwnedServerName, RoomOrAliasId, UserId};
use matrix_sdk::{Client, RoomState};
use matrix_sdk_ui::spaces::room_list::SpaceRoomListPaginationState;
use matrix_sdk_ui::spaces::{SpaceFilter, SpaceRoom, SpaceService};
use tokio::sync::mpsc;

use crate::Session;
use crate::error::SdkResult as _;

/// The spaces to filter the room list by, and what the user may do in them.
pub async fn spaces(client: &Client, filters: impl Iterator<Item = &SpaceFilter>) -> Vec<Space> {
    let mut spaces = Vec::new();
    for filter in filters {
        let levels = match client.get_room(&filter.space_room.room_id) {
            Some(room) => Some(room.power_levels_or_default().await),
            None => None,
        };
        let may = |can: &dyn Fn(&RoomPowerLevels, &UserId) -> bool| {
            levels
                .as_ref()
                .zip(client.user_id())
                .is_some_and(|(levels, own)| can(levels, own))
        };
        spaces.push(Space {
            id: ConversationId(filter.space_room.room_id.to_string()),
            name: filter.space_room.display_name.clone(),
            avatar: filter.space_room.avatar_url.as_ref().map(|u| u.to_string()),
            level: filter.level,
            rooms: filter
                .descendants
                .iter()
                .map(|id| ConversationId(id.to_string()))
                .collect(),
            can_edit: may(&|levels, own| {
                levels.user_can_send_state(own, StateEventType::SpaceChild)
            }),
            can_rename: may(&|levels, own| {
                levels.user_can_send_state(own, StateEventType::RoomName)
            }),
            can_invite: may(&|levels, own| levels.user_can_invite(own)),
        });
    }
    spaces
}

impl Session {
    /// Creates a space and invites people to it. Members only see what it
    /// lists: posting to the space itself is for its owner, as other
    /// clients set it up.
    pub(crate) async fn create_space(
        &mut self,
        name: &str,
        private: bool,
        invite: &[String],
    ) -> Result<()> {
        let mut request = self.new_room(name, invite)?;
        let mut kind = create_room::v3::CreationContent::new();
        kind.room_type = Some(RoomType::Space);
        request.creation_content = Some(Raw::new(&kind)?);
        request.preset = Some(match private {
            true => create_room::v3::RoomPreset::PrivateChat,
            false => create_room::v3::RoomPreset::PublicChat,
        });
        request.power_level_content_override =
            Some(Raw::new(&serde_json::json!({ "events_default": 100 }))?.cast_unchecked());
        let history = match private {
            true => HistoryVisibility::Shared,
            false => HistoryVisibility::WorldReadable,
        };
        request.initial_state = vec![
            InitialStateEvent::with_empty_state_key(RoomHistoryVisibilityEventContent::new(
                history,
            ))
            .to_raw_any(),
        ];
        let space = self
            .client
            .create_room(request)
            .await
            .into_anyhow()
            .with_context(|| format!("creating {}", name.trim()))?;
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                space.room_id().to_string(),
            )));
        Ok(())
    }

    /// Lists a room in a space or takes it out, and lists the space's rooms
    /// again if the user browses them.
    pub(crate) async fn set_in_space(
        &mut self,
        space: ConversationId,
        room: ConversationId,
        listed: bool,
    ) -> Result<()> {
        let space_id = OwnedRoomId::try_from(space.0.as_str())?;
        let room_id = OwnedRoomId::try_from(room.0.as_str())?;
        match listed {
            true => self
                .spaces
                .add_child_to_space(room_id, space_id)
                .await
                .into_anyhow()
                .context("adding the room to the space")?,
            false => self
                .spaces
                .remove_child_from_space(room_id, space_id)
                .await
                .into_anyhow()
                .context("removing the room from the space")?,
        }
        if self
            .space_listing
            .as_ref()
            .is_some_and(|listing| listing.space == space)
        {
            self.list_space(space).await?;
        }
        Ok(())
    }

    /// Lists the rooms of a space from the start.
    pub(crate) async fn list_space(&mut self, space: ConversationId) -> Result<()> {
        self.space_listing = None;
        self.space_listing =
            Some(Listing::start(&self.spaces, space, self.ctx.events.clone()).await?);
        Ok(())
    }

    /// The servers to reach a room through that the user found in a space
    /// or a directory.
    fn via(&self, room: &str) -> Vec<OwnedServerName> {
        let mut via = self
            .space_listing
            .as_ref()
            .map(|listing| listing.via(room))
            .unwrap_or_default();
        via.extend(self.directory_via(room));
        via
    }

    /// Answers `PreviewRoom`.
    pub(crate) fn preview_room(&self, target: String) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        let via = self.via(target.trim());
        anemo_core::rt::spawn(async move {
            let result = match <&RoomOrAliasId>::try_from(target.trim()) {
                Ok(room) => client
                    .get_room_preview(room, via)
                    .await
                    .map(preview)
                    .map_err(|e| e.to_string()),
                Err(_) => Err("That is not a room ID or alias.".to_owned()),
            };
            events.send(RoomEvent::RoomPreview { target, result });
        });
    }

    pub(crate) async fn join(&mut self, target: String) -> Result<()> {
        let target = <&RoomOrAliasId>::try_from(target.trim())
            .map_err(|_| anyhow!("not a room ID or alias: {target}"))?;
        // A room listed in a space joins through the servers the
        // space named for it.
        let via = self.via(target.as_str());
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

/// A room as the user sees it before joining.
fn preview(room: SdkPreview) -> RoomPreview {
    let id = room.room_id.to_string();
    let alias = room.canonical_alias.map(|a| a.to_string());
    RoomPreview {
        room: SpaceChild {
            name: room
                .name
                .filter(|name| !name.trim().is_empty())
                .or_else(|| alias.clone())
                .unwrap_or_else(|| id.clone()),
            id: ConversationId(id),
            topic: room.topic.filter(|t| !t.trim().is_empty()),
            avatar: room.avatar_url.map(|url| url.to_string()),
            members: room.num_joined_members,
            joined: room.state == Some(RoomState::Joined),
            space: room.room_type == Some(RoomType::Space),
            alias,
        },
        join_rule: room.join_rule.map(|rule| match rule {
            JoinRuleSummary::Public => JoinRule::Public,
            JoinRuleSummary::Knock => JoinRule::Knock,
            JoinRuleSummary::Restricted(_) => JoinRule::Restricted,
            JoinRuleSummary::KnockRestricted(_) => JoinRule::KnockRestricted,
            JoinRuleSummary::Invite | JoinRuleSummary::Private => JoinRule::Invite,
            _ => JoinRule::Other,
        }),
        world_readable: room.is_world_readable == Some(true),
    }
}

fn child(room: &SpaceRoom) -> SpaceChild {
    SpaceChild {
        id: ConversationId(room.room_id.to_string()),
        name: room.display_name.clone(),
        topic: room.topic.clone().filter(|t| !t.trim().is_empty()),
        avatar: room.avatar_url.as_ref().map(|u| u.to_string()),
        members: room.num_joined_members,
        joined: room.state == Some(RoomState::Joined),
        space: room.room_type == Some(RoomType::Space),
        alias: room.canonical_alias.as_ref().map(|a| a.to_string()),
    }
}

/// The servers that know each room a space lists.
type Via = Arc<std::sync::Mutex<std::collections::HashMap<OwnedRoomId, Vec<OwnedServerName>>>>;

/// The rooms of one space, as the user browses them.
pub struct Listing {
    pub space: ConversationId,
    /// The servers that know each room listed, to join it through.
    via: Via,
    pages: mpsc::Sender<()>,
    task: JoinHandle<()>,
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Listing {
    pub async fn start(
        service: &SpaceService,
        space: ConversationId,
        events: EventSink,
    ) -> anyhow::Result<Self> {
        let room_id = OwnedRoomId::try_from(space.0.as_str())?;
        let list = service.space_room_list(room_id.clone()).await;
        let (pages, mut requests) = mpsc::channel(1);
        let via: Via = Arc::default();
        let known = Arc::clone(&via);
        let id = space.clone();
        let task = anemo_core::rt::spawn(async move {
            let (_, mut updates) = list.subscribe_to_room_updates().await;
            loop {
                let error = tokio::select! {
                    Some(()) = requests.recv() => list.paginate().await.err().map(|e| e.to_string()),
                    Some(_) = updates.next() => None,
                    else => break,
                };
                let more = !matches!(
                    list.pagination_state(),
                    SpaceRoomListPaginationState::Idle { end_reached: true }
                );
                // The space lists itself first.
                let rooms: Vec<SpaceRoom> = list
                    .rooms()
                    .await
                    .into_iter()
                    .filter(|room| room.room_id != room_id)
                    .collect();
                if let Ok(mut via) = known.lock() {
                    via.extend(
                        rooms
                            .iter()
                            .map(|room| (room.room_id.clone(), room.via.clone())),
                    );
                }
                if !events.send(RoomEvent::SpaceRooms {
                    space: id.clone(),
                    rooms: rooms.iter().map(child).collect(),
                    more,
                    error,
                }) {
                    break;
                }
            }
        });
        let listing = Self {
            space,
            via,
            pages,
            task,
        };
        listing.more();
        Ok(listing)
    }

    pub fn more(&self) {
        let _ = self.pages.try_send(());
    }

    /// The servers to join `room` through, as the space listed it.
    pub fn via(&self, room: &str) -> Vec<OwnedServerName> {
        let Ok(room) = OwnedRoomId::try_from(room) else {
            return Vec::new();
        };
        self.via
            .lock()
            .ok()
            .and_then(|via| via.get(&room).cloned())
            .unwrap_or_default()
    }
}
