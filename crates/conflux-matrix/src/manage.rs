//! Creating group rooms, inviting people, and a room's name and topic.

use anyhow::{Context as _, Result, anyhow, bail};
use conflux_core::{BackendEvent, ConversationDetails, ConversationId};
use matrix_sdk::Room;
use matrix_sdk::ruma::api::client::room::create_room;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::{InitialStateEvent, StateEventType};
use matrix_sdk::ruma::{OwnedUserId, UserId};

use crate::Session;

/// A user ID as the user typed it.
fn user_id(address: &str) -> Result<OwnedUserId> {
    UserId::parse(address.trim())
        .map_err(|_| anyhow!("enter a user ID like @friend:example.org, not {address:?}"))
}

impl Session {
    /// Creates a group room and invites people to it. A private one is
    /// invite-only and encrypted; a public one anyone can join by its ID.
    pub(crate) async fn create_room(
        &mut self,
        name: &str,
        private: bool,
        invite: &[String],
    ) -> Result<()> {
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
        if private {
            request.preset = Some(create_room::v3::RoomPreset::PrivateChat);
            request.initial_state = vec![
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            ];
        } else {
            request.preset = Some(create_room::v3::RoomPreset::PublicChat);
        }
        let room = self
            .client
            .create_room(request)
            .await
            .with_context(|| format!("creating {name}"))?;
        self.ctx
            .events
            .send(BackendEvent::ConversationReady(ConversationId(
                room.room_id().to_string(),
            )));
        Ok(())
    }

    pub(crate) async fn invite(&self, conversation: &ConversationId, address: &str) -> Result<()> {
        let room = self.room(conversation)?;
        let user = user_id(address)?;
        room.invite_user_by_id(&user)
            .await
            .with_context(|| format!("inviting {user}"))
    }

    pub(crate) async fn rename(&self, conversation: &ConversationId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a room needs a name");
        }
        self.room(conversation)?
            .set_name(name.to_owned())
            .await
            .context("renaming the room")?;
        Ok(())
    }

    pub(crate) async fn set_topic(&self, conversation: &ConversationId, topic: &str) -> Result<()> {
        self.room(conversation)?
            .set_room_topic(topic.trim())
            .await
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
        self.ctx
            .events
            .send(BackendEvent::Details(ConversationDetails {
                conversation: ConversationId(room.room_id().to_string()),
                topic: room.topic().filter(|t| !t.trim().is_empty()),
                can_rename: group && levels.user_can_send_state(own, StateEventType::RoomName),
                can_set_topic: levels.user_can_send_state(own, StateEventType::RoomTopic),
                can_invite: group && levels.user_can_invite(own),
                can_remove: false,
            }));
    }
}
