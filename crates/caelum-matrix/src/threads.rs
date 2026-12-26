// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Room thread directory and unread counts. The SDK maintains receipts
//! separately for each thread, even when no timeline is open.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use caelum_core::{Conversation, ConversationId, EventSink};
use caelum_core::{TimelineEvent, rt::JoinHandle};
use futures_util::{
    FutureExt as _, StreamExt as _,
    stream::{self, BoxStream, SelectAll},
};
use matrix_sdk::{
    Client, Room,
    ruma::{OwnedEventId, OwnedRoomId, RoomId},
};
use matrix_sdk_ui::timeline::Timeline;
use matrix_sdk_ui::timeline::thread_list_service::{ThreadListPaginationState, ThreadListService};
use tokio::sync::mpsc;

use crate::convert;
use crate::error::SdkResult as _;

pub struct List {
    pub conversation: ConversationId,
    pages: mpsc::Sender<()>,
    task: JoinHandle<()>,
}

impl Drop for List {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl List {
    pub fn start(room: Room, events: EventSink) -> Self {
        let conversation = ConversationId(room.room_id().to_string());
        let id = conversation.clone();
        let (pages, mut requests) = mpsc::channel(1);
        let task = caelum_core::rt::spawn(async move {
            let service = ThreadListService::new(room);
            let (_, mut updates) = service.subscribe_to_items_updates();
            loop {
                let error = tokio::select! {
                    Some(()) = requests.recv() => service.paginate().await.err().map(|e| e.to_string()),
                    Some(_) = updates.next() => None,
                    else => break,
                };
                let more = !matches!(
                    service.pagination_state(),
                    ThreadListPaginationState::Idle { end_reached: true }
                );
                let entries = service.items().iter().map(convert::thread_entry).collect();
                if !events.send(TimelineEvent::ThreadList {
                    conversation: id.clone(),
                    entries,
                    more,
                    error,
                }) {
                    break;
                }
            }
        });
        let list = Self {
            conversation,
            pages,
            task,
        };
        list.more();
        list
    }

    pub fn more(&self) {
        let _ = self.pages.try_send(());
    }
}

/// How long after a change in a thread the SDK has had the user follow it,
/// if it does.
const FOLLOW_DELAY: Duration = Duration::from_secs(2);

/// Tells the UI whether the user follows the thread `root` starts. The SDK
/// has them follow one they wrote in or were mentioned in, without saying
/// so: whether they do is read again when `timeline`, the thread's, changes.
/// Says nothing where the server does not keep that.
pub fn watch_followed(
    room: Room,
    timeline: Arc<Timeline>,
    root: OwnedEventId,
    events: EventSink,
) -> JoinHandle<()> {
    caelum_core::rt::spawn(async move {
        match room.client().enabled_thread_subscriptions().await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return log::warn!("thread subscriptions: {e}"),
        }
        let (_, mut changes) = timeline.subscribe().await;
        loop {
            match room.load_or_fetch_thread_subscription(&root).await {
                Ok(subscription) => {
                    let sent = events.send(TimelineEvent::ThreadFollowed {
                        conversation: ConversationId(room.room_id().to_string()),
                        root: root.to_string(),
                        followed: subscription.is_some(),
                    });
                    if !sent {
                        break;
                    }
                }
                Err(e) => log::warn!("subscription to {root}: {e}"),
            }
            if changes.next().await.is_none() {
                break;
            }
            caelum_core::rt::time::sleep(FOLLOW_DELAY).await;
            while changes.next().now_or_never().flatten().is_some() {}
        }
    })
}

/// Has the replies in a thread notify the user, or no longer.
pub async fn set_followed(room: &Room, root: &str, follow: bool) -> anyhow::Result<()> {
    let root = OwnedEventId::try_from(root)?;
    if follow {
        room.subscribe_thread(root, None).await.into_anyhow()?;
    } else {
        room.unsubscribe_thread(root).await.into_anyhow()?;
    }
    Ok(())
}

type Key = (OwnedRoomId, OwnedEventId);
type Change = (Key, u64);
const INDEX: &[u8] = b"anemo.unread_threads";

