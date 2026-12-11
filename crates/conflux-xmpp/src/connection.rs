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

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_util::{Stream, StreamExt as _};
use tokio_xmpp::connect::ServerConnector;
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::parsers::stream_features::StreamFeatures;
use tokio_xmpp::stanzastream::{
    Event as StreamEvent, StanzaStage, StanzaState, StanzaStream, StreamEvent as Change,
};
use tokio_xmpp::{Event, Stanza};

/// Stanzas queued in each direction before the other side has to wait.
const QUEUE_DEPTH: usize = 16;

pub struct Connection {
    stream: StanzaStream,
    /// The bound JID and features of the current stream, which a resumed
    /// stream keeps.
    online: Option<(Jid, StreamFeatures)>,
}

impl Connection {
    pub fn new<C: ServerConnector>(jid: BareJid, password: String, connector: C) -> Self {
        Self {
            stream: StanzaStream::new_c2s(
                connector,
                jid.into(),
                password,
                Default::default(),
                QUEUE_DEPTH,
            ),
            online: None,
        }
    }

    /// Sends a stanza, giving it an id if it has none, and returns once it
    /// is written to the transport.
    pub async fn send_stanza(&mut self, mut stanza: Stanza) -> io::Result<()> {
        ensure_id(&mut stanza);
        let mut token = self.stream.send(Box::new(stanza)).await;
        match token.wait_for(StanzaStage::Sent).await {
            Some(StanzaState::Sent { .. } | StanzaState::Acked { .. }) => Ok(()),
            Some(StanzaState::Failed { error }) => Err(error.into_io_error()),
            Some(StanzaState::Queued) | Some(StanzaState::Dropped) | None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the stream closed before the stanza was sent",
            )),
        }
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
            let Some(event) = ready!(self.stream.poll_next_unpin(cx)) else {
                return Poll::Ready(None);
            };
            let event = match event {
                StreamEvent::Stanza(stanza) => Event::Stanza(stanza),
                StreamEvent::Stream(Change::Reset {
                    bound_jid,
                    features,
                }) => {
                    self.online = Some((bound_jid.clone(), features.clone()));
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
