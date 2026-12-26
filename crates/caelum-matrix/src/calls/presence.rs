// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What calls through media servers need of homeservers: who says they are in
//! the call of a room, saying so for this device for as long as it is there,
//! tokens for media servers, and telling other devices keys.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use caelum_core::now_ms;
use caelum_core::rt;
use futures_util::StreamExt as _;
use futures_util::stream::SelectAll;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::deserialized_responses::{EncryptionInfo, RawAnySyncOrStrippedState};
use matrix_sdk::ruma::api::client::delayed_events::update_delayed_event::{
    UpdateAction, msc4140_v1, msc4140_v2,
};
use matrix_sdk::ruma::api::client::delayed_events::{DelayParameters, delayed_state_event};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{DeviceId, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, HttpError, Room};
use matrix_sdk_base::sticky::StickyEvent;
use matrix_sdk_crypto::CollectStrategy;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;

use super::rtc::{self, Found, KEYS, KEYS_STABLE, MEMBERSHIP_LASTS, Member, Told, Transport};
use super::{between_two, others};
use crate::error::SdkResult as _;

pub(super) const MEMBER: &str = "org.matrix.msc3401.call.member";
pub(super) const MEMBER_STABLE: &str = "m.call.member";
/// The same as sticky events have it.
pub(super) const STICKY_MEMBER: [&str; 2] = ["m.rtc.member", "org.matrix.msc4143.rtc.member"];

/// After how long without a sign of life the homeserver says that this
/// device left, and how often it gives one. The first has to be long enough
/// to go from one network to another, as a call between two is over for the
/// other side then.
const GONE_AFTER: Duration = Duration::from_secs(20);
const SIGN_OF_LIFE: Duration = Duration::from_secs(5);
/// How soon to give another one that did not get through.
const SIGN_AGAIN: Duration = Duration::from_secs(1);
/// How long one sign of life may take.
const SIGN_TIMEOUT: Duration = Duration::from_secs(4);
/// How often to say anew how long this device may be in the call.
const RENEW: i64 = 60 * 60 * 1000;
/// How long a media server's token may take.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(20);

/// Who says they are in the call of a room.
pub(super) async fn members(room: &Room) -> Vec<Member> {
    #[derive(Deserialize)]
    struct Envelope {
        sender: OwnedUserId,
        content: Value,
        origin_server_ts: i64,
    }
    let events = match room.get_state_events(StateEventType::CallMember).await {
        Ok(events) => events,
        Err(e) => {
            log::warn!("call: who is in it: {e}");
            return Vec::new();
        }
    };
    let in_state = events.into_iter().filter_map(|event| {
        let RawAnySyncOrStrippedState::Sync(raw) = event else {
            return None;
        };
        let event = raw.deserialize_as_unchecked::<Envelope>().ok()?;
        Member::read(&event.content, &event.sender, event.origin_server_ts)
    });
    let sticky = room.sticky_events().live().into_iter().filter(is_member);
    let sticky = sticky.filter_map(|one| {
        let event = one.raw().deserialize_as_unchecked::<Envelope>().ok()?;
        let until = i64::from(one.expires_at.0);
        Member::read_sticky(&event.content, &event.sender, event.origin_server_ts, until)
    });
    let mut found: Vec<Member> = Vec::new();
    for mut member in in_state.chain(sticky) {
        member.name = member.user.localpart().to_owned();
        if let Ok(Some(known)) = room.get_member_no_sync(&member.user).await {
            if *known.membership() != MembershipState::Join {
                continue;
            }
            member.name = known.name().to_owned();
            member.avatar = known.avatar_url().map(ToString::to_string);
        }
        // Some rooms let state be kept under two names, and who uses sticky
        // events may have used state before.
        let same =
            |other: &&mut Member| (&other.user, &other.device) == (&member.user, &member.device);
        match found.iter_mut().find(same) {
            Some(other) if (other.sticky, other.since) < (member.sticky, member.since) => {
                *other = member;
            }
            Some(_) => {}
            None => found.push(member),
        }
    }
    found
}

