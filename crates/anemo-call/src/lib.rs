//! Voice and video calls: WebRTC, sound and pictures. What the two sides
//! agree on goes through the account's protocol, which is the backends'.

use std::sync::Arc;

pub use anemo_core::{CallDescription, CallKey, IceCandidate, IceServer, MediaRoom, SdpKind};

#[cfg(not(target_family = "wasm"))]
mod group;
#[cfg(not(target_family = "wasm"))]
mod links;
mod livekit;
#[cfg(not(target_family = "wasm"))]
pub mod peer;
#[cfg(not(target_family = "wasm"))]
pub mod picture;
pub mod ring;
#[cfg(not(target_family = "wasm"))]
mod session;
#[cfg(not(target_family = "wasm"))]
pub mod sound;
#[cfg(not(target_family = "wasm"))]
mod stun;
#[cfg(all(not(target_family = "wasm"), any(test, feature = "testing")))]
pub mod testing;
#[cfg(not(target_family = "wasm"))]
pub mod tls;
#[cfg(not(target_family = "wasm"))]
mod turn;
mod view;
#[cfg(target_family = "wasm")]
mod web;

#[cfg(not(target_family = "wasm"))]
pub use group::Group;
#[cfg(not(target_family = "wasm"))]
pub use peer::Network;
#[cfg(not(target_family = "wasm"))]
pub use session::{Call, Devices};
pub use view::Picture;
#[cfg(not(target_family = "wasm"))]
pub use view::View;
#[cfg(target_family = "wasm")]
pub use web::{Devices, group::Group, session::Call, view::View};

/// Whether sound or pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Audio,
    Video,
}

/// What someone sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Microphone,
    Camera,
    /// A screen or a window, shared.
    Screen,
}

impl Source {
    pub const ALL: [Self; 3] = [Self::Microphone, Self::Camera, Self::Screen];

    pub fn kind(self) -> Kind {
        match self {
            Self::Microphone => Kind::Audio,
            Self::Camera | Self::Screen => Kind::Video,
        }
    }
}

/// One of the sizes that the same pictures go out in at once, of which the
/// media server passes on the one each viewer has use for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Layer {
    Low,
    Middle,
    High,
}

impl Layer {
    pub const ALL: [Self; 3] = [Self::Low, Self::Middle, Self::High];

    /// What it is called where it is offered: as LiveKit does.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Low => "q",
            Self::Middle => "h",
            Self::High => "f",
        }
    }

    /// The most bits a second it gets.
    pub(crate) fn bitrate(self) -> u32 {
        match self {
            Self::Low => 130_000,
            Self::Middle => 400_000,
            Self::High => 1_900_000,
        }
    }

    /// How much smaller its sides are than those of the largest.
    pub(crate) fn smaller(self) -> u32 {
        4 >> self as u32
    }
}

/// How a call between two starts.
#[derive(Clone, Debug)]
pub struct Setup {
    pub servers: Vec<IceServer>,
    /// This side offers, and the other answers.
    pub offers: bool,
    /// Whether the microphone and the camera are on.
    pub sound: bool,
    pub pictures: bool,
}

/// How a group call starts.
#[derive(Clone, Copy, Debug)]
pub struct GroupSetup {
    /// Whether the microphone and the camera are on.
    pub sound: bool,
    pub pictures: bool,
}

/// Someone else in a group call, by one of their devices.
#[derive(Clone)]
pub struct Participant {
    /// What the media server calls the device.
    pub identity: String,
    pub muted: bool,
    /// They send pictures.
    pub pictures: bool,
    /// The pictures are of their screen.
    pub screen: bool,
    /// How loud they speak, from 0 to 1.
    pub level: f32,
    pub view: Option<Arc<View>>,
}

/// What a call tells the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// For the other side.
    Description(CallDescription),
    /// More addresses of this device for the other side; `last` if there
    /// are no more.
    Candidates {
        candidates: Vec<IceCandidate>,
        last: bool,
    },
    Connected,
    /// Nothing arrives; it may come back.
    Interrupted,
    /// Whether the camera is on changed, by itself or as asked. The error
    /// is for the user.
    Camera(Result<bool, String>),
    /// The same of whether the user shares a screen. One who chose none is
    /// told nothing.
    Screen(Result<bool, String>),
    /// The other side's pictures started.
    Pictures,
    /// Who is in the group call, or what they send, changed.
    People,
    /// It is over, with why unless one side ended it.
    Ended(Option<String>),
}
