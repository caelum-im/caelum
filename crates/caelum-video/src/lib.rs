// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Video playback for Caelum on Linux, macOS and Windows. Android and the
//! browser play videos through their own players instead.
//!
//! [`Player`] decodes on a thread of its own, a few pictures ahead, and
//! hands out the one to show now when asked. The sound keeps the time, or
//! the clock where there is none. A graphics card helps with the large ones,
//! if the program calls [`helped`].

mod convert;
mod decode;
mod hardware;
mod helper;
mod media;
mod mp4;
mod player;
mod webm;

pub use helper::helped;
pub use media::Source;
pub use player::{Player, Status};

/// A picture of a video, ready to draw.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// Four bytes a pixel: blue, green, red and alpha.
    pub bgra: Vec<u8>,
}

#[cfg(test)]
mod tests;