fn is_member(event: &StickyEvent) -> bool {
    STICKY_MEMBER.contains(&event.key.event_type.to_string().as_str())
}

/// Says in which room the sticky events that tell of calls change, for as long
/// as someone listens.
pub(super) async fn watch(client: Client, changed: impl Fn(OwnedRoomId) -> bool) {
    let mut updates = client.subscribe_to_all_room_updates();
    let mut watched = HashSet::new();
    let mut changes = SelectAll::new();
    let rooms: Vec<Room> = client.joined_rooms();
    let mut new: Vec<OwnedRoomId> = rooms.iter().map(|r| r.room_id().to_owned()).collect();
    loop {
        for id in new.drain(..) {
            if watched.contains(&id) {
                continue;
            }
            let Some(room) = client.get_room(&id) else {
                continue;
            };
            let sticky = room.sticky_events();
            let listening = sticky.subscribe();
            // What came before that.
            if sticky.live().iter().any(is_member) && !changed(id.clone()) {
                return;
            }
            watched.insert(id.clone());
            changes.push(Box::pin(futures_util::stream::unfold(
                (id, listening),
                |(id, mut listening)| async move {
                    loop {
                        let of_use = match listening.recv().await {
                            Ok(update) => {
                                let there = update.added.iter().chain(&update.updated);
                                let gone = update.removed.iter().map(|gone| &gone.key);
                                let mut keys = there.map(|event| &event.key).chain(gone);
                                keys.any(|key| {
                                    STICKY_MEMBER.contains(&key.event_type.to_string().as_str())
                                })
                            }
                            Err(RecvError::Lagged(_)) => true,
                            Err(RecvError::Closed) => return None,
                        };
                        if of_use {
                            return Some((id.clone(), (id, listening)));
                        }
                    }
                },
            )));
        }
        tokio::select! {
            Some(id) = changes.next() => {
                if !changed(id) {
                    return;
                }
            }
            update = updates.recv() => match update {
                Ok(update) => new.extend(update.joined.into_keys()),
                Err(RecvError::Lagged(_)) => {
                    let rooms = client.joined_rooms();
                    new.extend(rooms.iter().map(|room| room.room_id().to_owned()));
                }
                Err(RecvError::Closed) => return,
            },
        }
    }
}

/// What there is for a call in a room.
pub(super) async fn find(room: &Room) -> Result<Found> {
    let client = room.client();
    let own = room.own_user_id();
    let transport = async {
        let mut offered = client.discover_rtc_transports().await.unwrap_or_else(|e| {
            log::info!("call: no word of a media server: {e}");
            None
        });
        if offered.as_ref().is_some_and(Vec::is_empty) {
            offered = client.well_known_rtc_transports().await.ok();
        }
        let offered: Vec<Value> = (offered.unwrap_or_default().iter())
            .filter_map(|one| serde_json::to_value(one).ok())
            .collect();
        Transport::choose(&offered, own)
    };
    let (transport, others, encryption) =
        futures_util::join!(transport, others(room), room.latest_encryption_state());
    let levels = room.power_levels_or_default().await;
    Ok(Found {
        others: others?.len(),
        two: between_two(room).await,
        direct: room.direct_targets_length() > 0,
        may: levels.user_can_send_state(own, StateEventType::CallMember),
        encrypted: encryption.into_anyhow()?.is_encrypted(),
        transport,
    })
}

