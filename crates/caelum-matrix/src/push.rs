// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Push notifications through UnifiedPush. The pusher has the homeserver
//! send what notifies to a Matrix push gateway, which passes it on to this
//! device's UnifiedPush endpoint; the push then wakes the app, which fetches
//! the event it names and notifies it. Pushes carry only the event's ID
//! (`event_id_only`), so no message content passes through the gateway.
//!
//! In the browser the gateway is caelum-push, which encrypts and signs each
//! push as browsers want them (Web Push).

use crate::error::SdkResult as _;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use caelum_core::{PushEndpoint, PushKeys};
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::api::client::push::{PusherIds, PusherInit, PusherKind};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::push::{HttpPusherData, PushFormat};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, OwnedUserId};
use matrix_sdk::{Client, Room};
use serde::Deserialize;

use crate::notify;

/// The app ID of the pushers Anemo sets: its Android application ID, or
/// the web app's.
const APP_ID: &str = if cfg!(target_family = "wasm") {
    "im.caelum.anemo.web"
} else {
    "im.caelum.anemo"
};
/// Where a Matrix push gateway listens, on the push server's own host when
/// it has one.
const GATEWAY_PATH: &str = "/_matrix/push/v1/notify";
/// UnifiedPush's public Matrix gateway, for push servers without their own.
const DEFAULT_GATEWAY: &str = "https://matrix.gateway.unifiedpush.org/_matrix/push/v1/notify";
/// A file in the account's directory naming the pushkey of the pusher set
/// last, to remove it once that changes.
const PUSHKEY_FILE: &str = "pusher";
/// The same for the pusher the web app set under its former app ID, which
/// would push everything a second time.
#[cfg(target_family = "wasm")]
const FORMER: (&str, &str) = ("pushkey", "im.anemo.web");
/// How often to look again for an event a push named that this device
/// cannot read yet, as the sync may still be bringing its room or its key.
const FETCH_ATTEMPTS: u32 = 5;
const FETCH_RETRY: Duration = Duration::from_secs(2);

/// Sets the pusher for `endpoint`, replacing any earlier one of this
/// device's, or removes it with `None`.
pub async fn set_pusher(
    client: &Client,
    account_dir: &Path,
    endpoint: Option<PushEndpoint>,
) -> Result<()> {
    let file = account_dir.join(PUSHKEY_FILE);
    let previous = caelum_core::fs::read_to_string(&file)
        .ok()
        .filter(|p| !p.is_empty());
    let mut pushkey = None;
    if let Some(endpoint) = endpoint {
        let (key, mut data) = match (endpoint.gateway, endpoint.keys) {
            (Some(gateway), Some(keys)) => web_push(gateway, endpoint.url, keys),
            _ => {
                let gateway = gateway(client, &endpoint.url).await;
                (endpoint.url, HttpPusherData::new(gateway))
            }
        };
        log::info!("pushing through the gateway {}", data.url);
        data.format = Some(PushFormat::EventIdOnly);
        let pusher = PusherInit {
            ids: PusherIds::new(key.clone(), APP_ID.to_owned()),
            kind: PusherKind::Http(data),
            app_display_name: "Anemo".to_owned(),
            device_display_name: crate::DEVICE_NAME.to_owned(),
            profile_tag: None,
            lang: "en".to_owned(),
        };
        // Not appended: a pusher for another account on this endpoint goes.
        client
            .pusher()
            .set(pusher.into(), false)
            .await
            .into_anyhow()
            .context("setting the pusher")?;
        caelum_core::fs::write(&file, &key).context("saving the pusher")?;
        pushkey = Some(key);
    }
    if let Some(previous) = previous.filter(|p| Some(p) != pushkey.as_ref()) {
        client
            .pusher()
            .delete(PusherIds::new(previous, APP_ID.to_owned()))
            .await
            .into_anyhow()
            .context("removing the earlier pusher")?;
        if pushkey.is_none() {
            let _ = caelum_core::fs::remove_file(&file);
        }
    }
    #[cfg(target_family = "wasm")]
    remove_former_pusher(client, account_dir).await?;
    Ok(())
}

