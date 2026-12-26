// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The XMPP stream, read and written by the session itself.
//!
//! tokio-xmpp's `Client` (6.0.0) reads its stream in a background worker
//! through a mutex that sending also takes. When the worker finds it taken,
//! it waits without asking to be woken, so after an unlucky send it never
//! reads again: stanzas keep arriving on the socket (and are acknowledged)
//! but never reach the session. The session owns the `StanzaStream` here
//! instead, which needs neither the worker nor the mutex. It gives the
//! same events as `Client`, and `Disconnected` when the connection drops,
//! which `Client` keeps to itself.
//!
//! With stream management, the stream can also be left to the server
//! ([`Connection::hibernate`]) and resumed by a later run of the app from
//! what [`Connection::resumption`] gave (see the patched tokio-xmpp).

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_util::{Stream, StreamExt as _};
use tokio_xmpp::connect::ServerConnector;
use tokio_xmpp::jid::Jid;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stream_error::ReceivedStreamError;
use tokio_xmpp::parsers::stream_features::StreamFeatures;
use tokio_xmpp::stanzastream::{
    Event as StreamEvent, Resumption, StanzaStage, StanzaState, StanzaStream, StreamEvent as Change,
};
use tokio_xmpp::{Event, Sasl2, Stanza};

/// Stanzas queued in each direction before the other side has to wait.
const QUEUE_DEPTH: usize = 16;
/// Events read ahead at most, while a stanza waits to be sent.
const READ_AHEAD: usize = 256;

pub struct Connection {
    stream: StanzaStream,
    /// What came while a stanza waited to be sent, for the session to take
    /// next.
    ahead: VecDeque<StreamEvent>,
    /// The bound JID and features of the current stream, which a resumed
    /// stream keeps.
    online: Option<(Jid, StreamFeatures)>,
    /// The stream's XEP-0198 id, when the server lets it be resumed.
    resumable: Option<String>,
    /// The server supports XEP-0352, as it said when the stream started.
    csi: bool,
    /// Stanzas handed to the session since the stream was reset: the count
    /// a resumption tells the server, so that it sends the rest again.
    inbound: u32,
    /// The server just ended the stream with an error, which was reported
    /// in place of the `Suspended` that follows.
    ended_with_error: bool,
}

/// A stream left to the server, and where it was bound.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedStream {
    pub id: String,
    pub inbound: u32,
    pub bound_jid: String,
    /// Whether the server takes that the client is inactive (XEP-0352).
    #[serde(default)]
    pub csi: bool,
}

impl Connection {
    /// Connects as `jid`, first trying to resume `saved`. Signs in with
    /// `sasl2` where the server offers it.
    pub fn new<C: ServerConnector>(
        jid: Jid,
        password: String,
        sasl2: Sasl2,
        connector: C,
        saved: Option<SavedStream>,
    ) -> Self {
        let csi = saved.as_ref().is_some_and(|s| s.csi);
        let saved = saved.and_then(|s| Some((Jid::new(&s.bound_jid).ok()?, s.id, s.inbound)));
        let resumption = saved.as_ref().map(|(_, id, inbound)| Resumption {
            id: id.clone(),
            inbound: *inbound,
            csi,
        });
        Self {
            stream: StanzaStream::new_c2s_resuming(
                connector,
                jid,
                password,
                Some(sasl2),
                Default::default(),
                QUEUE_DEPTH,
                resumption,
            ),
            ahead: VecDeque::new(),
            online: saved
                .as_ref()
                .map(|(bound, _, _)| (bound.clone(), StreamFeatures::default())),
            csi,
            resumable: saved.as_ref().map(|(_, id, _)| id.clone()),
            inbound: saved.map_or(0, |(_, _, inbound)| inbound),
            ended_with_error: false,
        }
    }

    /// What a later run needs to resume the stream, if it can be.
    pub fn resumption(&self) -> Option<SavedStream> {
        Some(SavedStream {
            id: self.resumable.clone()?,
            inbound: self.inbound,
            bound_jid: self.online.as_ref()?.0.to_string(),
            csi: self.csi,
        })
    }

    /// Leaves a connection that went over a network the device is no longer
    /// in, and resumes the stream over another one.
    pub fn reconnect(&self) {
        self.stream.reconnect();
    }

    /// Asks the server to hold back what is not urgent (XEP-0352), or not.
    pub fn set_inactive(&self, inactive: bool) {
        self.stream.set_inactive(inactive);
    }

    /// Leaves the stream to the server, which keeps the session for
    /// [`Self::resumption`] and wakes the app with pushes meanwhile.
    pub async fn hibernate(self) {
        self.stream.hibernate().await;
    }