/// A token for the call of a room on a media server, and the server's
/// address. `sends` is whether this device sends its own media there.
pub(super) async fn token(
    client: &Client,
    room: &RoomId,
    transport: &Transport,
    sends: bool,
) -> Result<(String, String)> {
    let user = client.user_id().context("no user id")?;
    let device = client.device_id().context("no device id")?;
    let member = rtc::member_id(user, device.as_str());
    if let Some(url) = &transport.url {
        let asked = client.rtc_livekit_get_token(
            url.clone(),
            room.to_owned(),
            rtc::SLOT.to_owned(),
            member.clone(),
            transport.server_name.clone(),
        );
        match asked.await {
            Ok(answer) => return Ok((url.clone(), answer.jwt)),
            // The homeserver does not give out any.
            Err(e) if transport.service.is_some() && unknown(&e) => {}
            Err(e) => return Err(e).into_anyhow(),
        }
    }
    let service = transport.service.as_deref().context("it has no address")?;
    let openid = client
        .account()
        .request_openid_token()
        .await
        .into_anyhow()?;
    let openid = json!({
        "access_token": openid.access_token,
        "token_type": openid.token_type.to_string(),
        "matrix_server_name": openid.matrix_server_name,
        "expires_in": openid.expires_in.as_secs(),
    });
    let (path, body) = if sends {
        let body = json!({ "room": room, "openid_token": openid, "device_id": device });
        ("sfu/get", body)
    } else {
        let body = json!({
            "room_id": room,
            "slot_id": rtc::SLOT,
            "openid_token": openid,
            "member": { "id": member, "claimed_user_id": user, "claimed_device_id": device },
        });
        ("get_token", body)
    };
    let response = client
        .http_client()
        .raw()
        .post(format!("{}/{path}", service.trim_end_matches('/')))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .timeout(TOKEN_TIMEOUT)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        bail!("it answered {status}");
    }
    #[derive(Deserialize)]
    struct Answer {
        url: String,
        jwt: String,
    }
    let answer: Answer = serde_json::from_slice(&response.bytes().await?)?;
    Ok((answer.url, answer.jwt))
}

/// Whether the homeserver does not know what was asked of it.
fn unknown(e: &HttpError) -> bool {
    matches!(
        e.client_api_error_kind(),
        Some(ErrorKind::Unrecognized | ErrorKind::NotFound)
    )
}

/// Tells devices a key, encrypted for each of them.
pub(super) async fn tell_key(
    client: &Client,
    to: &[(OwnedUserId, String)],
    content: &Value,
) -> Result<()> {
    let encryption = client.encryption();
    let mut devices = Vec::new();
    for (user, device) in to {
        let id = <&DeviceId>::from(device.as_str());
        let mut found = encryption.get_device(user, id).await.into_anyhow()?;
        if found.is_none() {
            // Perhaps one that is new.
            encryption.request_user_identity(user).await.into_anyhow()?;
            found = encryption.get_device(user, id).await.into_anyhow()?;
        }
        match found {
            Some(found) => devices.push(found),
            None => log::warn!("call: a device of {user} is not known, so it hears nothing"),
        }
    }
    if devices.is_empty() {
        return Ok(());
    }
    let failed = encryption
        .encrypt_and_send_raw_to_device(
            devices.iter().collect(),
            KEYS,
            Raw::new(content)?.cast_unchecked(),
            CollectStrategy::AllDevices,
        )
        .await
        .into_anyhow()?;
    if failed.len() == devices.len() {
        bail!("no device could be told");
    }
    for (user, _) in failed {
        log::warn!("call: a device of {user} could not be told the key");
    }
    Ok(())
}

/// A key another device told this one, with the room it is for. Only
/// encrypted ones count, and only for the device that sent them.
pub(super) fn told_key(
    raw: &str,
    info: Option<&EncryptionInfo>,
) -> Option<(matrix_sdk::ruma::OwnedRoomId, Told)> {
    #[derive(Deserialize)]
    struct Envelope {
        sender: OwnedUserId,
        #[serde(rename = "type")]
        kind: String,
        content: Value,
    }
    if !raw.contains("encryption_key") {
        return None;
    }
    let event: Envelope = serde_json::from_str(raw).ok()?;
    if event.kind != KEYS && event.kind != KEYS_STABLE {
        return None;
    }
    let info = info.filter(|info| info.sender == event.sender)?;
    let (room, told) = Told::read(&event.content, &event.sender)?;
    let other = |device: &matrix_sdk::ruma::OwnedDeviceId| device.as_str() != told.device;
    if info.sender_device.as_ref().is_some_and(other) {
        log::warn!("call: {} told a key for another device", event.sender);
        return None;
    }
    Some((room, told))
}

