//! Voice and video calls, as the backends and the UI tell each other about
//! them. A backend carries only what the two sides agree on; the sound and
//! the pictures are `anemo-call`'s, which the UI runs.

use std::fmt;

use crate::model::{ConversationId, Notification};
use crate::tags::call_thread;

/// A call's id: the protocol's own, which the other side knows too.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CallId(pub String);

impl CallId {
    /// One nobody can guess.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 16];
        // Without randomness no connection could be encrypted either.
        getrandom::fill(&mut bytes).expect("the system has no randomness");
        Self(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A server that helps the two sides of a call find each other, or passes
/// their packets on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IceServer {
    /// `stun:`, `turn:` and `turns:` addresses.
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

/// An address one side of a call may be reached at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceCandidate {
    /// As in SDP, from `candidate:` on.
    pub candidate: String,
    /// The track it is for, by its name in the SDP, and by its place there.
    pub mid: Option<String>,
    pub line: Option<u32>,
}

/// Which half of an agreement a session description is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

/// What one side of a call can send and receive, and how to reach it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallDescription {
    pub kind: SdpKind,
    pub sdp: String,
}

/// Why a call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallEnd {
    /// One side hung up.
    HungUp,
    /// The caller gave up before anyone answered.
    Missed,
    Declined,
    /// They are in another call.
    Busy,
    /// Nobody answered in time.
    NoAnswer,
    /// Another of the user's devices answered or declined.
    Elsewhere,
    /// Why it does not work, for the user.
    Failed(String),
}

/// Someone who calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingCall {
    pub call: CallId,
    pub conversation: ConversationId,
    /// The caller's name.
    pub from: String,
    pub video: bool,
    /// Everyone in the conversation is called.
    pub group: bool,
    /// Both called each other at once: this one takes the place of the
    /// user's own, so they already want it.
    pub replaces: Option<CallId>,
}

impl IncomingCall {
    /// Says who calls, for as long as it rings. `avatar` is the
    /// conversation's picture.
    pub fn notification(&self, avatar: Option<String>) -> Notification {
        let kind = match self.video {
            true => "Video call",
            false => "Voice call",
        };
        let conversation = self.conversation.clone();
        let mut told = Notification::new(conversation, self.from.clone(), None, kind, false)
            .with_avatar(avatar)
            .open_only();
        told.call = true;
        // The device rings.
        told.sound = false;
        told.thread = Some(call_thread(&self.call));
        told
    }

    /// Says that it rang for nothing. `name` is the conversation's.
    pub fn missed(&self, name: Option<String>) -> Notification {
        let missed = match self.video {
            true => "Missed video call",
            false => "Missed call",
        };
        let sender = self.group.then(|| self.from.clone());
        let title = name.unwrap_or_else(|| self.from.clone());
        Notification::new(self.conversation.clone(), title, sender, missed, false).open_only()
    }
}

/// Someone in a group call, by one of their devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallMember {
    /// What media servers call the device.
    pub identities: Vec<String>,
    pub address: String,
    pub name: String,
    /// Their picture, as for [`crate::Conversation::avatar`].
    pub avatar: Option<String>,
    /// It is this device.
    pub own: bool,
}

/// A server a group call's sound and pictures go through (LiveKit). Each
/// member may send to another one, and receives from all of them.
#[derive(Clone, PartialEq, Eq)]
pub struct MediaRoom {
    /// Tells it from others on the same server.
    pub id: String,
    pub url: String,
    /// Lets this device in.
    pub token: String,
    /// This device sends to it.
    pub sends: bool,
    /// The media is encrypted with keys the server does not have
    /// ([`CallKey`]), and nothing goes out before there is an own one.
    pub encrypted: bool,
}

impl fmt::Debug for MediaRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaRoom")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// What the media of one member's device is encrypted with from now on.
#[derive(Clone, PartialEq, Eq)]
pub struct CallKey {
    /// One of [`CallMember::identities`].
    pub identity: String,
    /// It is what this device encrypts with.
    pub own: bool,
    pub index: u8,
    pub key: Vec<u8>,
}

impl fmt::Debug for CallKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallKey")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}
