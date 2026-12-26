// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What Caelum uses of LiveKit's signalling protocol
//! (`livekit_rtc.proto` and `livekit_models.proto`). Fields it does not
//! know are skipped, as protobuf does.

use prost::{Message, Oneof};

pub const AUDIO: i32 = 0;
pub const VIDEO: i32 = 1;
pub const CAMERA: i32 = 1;
pub const MICROPHONE: i32 = 2;
pub const SCREEN: i32 = 3;
pub const SCREEN_SOUND: i32 = 4;
pub const PUBLISHER: i32 = 0;
pub const SUBSCRIBER: i32 = 1;
/// `Encryption.Type.GCM`.
pub const GCM: i32 = 1;
/// `VideoQuality`. The highest is also that of a picture sent in one size
/// only.
pub const LOW: i32 = 0;
pub const MEDIUM: i32 = 1;
pub const HIGH: i32 = 2;
/// `ParticipantInfo.State.DISCONNECTED`.
pub const GONE: i32 = 3;
/// `LeaveRequest.Action`.
pub const DISCONNECT: i32 = 0;
/// `DisconnectReason`.
pub const CLIENT_INITIATED: i32 = 1;
pub const DUPLICATE_IDENTITY: i32 = 2;
pub const ROOM_DELETED: i32 = 5;
pub const ROOM_CLOSED: i32 = 10;

#[derive(Clone, PartialEq, Message)]
pub struct SignalRequest {
    #[prost(oneof = "Request", tags = "1, 2, 3, 4, 5, 7, 8, 14, 16")]
    pub message: Option<Request>,
}

#[derive(Clone, PartialEq, Oneof)]
pub enum Request {
    #[prost(message, tag = "1")]
    Offer(SessionDescription),
    #[prost(message, tag = "2")]
    Answer(SessionDescription),
    #[prost(message, tag = "3")]
    Trickle(Trickle),
    #[prost(message, tag = "4")]
    AddTrack(AddTrack),
    #[prost(message, tag = "5")]
    Mute(MuteTrack),
    #[prost(message, tag = "7")]
    TrackSettings(TrackSettings),
    #[prost(message, tag = "8")]
    Leave(Leave),
    #[prost(int64, tag = "14")]
    OldPing(i64),
    #[prost(message, tag = "16")]
    Ping(Ping),
}

#[derive(Clone, PartialEq, Message)]
pub struct SignalResponse {
    #[prost(
        oneof = "Response",
        tags = "1, 2, 3, 4, 5, 6, 8, 9, 14, 16, 17, 18, 20, 22"
    )]
    pub message: Option<Response>,
}

#[derive(Clone, PartialEq, Oneof)]
pub enum Response {
    #[prost(message, tag = "1")]
    Join(Join),
    #[prost(message, tag = "2")]
    Answer(SessionDescription),
    #[prost(message, tag = "3")]
    Offer(SessionDescription),
    #[prost(message, tag = "4")]
    Trickle(Trickle),
    #[prost(message, tag = "5")]
    Update(ParticipantUpdate),
    #[prost(message, tag = "6")]
    TrackPublished(TrackPublished),
    #[prost(message, tag = "8")]
    Leave(Leave),
    #[prost(message, tag = "9")]
    Mute(MuteTrack),
    #[prost(message, tag = "14")]
    Wanted(SubscribedQualities),
    #[prost(string, tag = "16")]
    RefreshToken(String),
    #[prost(message, tag = "17")]
    TrackUnpublished(TrackUnpublished),
    #[prost(int64, tag = "18")]
    OldPong(i64),
    #[prost(message, tag = "20")]
    Pong(Pong),
    #[prost(message, tag = "22")]
    Refused(RequestResponse),
}

