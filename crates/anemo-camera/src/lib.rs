//! Pictures from the computer's camera, for scanning QR codes: V4L2 on
//! Linux (or PipeWire, for those that need libcamera), AVFoundation on macOS and Media Foundation on Windows. Other
//! systems have no camera here.

use std::fmt;
use std::time::Duration;

mod convert;
#[cfg_attr(target_os = "linux", path = "platform/linux.rs")]
#[cfg_attr(
    any(target_os = "macos", target_os = "windows"),
    path = "platform/native.rs"
)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    path = "platform/none.rs"
)]
mod platform;

/// Large enough for the fine codes that carry keys.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
const WANTED: (u32, u32) = (1280, 720);

/// What the camera saw: rows of BGRA pixels without padding.
#[derive(Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Picture {
    /// How bright each pixel is.
    pub fn luma(&self) -> Vec<u8> {
        self.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[b, g, r, _]| {
                ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8
            })
            .collect()
    }

    /// The picture as a mirror shows it, which is easier to aim in, and
    /// with fewer pixels if it is wider than `width`.
    pub fn mirror(&self, width: u32) -> Picture {
        let step = self.width.div_ceil(width.max(1)).max(1) as usize;
        let row = self.width as usize * 4;
        let mut bgra = Vec::with_capacity(self.bgra.len() / (step * step));
        if row > 0 {
            for line in self.bgra.chunks_exact(row).step_by(step) {
                for pixel in line.as_chunks::<4>().0.iter().rev().step_by(step) {
                    bgra.extend_from_slice(pixel);
                }
            }
        }
        Picture {
            width: self.width.div_ceil(step as u32),
            height: self.height.div_ceil(step as u32),
            bgra,
        }
    }
}

/// Why there is no picture. It reads as a sentence for the user.
#[derive(Debug)]
pub enum Problem {
    /// No camera, or none that sends pictures Anemo reads.
    NotThere,
    NotAllowed,
    /// Another app has it.
    Busy,
    Other(anyhow::Error),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotThere => "Anemo finds no camera.",
            Self::NotAllowed => {
                "Anemo may not use the camera. Allow it in the settings of your system."
            }
            Self::Busy => "The camera is in use by another app.",
            Self::Other(_) => "The camera does not work.",
        })
    }
}

impl From<anyhow::Error> for Problem {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Whether the computer has a camera. Asks the user nothing.
pub fn is_there() -> bool {
    // Windows sets up its media library for this, on the asking thread.
    std::thread::Builder::new()
        .name("camera".into())
        .spawn(platform::is_there)
        .ok()
        .and_then(|asked| asked.join().ok())
        .unwrap_or(false)
}

/// The camera, on until this is dropped.
pub struct Camera(platform::Camera);

impl Camera {
    /// Turns the camera on. That may take a while, and macOS asks the user
    /// first.
    pub fn open() -> Result<Self, Problem> {
        platform::Camera::open().map(Self)
    }

    /// The next picture, or `None` if there is none within `wait` or it
    /// arrived broken.
    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        self.0.next(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirror_turns_and_shrinks_the_picture() {
        let picture = Picture {
            width: 4,
            height: 2,
            bgra: (0..8u8).flat_map(|n| [n, n, n, 255]).collect(),
        };
        let pixels = |p: &Picture| p.bgra.iter().step_by(4).copied().collect::<Vec<_>>();
        let same = picture.mirror(640);
        assert_eq!((same.width, same.height), (4, 2));
        assert_eq!(pixels(&same), [3, 2, 1, 0, 7, 6, 5, 4]);
        let small = picture.mirror(2);
        assert_eq!((small.width, small.height), (2, 1));
        assert_eq!(pixels(&small), [3, 1]);
        assert_eq!(picture.luma(), [0, 1, 2, 3, 4, 5, 6, 7]);
    }
}
