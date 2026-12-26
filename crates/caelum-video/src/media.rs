// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What a video file holds, whichever container it is in.

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use caelum_audio::track::Codec as AudioCodec;
use caelum_core::Arriving;

use crate::{mp4, webm};

/// A time in the film, in microseconds. Pictures that only help decoding
/// others may come before its start.
pub type Micros = i64;

pub struct Media {
    pub codec: VideoCodec,
    /// Width and height in pixels, before the rotation; zero if unknown.
    pub size: (u32, u32),
    pub rotation: Rotation,
    pub color: Color,
    /// The encoded pictures, in the order they are decoded in.
    pub samples: Vec<Sample>,
    pub sound: Option<Sound>,
    pub duration: Micros,
}

/// How the pictures are encoded, with the decoder's configuration where
/// the container keeps it.
pub enum VideoCodec {
    /// With the `avcC` box.
    H264(Vec<u8>),
    /// With the `hvcC` box.
    H265(Vec<u8>),
    Vp8,
    Vp9,
    /// With the `av1C` box, or nothing.
    Av1(Vec<u8>),
}

/// An encoded picture.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub at: Micros,
    pub offset: u64,
    pub size: u32,
    /// Decoding can start here.
    pub key: bool,
}

pub struct Sound {
    pub codec: AudioCodec,
    pub pieces: Vec<Piece>,
}

/// An encoded piece of sound.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub at: Micros,
    pub offset: u64,
    pub size: u32,
}

/// Where a film is read from.
#[derive(Clone)]
pub enum Source {
    File(PathBuf),
    /// Still downloading.
    Arriving(Arc<Arriving>),
}

pub trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

impl Source {
    /// Reads it from its start, waiting for what is not here yet.
    pub fn input(&self) -> std::io::Result<Box<dyn Input>> {
        Ok(match self {
            Self::File(path) => Box::new(File::open(path)?),
            Self::Arriving(file) => Box::new(file.reader()),
        })
    }
}

/// What the container says about the colors, where it does.
#[derive(Clone, Copy, Debug, Default)]
pub struct Color {
    /// The matrix from RGB to YUV, by its number in ITU-T H.273.
    pub matrix: Option<u8>,
    pub full_range: Option<bool>,
}

/// How far to turn the pictures clockwise: phones record upright video
/// lying on its side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Rotation {
    /// From the matrix of an MP4 track.
    pub fn from_matrix(a: i32, b: i32, c: i32, d: i32) -> Self {
        match (a.signum(), b.signum(), c.signum(), d.signum()) {
            (0, 1, -1, 0) => Self::Quarter,
            (-1, 0, 0, -1) => Self::Half,
            (0, -1, 1, 0) => Self::ThreeQuarters,
            _ => Self::None,
        }
    }

    /// The size of a picture of `size` once turned.
    pub fn turned(self, (w, h): (u32, u32)) -> (u32, u32) {
        match self {
            Self::None | Self::Half => (w, h),
            Self::Quarter | Self::ThreeQuarters => (h, w),
        }
    }
}

/// Reads what a file holds, by what it starts with rather than by its name,
/// which the sender chose.
pub fn open(source: &Source) -> Result<Media> {
    let mut input = BufReader::new(source.input().context("cannot open the file")?);
    let mut head = [0; 12];
    input.read_exact(&mut head).context("the file is empty")?;
    input.rewind()?;
    let media = if head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        webm::read(input)?
    } else if matches!(
        &head[4..8],
        b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
    ) {
        mp4::read(&mut input)?
    } else {
        bail!("This app does not know this kind of file");
    };
    if media.samples.is_empty() {
        bail!("the file has no pictures");
    }
    Ok(media)
}