#[derive(Clone, PartialEq, Message)]
pub struct SessionDescription {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub sdp: String,
    #[prost(uint32, tag = "3")]
    pub id: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Trickle {
    /// `RTCIceCandidateInit` as JSON.
    #[prost(string, tag = "1")]
    pub candidate: String,
    #[prost(int32, tag = "2")]
    pub target: i32,
    #[prost(bool, tag = "3")]
    pub last: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct AddTrack {
    #[prost(string, tag = "1")]
    pub cid: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(int32, tag = "3")]
    pub kind: i32,
    #[prost(uint32, tag = "4")]
    pub width: u32,
    #[prost(uint32, tag = "5")]
    pub height: u32,
    #[prost(bool, tag = "6")]
    pub muted: bool,
    #[prost(int32, tag = "8")]
    pub source: i32,
    #[prost(message, repeated, tag = "9")]
    pub layers: Vec<VideoLayer>,
    #[prost(bool, tag = "13")]
    pub disable_red: bool,
    #[prost(int32, tag = "14")]
    pub encryption: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct VideoLayer {
    #[prost(int32, tag = "1")]
    pub quality: i32,
    #[prost(uint32, tag = "2")]
    pub width: u32,
    #[prost(uint32, tag = "3")]
    pub height: u32,
    #[prost(uint32, tag = "4")]
    pub bitrate: u32,
    #[prost(string, tag = "7")]
    pub rid: String,
}

/// Which of the sizes of a track someone looks at.
#[derive(Clone, PartialEq, Message)]
pub struct SubscribedQualities {
    #[prost(string, tag = "1")]
    pub sid: String,
    /// What servers said before there were several codecs, and say still.
    #[prost(message, repeated, tag = "2")]
    pub qualities: Vec<SubscribedQuality>,
    #[prost(message, repeated, tag = "3")]
    pub codecs: Vec<SubscribedCodec>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SubscribedCodec {
    #[prost(string, tag = "1")]
    pub codec: String,
    #[prost(message, repeated, tag = "2")]
    pub qualities: Vec<SubscribedQuality>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SubscribedQuality {
    #[prost(int32, tag = "1")]
    pub quality: i32,
    #[prost(bool, tag = "2")]
    pub enabled: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct MuteTrack {
    #[prost(string, tag = "1")]
    pub sid: String,
    #[prost(bool, tag = "2")]
    pub muted: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct TrackSettings {
    #[prost(string, repeated, tag = "1")]
    pub sids: Vec<String>,
    #[prost(uint32, tag = "5")]
    pub width: u32,
    #[prost(uint32, tag = "6")]
    pub height: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Leave {
    #[prost(bool, tag = "1")]
    pub can_reconnect: bool,
    #[prost(int32, tag = "2")]
    pub reason: i32,
    #[prost(int32, tag = "3")]
    pub action: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Ping {
    #[prost(int64, tag = "1")]
    pub timestamp: i64,
    #[prost(int64, tag = "2")]
    pub rtt: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Pong {
    #[prost(int64, tag = "1")]
    pub last_ping_timestamp: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Join {
    #[prost(message, optional, tag = "2")]
    pub participant: Option<Participant>,
    #[prost(message, repeated, tag = "3")]
    pub others: Vec<Participant>,
    #[prost(message, repeated, tag = "5")]
    pub ice_servers: Vec<IceServer>,
    /// In seconds.
    #[prost(int32, tag = "10")]
    pub ping_timeout: i32,
    #[prost(int32, tag = "11")]
    pub ping_interval: i32,
    #[prost(bytes = "vec", tag = "13")]
    pub sif_trailer: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct IceServer {
    #[prost(string, repeated, tag = "1")]
    pub urls: Vec<String>,
    #[prost(string, tag = "2")]
    pub username: String,
    #[prost(string, tag = "3")]
    pub credential: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ParticipantUpdate {
    #[prost(message, repeated, tag = "1")]
    pub participants: Vec<Participant>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Participant {
    #[prost(string, tag = "1")]
    pub sid: String,
    #[prost(string, tag = "2")]
    pub identity: String,
    #[prost(int32, tag = "3")]
    pub state: i32,
    #[prost(message, repeated, tag = "4")]
    pub tracks: Vec<Track>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Track {
    #[prost(string, tag = "1")]
    pub sid: String,
    #[prost(int32, tag = "2")]
    pub kind: i32,
    #[prost(bool, tag = "4")]
    pub muted: bool,
    #[prost(int32, tag = "9")]
    pub source: i32,
    #[prost(int32, tag = "16")]
    pub encryption: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct TrackPublished {
    #[prost(string, tag = "1")]
    pub cid: String,
    #[prost(message, optional, tag = "2")]
    pub track: Option<Track>,
}

#[derive(Clone, PartialEq, Message)]
pub struct TrackUnpublished {
    #[prost(string, tag = "1")]
    pub sid: String,
}

/// How a request with an id went.
#[derive(Clone, PartialEq, Message)]
pub struct RequestResponse {
    #[prost(int32, tag = "2")]
    pub reason: i32,
    #[prost(string, tag = "3")]
    pub message: String,
}