#[derive(Default)]
pub struct Unread {
    counts: HashMap<OwnedRoomId, HashMap<String, u64>>,
    watched: HashSet<Key>,
    pub changes: SelectAll<BoxStream<'static, Change>>,
}

impl Unread {
    // Only the IDs of unread threads need remembering between syncs.
    // The encrypted SDK store itself supplies the counts.
    pub async fn restore(client: &Client) -> Self {
        let mut unread = Self::default();
        if let Ok(Some(bytes)) = client.state_store().get_custom_value(INDEX).await
            && let Ok(keys) = serde_json::from_slice::<Vec<Key>>(&bytes)
        {
            for (room, root) in keys {
                unread.watch(client, &room, root).await;
            }
        }
        // Drain each subscription's initial snapshot before publishing the
        // first room list, without rewriting a partial index on every row.
        for _ in 0..unread.watched.len() {
            if let Some(change) = unread.changes.next().await {
                unread.update(change);
            }
        }
        unread
    }

    pub async fn watch(&mut self, client: &Client, room: &RoomId, root: OwnedEventId) {
        let key = (room.to_owned(), root);
        if self.watched.contains(&key) {
            return;
        }
        let Some(cache) = client.event_cache() else {
            return;
        };
        let Ok((thread, _)) = cache.thread(room, &key.1).await else {
            return;
        };
        let Ok(mut info) = thread.subscribe_to_thread_info().await else {
            return;
        };
        self.watched.insert(key.clone());
        let first = info.next_now().await;
        self.changes.push(
            stream::iter([first])
                .chain(info)
                .map(move |info| {
                    // Initial sync can put the root in the thread cache too.
                    // The room already counts it. Only replies belong here.
                    (
                        key.clone(),
                        reply_count(info.read_receipts.num_unread, info.number_of_replies),
                    )
                })
                .boxed(),
        );
    }

    fn update(&mut self, ((room, root), count): Change) -> u64 {
        let counts = self.counts.entry(room).or_default();
        if count == 0 {
            counts.remove(root.as_str())
        } else {
            counts.insert(root.to_string(), count)
        }
        .unwrap_or_default()
    }

    pub async fn apply(&mut self, client: &Client, change: Change) -> bool {
        let count = change.1;
        let previous = self.update(change);
        if (previous == 0) != (count == 0) {
            let keys: Vec<_> = self
                .counts
                .iter()
                .flat_map(|(room, counts)| counts.keys().map(move |root| (room, root)))
                .collect();
            if let Ok(bytes) = serde_json::to_vec(&keys)
                && let Err(e) = client
                    .state_store()
                    .set_custom_value_no_read(INDEX, bytes)
                    .await
            {
                log::warn!("saving unread thread IDs: {e}");
            }
        }
        previous != count
    }

    pub fn include(&self, room: &RoomId, conversation: &mut Conversation) {
        if let Some(counts) = self.counts.get(room) {
            conversation.thread_unread.clone_from(counts);
            conversation.unread += counts.values().sum::<u64>();
        }
    }
}

fn reply_count(unread: u64, replies: u32) -> u64 {
    unread.min(u64::from(replies))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unread_replies_are_added_to_the_room() {
        assert_eq!(reply_count(2, 1), 1);
        assert_eq!(reply_count(1, 4), 1);
        assert_eq!(reply_count(0, 4), 0);
        let mut unread = Unread::default();
        let room = matrix_sdk::ruma::room_id!("!room:example.org");
        let key = |id: &str| (room.to_owned(), OwnedEventId::try_from(id).unwrap());
        unread.update((key("$a"), 2));
        unread.update((key("$b"), 1));
        unread.update((key("$a"), 2));
        unread.update((key("$b"), 0));
        let mut c = Conversation::new(
            room.to_string(),
            "Room",
            caelum_core::ConversationKind::Group,
        );
        c.unread = 3;
        unread.include(room, &mut c);
        assert_eq!(c.unread, 5);
        assert_eq!(c.thread_unread.len(), 1);
    }
}