    /// Sends a stanza, giving it an id if it has none, and returns once it
    /// is written to the transport.
    ///
    /// When the connection drops first, that is once there is a new one.
    /// `dropped` is called meanwhile, with the error the server ended the
    /// stream with, if it did: the session only takes the event after.
    pub async fn send_stanza(
        &mut self,
        mut stanza: Stanza,
        mut dropped: impl FnMut(Option<&ReceivedStreamError>),
    ) -> io::Result<()> {
        ensure_id(&mut stanza);
        let mut token = self.stream.send(Box::new(stanza)).await;
        let sent = token.wait_for(StanzaStage::Sent);
        let mut sent = std::pin::pin!(sent);
        let state = loop {
            tokio::select! {
                biased;
                state = &mut sent => break state,
                Some(event) = self.stream.next(), if self.ahead.len() < READ_AHEAD => {
                    if let StreamEvent::Stream(change) = &event {
                        match change {
                            // Told with the error.
                            Change::Suspended if self.error_is_last() => {}
                            Change::Suspended => dropped(None),
                            Change::Error(error) => dropped(Some(error)),
                            Change::Reset { .. } | Change::Resumed => {}
                        }
                    }
                    self.ahead.push_back(event);
                }
            }
        };
        match state {
            Some(StanzaState::Sent { .. } | StanzaState::Acked { .. }) => Ok(()),
            Some(StanzaState::Failed { error }) => Err(error.into_io_error()),
            Some(StanzaState::Queued) | Some(StanzaState::Dropped) | None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the stream closed before the stanza was sent",
            )),
        }
    }

    /// Whether the server ending the stream with an error is the last that
    /// is known of the connection.
    fn error_is_last(&self) -> bool {
        let last = self.ahead.iter().rev().find_map(|event| match event {
            StreamEvent::Stream(change) => Some(matches!(change, Change::Error(_))),
            StreamEvent::Stanza(_) => None,
        });
        last.unwrap_or(self.ended_with_error)
    }

    /// Closes the stream cleanly.
    pub async fn send_end(self) {
        self.stream.close().await;
    }
}

impl Stream for Connection {
    type Item = Event;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Option<Event>> {
        loop {
            let event = match self.ahead.pop_front() {
                Some(event) => event,
                None => match ready!(self.stream.poll_next_unpin(cx)) {
                    Some(event) => event,
                    None => return Poll::Ready(None),
                },
            };
            let event = match event {
                StreamEvent::Stanza(stanza) => {
                    self.inbound = self.inbound.wrapping_add(1);
                    Event::Stanza(stanza)
                }
                StreamEvent::Stream(Change::Reset {
                    bound_jid,
                    features,
                    resumable,
                }) => {
                    self.online = Some((bound_jid.clone(), features.clone()));
                    self.resumable = resumable;
                    self.csi = features.others.iter().any(|e| e.is("csi", ns::CSI));
                    self.inbound = 0;
                    self.ended_with_error = false;
                    Event::Online {
                        bound_jid,
                        features,
                        resumed: false,
                    }
                }
                StreamEvent::Stream(Change::Resumed) => match &self.online {
                    Some((bound_jid, features)) => Event::Online {
                        bound_jid: bound_jid.clone(),
                        features: features.clone(),
                        resumed: true,
                    },
                    None => continue,
                },
                // The server ended the stream, and with it the session: it
                // cannot be resumed. After a conflict the stream stays down
                // (see the patched tokio-xmpp).
                StreamEvent::Stream(Change::Error(error)) => {
                    self.resumable = None;
                    self.ended_with_error = true;
                    Event::Disconnected(tokio_xmpp::Error::StreamError(error))
                }
                // Reported with the error.
                StreamEvent::Stream(Change::Suspended) if self.ended_with_error => continue,
                // The connection dropped; the stream may still resume.
                StreamEvent::Stream(Change::Suspended) => {
                    Event::Disconnected(tokio_xmpp::Error::Disconnected)
                }
            };
            return Poll::Ready(Some(event));
        }
    }
}

/// Gives a stanza a random id if it has none, as `Client` does.
fn ensure_id(stanza: &mut Stanza) {
    let random = || {
        let mut bytes = [0u8; 8];
        // Without a random source the stanza goes without an id, which is
        // allowed for messages and presences.
        let _ = getrandom::fill(&mut bytes);
        u64::from_le_bytes(bytes).to_string()
    };
    match stanza {
        // Every IQ this crate sends has an id.
        Stanza::Iq(_) => {}
        Stanza::Message(message) => {
            message
                .id
                .get_or_insert_with(|| tokio_xmpp::parsers::message::Id(random()));
        }
        Stanza::Presence(presence) => {
            presence.id.get_or_insert_with(random);
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio_xmpp::xmlstream::{SmFailed, XmppStreamElement};

    /// ejabberd answers a resumption of a session it no longer has with
    /// `<failed/>` without `h`, which must not break the stream, or each
    /// new connection tries to resume again (see the patched tokio-xmpp).
    #[test]
    fn sm_failed_without_h() {
        let failed = b"<failed xmlns='urn:xmpp:sm:3'><text xml:lang='en' \
            xmlns='urn:ietf:params:xml:ns:xmpp-stanzas'>Previous session not found</text>\
            <item-not-found xmlns='urn:ietf:params:xml:ns:xmpp-stanzas'/></failed>";
        match xso::from_bytes::<XmppStreamElement>(failed) {
            Ok(XmppStreamElement::SmFailed(SmFailed { h: None })) => {}
            other => panic!("{other:?}"),
        }
        match xso::from_bytes::<XmppStreamElement>(b"<failed xmlns='urn:xmpp:sm:3' h='3'/>") {
            Ok(XmppStreamElement::SmFailed(SmFailed { h: Some(3) })) => {}
            other => panic!("{other:?}"),
        }
    }
}