/// What says that this device is in the call of a room.
pub(super) struct Presence {
    leave: oneshot::Sender<()>,
    left: oneshot::Receiver<()>,
}

impl Presence {
    /// Says so from now on, once an earlier call in the room is left for
    /// good. `entered` hears of the event that does.
    pub fn enter(
        room: Room,
        transport: Transport,
        video: bool,
        earlier: Option<oneshot::Receiver<()>>,
        entered: impl FnOnce(Result<OwnedEventId>) + rt::MaybeSend + 'static,
    ) -> Self {
        let (leave, leaving) = oneshot::channel();
        let (done, left) = oneshot::channel();
        rt::spawn(async move {
            if let Some(earlier) = earlier {
                let _ = earlier.await;
            }
            Keeper::new(room, transport, video)
                .run(entered, leaving)
                .await;
            let _ = done.send(());
        });
        Self { leave, left }
    }

    /// Says that it is no more. What it returns waits until the homeserver
    /// knows.
    pub fn leave(self) -> oneshot::Receiver<()> {
        let _ = self.leave.send(());
        self.left
    }
}

struct Keeper {
    room: Room,
    key: String,
    device: String,
    transport: Transport,
    video: bool,
    /// The event the homeserver sends unless this device gives a sign of
    /// life.
    leave: Option<String>,
    /// When this device last said how long it may be there.
    said: i64,
}

impl Keeper {
    fn new(room: Room, transport: Transport, video: bool) -> Self {
        let device = (room.client().device_id())
            .map(ToString::to_string)
            .unwrap_or_default();
        Self {
            key: state_key(&room, room.own_user_id(), &device),
            room,
            device,
            transport,
            video,
            leave: None,
            said: 0,
        }
    }

    async fn run(
        mut self,
        entered: impl FnOnce(Result<OwnedEventId>),
        mut leaving: oneshot::Receiver<()>,
    ) {
        // First, so that this device never seems to be there when it is not.
        self.schedule_leave().await;
        let event = self.say(None).await;
        let ok = event.is_ok();
        entered(event);
        if ok {
            let mut pause = SIGN_OF_LIFE;
            loop {
                tokio::select! {
                    _ = &mut leaving => break,
                    () = rt::time::sleep(pause) => {
                        pause = match self.go_on().await {
                            true => SIGN_OF_LIFE,
                            false => SIGN_AGAIN,
                        };
                    }
                }
            }
        }
        self.leave().await;
    }

    async fn say(&mut self, created: Option<i64>) -> Result<OwnedEventId> {
        let now = now_ms();
        let expires = created.map_or(0, |created| now - created) + MEMBERSHIP_LASTS;
        let content = rtc::membership(
            self.room.own_user_id(),
            &self.device,
            &self.transport,
            self.video,
            created,
            expires,
        );
        let sent = self.room.send_state_event_raw(MEMBER, &self.key, content);
        let sent = sent.await.into_anyhow()?;
        self.said = now;
        Ok(sent.event_id)
    }

    /// Gives a sign of life, and says whether it got through.
    async fn go_on(&mut self) -> bool {
        let (mut there, mut through) = (true, true);
        if let Some(id) = &self.leave {
            match update(&self.room.client(), id, UpdateAction::Restart).await {
                Ok(()) => {}
                // It was sent, as this device could not be heard of.
                Err(e) if unknown(&e) || conflict(&e) => {
                    log::info!("call: the server said that this device left");
                    self.schedule_leave().await;
                    there = false;
                }
                Err(e) => {
                    log::info!("call: no sign of life: {e}");
                    through = false;
                }
            }
        }
        let said = if !there {
            self.say(None).await.map(|_| ())
        } else if now_ms() - self.said >= RENEW {
            let own = members(&self.room).await.into_iter().find(|member| {
                member.user == self.room.own_user_id() && member.device == self.device
            });
            self.say(own.map(|own| own.since)).await.map(|_| ())
        } else {
            Ok(())
        };
        if let Err(e) = said {
            log::warn!("call: saying that this device is still there: {e:#}");
        }
        through
    }

