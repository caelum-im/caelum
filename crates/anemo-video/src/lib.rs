//! Video playback for Anemo on Linux, macOS and Windows. Android and the
//! browser play videos through their own players instead.
//!
//! [`Player`] decodes on a thread of its own, a few pictures ahead, and
//! hands out the one to show now when asked. The sound keeps the time, or
//! the clock where there is none.

mod convert;
mod decode;
mod media;
mod mp4;
mod player;
mod webm;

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