/// Removes the pusher set under the former app ID, once.
#[cfg(target_family = "wasm")]
async fn remove_former_pusher(client: &Client, account_dir: &Path) -> Result<()> {
    let (file, app_id) = FORMER;
    let file = account_dir.join(file);
    let Ok(pushkey) = caelum_core::fs::read_to_string(&file) else {
        return Ok(());
    };
    if !pushkey.is_empty() {
        client
            .pusher()
            .delete(PusherIds::new(pushkey, app_id.to_owned()))
            .await
            .into_anyhow()
            .context("removing the pusher of the former app ID")?;
    }
    let _ = caelum_core::fs::remove_file(&file);
    Ok(())
}

/// The pushkey and data of a pusher for a browser: all a gateway needs to
/// send it Web Push messages, laid out as in Sygnal.
fn web_push(gateway: String, endpoint: String, keys: PushKeys) -> (String, HttpPusherData) {
    let mut data = HttpPusherData::new(gateway);
    data.data.insert("endpoint".into(), endpoint.into());
    data.data.insert("auth".into(), keys.auth.into());
    (keys.p256dh, data)
}

/// The Matrix gateway for an endpoint: the push server's own, if it says it
/// has one, or UnifiedPush's.
async fn gateway(client: &Client, endpoint: &str) -> String {
    #[derive(Deserialize)]
    struct Discovery {
        unifiedpush: Gateway,
    }
    #[derive(Deserialize)]
    struct Gateway {
        gateway: String,
    }
    let Some(own) = origin(endpoint).map(|o| format!("{o}{GATEWAY_PATH}")) else {
        return DEFAULT_GATEWAY.to_owned();
    };
    let answer = async {
        let response = client
            .http_client()
            .raw()
            .get(&own)
            .timeout(Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?;
        anyhow::Ok(serde_json::from_slice::<Discovery>(
            &response.bytes().await?,
        )?)
    };
    match answer.await {
        Ok(d) if d.unifiedpush.gateway == "matrix" => own,
        Ok(_) => DEFAULT_GATEWAY.to_owned(),
        Err(e) => {
            log::info!("{own} is no Matrix gateway ({e:#}); using UnifiedPush's");
            DEFAULT_GATEWAY.to_owned()
        }
    }
}

/// `https://host:port` of a URL.
fn origin(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")? + 3;
    let rest = &url[scheme_end..];
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    (host_end > 0 && url.starts_with("http")).then(|| &url[..scheme_end + host_end])
}

/// The room and event a push from a Matrix gateway names, if any: pushes
/// that only update the unread count name none.
pub fn pushed_event(content: &[u8]) -> Option<(OwnedRoomId, OwnedEventId)> {
    #[derive(Deserialize)]
    struct Push {
        notification: Named,
    }
    #[derive(Deserialize)]
    struct Named {
        room_id: Option<OwnedRoomId>,
        event_id: Option<OwnedEventId>,
    }
    let push: Push = serde_json::from_slice(content).ok()?;
    Some((push.notification.room_id?, push.notification.event_id?))
}

/// Events already notified, so that a push and the sync do not both notify
/// one.
#[derive(Clone, Default)]
pub struct Notified(Arc<Mutex<VecDeque<OwnedEventId>>>);

impl Notified {
    /// Records the event, and says whether it was new.
    pub fn first_time(&self, event: &EventId) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if seen.iter().any(|e| e == event) {
            return false;
        }
        if seen.len() == 256 {
            seen.pop_front();
        }
        seen.push_back(event.to_owned());
        true
    }
}

