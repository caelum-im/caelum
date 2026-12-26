// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Voice and video calls, as the backends and the UI tell each other about
//! them. A backend carries only what the two sides agree on; the sound and
//! the pictures are `caelum-call`'s, which the UI runs.

use std::fmt;

use crate::model::{ConversationId, KeyTrust, Notification, format_duration};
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

/// What says that the other side's device is the one this side is connected
/// to, rather than someone in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voucher {
    /// The device's own key, so no server can listen in. This is how far the
    /// user trusts that key.
    Key(KeyTrust),
    /// Only the servers the call was arranged through, which could have put
    /// themselves in between.
    Servers,
}

/// Which half of an agreement a session description is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

/// The stream of a shared screen that goes out beside the camera's pictures,
/// by its name in a [`CallDescription`] of either side. The backends turn it
/// into what their protocol says, and back.
pub const SCREEN_STREAM: &str = "caelum-screen";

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

/// How a call went, as its conversation keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallRecord {
    pub video: bool,
    pub outcome: CallOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CallOutcome {
    /// It rings, or nobody said what became of it.
    Unknown,
    /// Someone took it. How long they talked, in milliseconds, once it is
    /// over and if both ends of it are known.
    Taken {
        lasted: Option<u64>,
    },
    Declined,
    /// It rang for nothing.
    Unanswered,
}

impl CallRecord {
    /// What the conversation says of it. `own` if the user called.
    pub fn text(&self, own: bool) -> String {
        let (capital, small) = match self.video {
            true => ("Video call", "video call"),
            false => ("Voice call", "call"),
        };
        match self.outcome {
            CallOutcome::Unknown | CallOutcome::Taken { lasted: None } => capital.to_owned(),
            CallOutcome::Taken { lasted: Some(ms) } => {
                format!("{capital}, {}", format_duration(ms))
            }
            CallOutcome::Declined => format!("Declined {small}"),
            CallOutcome::Unanswered if own => format!("Unanswered {small}"),
            CallOutcome::Unanswered => format!("Missed {small}"),
        }
    }
}

/// What is known of how a call went, in the order it was learned, which need
/// not be that in which it happened. All times are in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallCourse {
    /// When someone took it.
    pub taken: Option<i64>,
    pub declined: bool,
    /// When it was over, whether or not anyone took it.
    pub over: Option<i64>,
    /// Both called each other at once, and the other call went on instead.
    pub replaced: bool,
}

impl CallCourse {
    /// How long a call rings at most, wherever it does.
    pub const RINGS: i64 = 90_000;

    pub fn taken_at(&mut self, at: i64) {
        self.taken = Some(self.taken.map_or(at, |known| known.min(at)));
    }

    /// Both sides may say so, the first of them when it was.
    pub fn over_at(&mut self, at: i64) {
        self.over = Some(self.over.map_or(at, |known| known.min(at)));
    }

    /// How a call made at `called` went, as of `now`.
    pub fn outcome(&self, called: i64, now: i64) -> CallOutcome {
        match (self.taken, self.over) {
            _ if self.replaced => CallOutcome::Unknown,
            (Some(taken), over) => CallOutcome::Taken {
                lasted: over.and_then(|over| u64::try_from(over - taken).ok()),
            },
            _ if self.declined => CallOutcome::Declined,
            (None, Some(_)) => CallOutcome::Unanswered,
            (None, None) if now - called > Self::RINGS => CallOutcome::Unanswered,
            (None, None) => CallOutcome::Unknown,
        }
    }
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
        let missed = CallRecord {
            video: self.video,
            outcome: CallOutcome::Unanswered,
        };
        let sender = self.group.then(|| self.from.clone());
        let title = name.unwrap_or_else(|| self.from.clone());
        Notification::new(
            self.conversation.clone(),
            title,
            sender,
            &missed.text(false),
            false,
        )
        .open_only()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn says(course: CallCourse, now: i64) -> String {
        let outcome = course.outcome(1_000, now);
        let video = false;
        CallRecord { video, outcome }.text(false)
    }

    #[test]
    fn a_call_says_how_it_went() {
        let mut course = CallCourse::default();
        assert_eq!(says(course, 2_000), "Voice call");
        assert_eq!(says(course, 100_000), "Missed call");
        course.over_at(20_000);
        assert_eq!(says(course, 21_000), "Missed call");
        // What came before may be learned later.
        course.taken_at(5_000);
        course.over_at(20_400);
        assert_eq!(says(course, 100_000), "Voice call, 0:15");
        let declined = CallCourse {
            declined: true,
            over: Some(3_000),
            ..Default::default()
        };
        assert_eq!(says(declined, 4_000), "Declined call");
        let record = CallRecord {
            video: true,
            outcome: CallOutcome::Unanswered,
        };
        assert_eq!(record.text(true), "Unanswered video call");
    }
}
