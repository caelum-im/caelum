//! Spaces: the groups of rooms the user joined, which the room list can
//! show one at a time, and the rooms a space lists, joined or not.
use std::sync::Arc;

use conflux_core::rt::JoinHandle;
use conflux_core::{BackendEvent, ConversationId, EventSink, Space, SpaceChild};
use futures_util::StreamExt as _;
use matrix_sdk::RoomState;
use matrix_sdk::ruma::room::RoomType;
use matrix_sdk::ruma::{OwnedRoomId, OwnedServerName};
use matrix_sdk_ui::spaces::room_list::SpaceRoomListPaginationState;
use matrix_sdk_ui::spaces::{SpaceFilter, SpaceRoom, SpaceService};
use tokio::sync::mpsc;

/// The spaces to filter the room list by.
pub fn spaces(filters: &[SpaceFilter]) -> Vec<Space> {
    filters
        .iter()
        .map(|filter| Space {
            id: ConversationId(filter.space_room.room_id.to_string()),
            name: filter.space_room.display_name.clone(),
            avatar: filter.space_room.avatar_url.as_ref().map(|u| u.to_string()),
            level: filter.level,
            rooms: filter
                .descendants
                .iter()
                .map(|id| ConversationId(id.to_string()))
                .collect(),
        })
        .collect()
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
        let task = conflux_core::rt::spawn(async move {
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
                if !events.send(BackendEvent::SpaceRooms {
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
