// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Message retention (MSC1763): how long rooms keep their messages, and
//! hiding the messages that have outlived it, which servers delete in
//! their own time.

use std::collections::HashSet;
use std::sync::Arc;

use caelum_core::{Message, MessageLifetime};
use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::api::client::retention::get_retention_configuration::msc1763;
use matrix_sdk::{Client, Room};
use tokio::sync::{Notify, watch};
use web_time::Duration;

/// How often expired messages are looked for.
const CHECK: Duration = Duration::from_secs(15 * 60);
/// How often a server without retention policies is asked again.
const CHECK_UNSUPPORTED: Duration = Duration::from_secs(6 * 60 * 60);

/// What is known about the server's retention policies.
#[derive(Clone, Default)]
pub(crate) struct Retention {
    /// The server's policies and limits; `None` until known, or where the
    /// server has none (it doesn't implement MSC1763).
    pub(crate) config: Option<Arc<msc1763::Response>>,
    /// The events, by ID, whose room keeps messages for less time than they
    /// have been around.
    pub(crate) expired: Arc<HashSet<String>>,
}

impl Retention {
    /// Leaves out the messages that have expired.
    pub(crate) fn keep_current(&self, messages: &mut Vec<Message>) {
        if !self.expired.is_empty() {
            messages.retain(|m| {
                m.event_id
                    .as_ref()
                    .is_none_or(|id| !self.expired.contains(id))
            });
        }
    }

    /// How long `room` keeps messages, where it limits that.
    pub(crate) fn lifetime(&self, room: &Room) -> Option<MessageLifetime> {
        match &self.config {
            // The server's policy for the room, within its limits.
            Some(config) => {
                let max = room
                    .effective_retention_with_server_config(config)?
                    .max_lifetime()?;
                Some(MessageLifetime {
                    max_ms: millis(max),
                    enforced: true,
                })
            }
            // The room asks for it, and its servers may or may not do so.
            None => Some(MessageLifetime {
                max_ms: millis(room.retention()?.max_lifetime()?),
                enforced: false,
            }),
        }
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Keeps what is known about retention current: asks the server for its
/// policies, then which stored messages have expired, now, every quarter
/// of an hour, and when `check` is notified, as when a room opens. Ends
/// once nothing listens any more.
pub(crate) fn follow(client: Client, check: Arc<Notify>) -> watch::Receiver<Retention> {
    let (tx, rx) = watch::channel(Retention::default());
    caelum_core::rt::spawn(async move {
        loop {
            // A server without policies is asked again only now and then.
            let mut supported = true;
            let wait = match client.retention_configuration().await {
                Ok(Some(config)) => {
                    let config = Arc::new(config);
                    let expired = match client
                        .find_expired_events(MilliSecondsSinceUnixEpoch::now())
                        .await
                    {
                        Ok(ids) => Some(ids.into_iter().map(|id| id.to_string()).collect()),
                        Err(e) => {
                            log::info!("expired messages: {e}");
                            None
                        }
                    };
                    tx.send_modify(|known| {
                        known.config = Some(config);
                        if let Some(expired) = expired {
                            known.expired = Arc::new(expired);
                        }
                    });
                    CHECK
                }
                Ok(None) => {
                    log::debug!("the server has no message retention policies");
                    supported = false;
                    CHECK_UNSUPPORTED
                }
                Err(e) => {
                    log::info!("message retention policies: {e}");
                    CHECK
                }
            };
            if tx.is_closed() {
                return;
            }
            tokio::select! {
                () = caelum_core::rt::time::sleep(wait) => {}
                () = check.notified(), if supported => {}
                () = tx.closed() => return,
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_messages_are_left_out() {
        let message = |id: &str, event_id: Option<&str>| {
            let mut m = Message::text(id, "@ann:example.org", "hi", 0);
            m.event_id = event_id.map(str::to_owned);
            m
        };
        let retention = Retention {
            config: None,
            expired: Arc::new(HashSet::from(["$old".to_owned()])),
        };
        let mut messages = vec![
            message("1", Some("$old")),
            message("2", Some("$new")),
            // Still sending: no event ID yet.
            message("3", None),
        ];
        retention.keep_current(&mut messages);
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["2", "3"]);
    }
}