/// Fetches the event a push named, or one that synced without its key, and
/// notifies it, whatever its age: the push rules say that it notifies. The
/// room or the key to read the event may still be on its way in the sync, so
/// this waits for them a little.
pub async fn notify_pushed(
    client: Client,
    room_id: OwnedRoomId,
    event_id: OwnedEventId,
    own: OwnedUserId,
    notified: Notified,
    notifier: notify::Notifier,
) {
    for attempt in 1..=FETCH_ATTEMPTS {
        let last = attempt == FETCH_ATTEMPTS;
        let Some(room) = client.get_room(&room_id) else {
            if last {
                log::warn!("pushed event in unknown room {room_id}");
                return;
            }
            caelum_core::rt::time::sleep(FETCH_RETRY).await;
            continue;
        };
        let event = match room.event(&event_id, None).await {
            Ok(event) => event,
            Err(e) => {
                log::warn!("fetching the pushed event: {e}");
                if last {
                    return;
                }
                caelum_core::rt::time::sleep(FETCH_RETRY).await;
                continue;
            }
        };
        if encrypted(&event) && !last {
            caelum_core::rt::time::sleep(FETCH_RETRY).await;
            continue;
        }
        // Without the push rules at hand, the push itself says it notifies.
        let actions = event.push_actions().unwrap_or_default();
        if !actions.is_empty() && !actions.iter().any(|a| a.should_notify()) {
            return;
        }
        let told = notify::Told::by(actions);
        let described = notify::describe_event(event.raw(), told, &room, &own, i64::MIN).await;
        if let Some(notification) = described
            && notified.first_time(&event_id)
        {
            notifier.send(&client, notification);
        }
        return;
    }
}

/// The event as this device can read it: one still encrypted is fetched
/// again a few times, as the sync may be bringing its key.
pub async fn with_key(room: &Room, id: &EventId, mut event: TimelineEvent) -> TimelineEvent {
    for _ in 1..FETCH_ATTEMPTS {
        if !encrypted(&event) {
            break;
        }
        caelum_core::rt::time::sleep(FETCH_RETRY).await;
        if let Ok(again) = room.event(id, None).await {
            event = again;
        }
    }
    event
}

/// Whether an event is still encrypted: this device lacks its key so far.
pub fn encrypted(event: &TimelineEvent) -> bool {
    is_encrypted(event.raw())
}

pub fn is_encrypted(event: &Raw<AnySyncTimelineEvent>) -> bool {
    matches!(
        event.deserialize(),
        Ok(AnySyncTimelineEvent::MessageLike(
            AnySyncMessageLikeEvent::RoomEncrypted(_)
        ))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_is_looked_for_on_the_endpoints_host() {
        assert_eq!(
            origin("https://push.example.org/UP?up=1"),
            Some("https://push.example.org")
        );
        assert_eq!(
            origin("http://localhost:8090/upAbc"),
            Some("http://localhost:8090")
        );
        assert_eq!(origin("https://example.org"), Some("https://example.org"));
        assert_eq!(origin("example.org/up"), None);
        assert_eq!(origin("ftp://example.org/up"), None);
    }

    #[test]
    fn pushes_name_their_event() {
        let push = br#"{"notification":{"event_id":"$a:example.org","room_id":"!r:example.org",
            "counts":{"unread":1},"devices":[{"app_id":"im.caelum.anemo","pushkey":"https://p/1"}]}}"#;
        let (room, event) = pushed_event(push).unwrap();
        assert_eq!(room.as_str(), "!r:example.org");
        assert_eq!(event.as_str(), "$a:example.org");
        let count_only = br#"{"notification":{"counts":{"unread":0},"devices":[]}}"#;
        assert_eq!(pushed_event(count_only), None);
        assert_eq!(pushed_event(b"not json"), None);
    }

    #[test]
    fn an_event_notifies_once() {
        let notified = Notified::default();
        let event = <&EventId>::try_from("$a:example.org").unwrap();
        assert!(notified.first_time(event));
        assert!(!notified.first_time(event));
    }
}