    /// Has the homeserver say that this device left, some time after it
    /// stops giving signs of life. Not every homeserver can.
    async fn schedule_leave(&mut self) {
        self.leave = None;
        let client = self.room.client();
        // Others would send it at once.
        let can = client.unstable_features().await.is_ok_and(|features| {
            features
                .iter()
                .any(|feature| feature.as_str() == "org.matrix.msc4140")
        });
        if !can {
            return;
        }
        let asked = delayed_state_event::msc4140::Request::new_raw(
            self.room.room_id().to_owned(),
            self.key.clone(),
            StateEventType::CallMember,
            DelayParameters::Timeout {
                timeout: GONE_AFTER,
            },
            Raw::from_json_string("{}".to_owned()).expect("this is JSON"),
        );
        match client.send(asked).await {
            Ok(answer) => self.leave = Some(answer.delay_id),
            Err(e) => log::info!("call: the server cannot say when this device leaves: {e}"),
        }
    }

    async fn leave(&mut self) {
        if let Some(id) = self.leave.take() {
            match update(&self.room.client(), &id, UpdateAction::Send).await {
                Ok(()) => return,
                Err(e) => log::info!("call: leaving: {e}"),
            }
        }
        let left = (self.room)
            .send_state_event_raw(MEMBER, &self.key, json!({}))
            .await;
        if let Err(e) = left {
            log::warn!("call: leaving: {e}");
        }
    }
}

async fn update(client: &Client, id: &str, action: UpdateAction) -> Result<(), HttpError> {
    let config = || RequestConfig::new().disable_retry().timeout(SIGN_TIMEOUT);
    let asked = msc4140_v2::Request::new(id.to_owned(), action.clone());
    match client.send(asked).with_request_config(config()).await {
        // Servers from before the action was in the path.
        Err(e) if matches!(e.client_api_error_kind(), Some(ErrorKind::Unrecognized)) => {}
        done => return done.map(|_| ()),
    }
    let asked = msc4140_v1::Request::new(id.to_owned(), action);
    let done = client.send(asked).with_request_config(config()).await;
    done.map(|_| ())
}

/// Whether the event was sent or given up already.
fn conflict(e: &HttpError) -> bool {
    e.as_client_api_error()
        .is_some_and(|e| e.status_code.as_u16() == 409)
}

/// Where a device's word is kept in a room's state. Rooms let everybody
/// write only what does not begin with somebody's name, except those made for
/// more.
fn state_key(room: &Room, user: &UserId, device: &str) -> String {
    let version = room.version().map(|version| version.to_string());
    let owned = version.is_some_and(|version| {
        version.starts_with("org.matrix.msc3757") || version.starts_with("org.matrix.msc3779")
    });
    let start = if owned { "" } else { "_" };
    format!("{start}{user}_{device}_m.call")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_encrypted_keys_of_the_sender_count() {
        let event = json!({
            "type": KEYS,
            "sender": "@ann:example.org",
            "content": {
                "room_id": "!room:example.org",
                "member_id": "@ann:example.org:PHONE",
                "media_key": { "index": 3, "key": "AAECAw==" },
                "member": { "claimed_device_id": "PHONE" },
            },
        });
        assert!(told_key(&event.to_string(), None).is_none());
        let info = |user: &str, device: &str| -> EncryptionInfo {
            serde_json::from_value(json!({
                "sender": user,
                "sender_device": device,
                "algorithm_info": { "OlmV1Curve25519AesSha2": {
                    "curve25519_public_key_base64": "",
                }},
                "verification_state": { "Unverified": "UnsignedDevice" },
            }))
            .unwrap()
        };
        let read = |info: EncryptionInfo| told_key(&event.to_string(), Some(&info));
        assert!(read(info("@bob:example.org", "PHONE")).is_none());
        assert!(read(info("@ann:example.org", "LAPTOP")).is_none());
        let (room, told) = read(info("@ann:example.org", "PHONE")).unwrap();
        assert_eq!(room, "!room:example.org");
        assert_eq!((told.index, &told.key[..]), (3, &[0, 1, 2, 3][..]));
    }
}
