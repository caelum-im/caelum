// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Notifications on their way to the user, which wait a moment for the
//! picture they show.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::rt;
use crate::rt::time::{Instant, timeout};
use crate::{BackendEvent, EventSink, Notification};

/// How long a notification waits for its picture to download. It then shows
/// without one.
const PICTURE_WAIT: Duration = Duration::from_secs(3);
/// Side of the pictures, in pixels: enough for a large icon on a phone with
/// a dense screen.
const PICTURE_SIZE: u32 = 192;

/// Sends an account's notifications in the order they came, each with its
/// picture where that arrives in time. In order, as a conversation's newer
/// notification replaces the one before.
#[derive(Clone)]
pub struct NotificationQueue {
    events: EventSink,
    queue: mpsc::UnboundedSender<Queued>,
    /// How many wait in the queue.
    waiting: Arc<AtomicUsize>,
}

struct Queued {
    notification: Notification,
    picture: Option<oneshot::Receiver<Vec<u8>>>,
    until: Instant,
}

impl NotificationQueue {
    /// Starts the queue, on the runtime this is called in. It ends once
    /// nothing can send to it.
    pub fn start(events: EventSink) -> Self {
        let (queue, mut queued) = mpsc::unbounded_channel::<Queued>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let this = Self {
            events: events.clone(),
            queue,
            waiting: waiting.clone(),
        };
        rt::spawn(async move {
            while let Some(next) = queued.recv().await {
                let mut notification = next.notification;
                if let Some(picture) = next.picture {
                    let left = next.until.saturating_duration_since(Instant::now());
                    if let Ok(Ok(bytes)) = timeout(left, picture).await {
                        notification.picture = round(bytes).await.map(Arc::new);
                    }
                }
                events.send(BackendEvent::Notify(notification));
                waiting.fetch_sub(1, Ordering::AcqRel);
            }
        });
        this
    }

    /// Sends a notification, with the picture file whose content `picture`
    /// brings, if any. Dropping its sender says that there is none after
    /// all.
    pub fn send(&self, notification: Notification, picture: Option<oneshot::Receiver<Vec<u8>>>) {
        if picture.is_none() && self.waiting.load(Ordering::Acquire) == 0 {
            self.events.send(BackendEvent::Notify(notification));
            return;
        }
        self.waiting.fetch_add(1, Ordering::AcqRel);
        let _ = self.queue.send(Queued {
            notification,
            picture,
            until: Instant::now() + PICTURE_WAIT,
        });
    }
}

/// The picture as a notification shows it, or `None` if it cannot be read.
async fn round(bytes: Vec<u8>) -> Option<Vec<u8>> {
    #[cfg(not(target_family = "wasm"))]
    let picture =
        tokio::task::spawn_blocking(move || caelum_image::round_png_now(&bytes, PICTURE_SIZE))
            .await
            .map_err(anyhow::Error::from)
            .flatten();
    #[cfg(target_family = "wasm")]
    let picture = caelum_image::round_png(&bytes, PICTURE_SIZE).await;
    picture
        .inspect_err(|e| log::debug!("a notification's picture: {e:#}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, ConversationId, Protocol};

    const PICTURE: &[u8] = include_bytes!("../../caelum-image/tests/images/two.png");

    fn notification(text: &str) -> Notification {
        Notification::new(ConversationId("room".into()), "Room", None, text, false)
    }

    #[tokio::test]
    async fn notifications_keep_their_order_and_do_not_wait_forever() {
        let (tx, rx) = async_channel::unbounded();
        let queue =
            NotificationQueue::start(EventSink::new(AccountId::generate(Protocol::Xmpp), tx));
        let next = || async {
            match rx.recv().await.unwrap().1 {
                BackendEvent::Notify(n) => (n.text, n.picture.is_some()),
                other => panic!("{other:?}"),
            }
        };

        // Without a picture there is nothing to wait for.
        queue.send(notification("at once"), None);
        assert!(matches!(rx.try_recv(), Ok((_, BackendEvent::Notify(_)))));

        let (picture, first) = oneshot::channel();
        let (never, second) = oneshot::channel::<Vec<u8>>();
        let (broken, third) = oneshot::channel();
        let (failed, fourth) = oneshot::channel::<Vec<u8>>();
        queue.send(notification("picture"), Some(first));
        queue.send(notification("too slow"), Some(second));
        queue.send(notification("broken"), Some(third));
        queue.send(notification("failed"), Some(fourth));
        queue.send(notification("none"), None);
        broken.send(b"no picture".to_vec()).unwrap();
        drop(failed);
        tokio::task::yield_now().await;
        assert!(rx.try_recv().is_err());
        picture.send(PICTURE.to_vec()).unwrap();
        assert_eq!(next().await, ("picture".into(), true));
        assert_eq!(next().await, ("too slow".into(), false));
        assert_eq!(next().await, ("broken".into(), false));
        assert_eq!(next().await, ("failed".into(), false));
        assert_eq!(next().await, ("none".into(), false));
        drop(never);
    }
}
