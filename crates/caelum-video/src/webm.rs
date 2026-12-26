// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Reads WebM and Matroska files.

use std::cell::RefCell;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, ensure};
use caelum_audio::track::Codec as AudioCodec;
use matroska_demuxer::{Frame, MatroskaFile, TrackEntry, TrackType};

use crate::media::{Color, Media, Micros, Piece, Rotation, Sample, Sound, VideoCodec};

/// More pictures and pieces of sound than this are refused.
const MOST_FRAMES: usize = 3_000_000;

/// Passes reads through, and remembers where they were: the demuxer does
/// not say where in the file a frame lies.
struct Tracked<R> {
    input: R,
    at: u64,
    reads: Reads,
}

/// Where reads started and how much they asked for, since the last frame.
type Reads = Rc<RefCell<Vec<(u64, usize)>>>;

/// Where the frame of `size` bytes lies that was just read. After it, the
/// demuxer may have read on to the end of its group. What it reads besides
/// frames is numbers, of up to 8 bytes.
fn offset(reads: &Reads, size: usize) -> u64 {
    let mut reads = reads.borrow_mut();
    let same = |(_, asked): &&(u64, usize)| *asked == size;
    let found = if size > 8 {
        reads.iter().rfind(same)
    } else {
        reads.iter().find(same)
    };
    let offset = found.map_or(0, |(at, _)| *at);
    reads.clear();
    offset
}

impl<R: Read> Read for Tracked<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads.borrow_mut().push((self.at, buf.len()));
        let read = self.input.read(buf)?;
        self.at += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for Tracked<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.at = self.input.seek(to)?;
        Ok(self.at)
    }
}

pub fn read(input: impl Read + Seek) -> Result<Media> {
    let reads = Reads::default();
    let mut file = MatroskaFile::open(Tracked {
        input,
        at: 0,
        reads: reads.clone(),
    })
    .map_err(|e| anyhow!("the file is damaged: {e}"))?;
    let scale = file.info().timestamp_scale().get();
    let time = |ticks: u64| -> Micros {
        let time = u128::from(ticks) * u128::from(scale) / 1000;
        Micros::try_from(time).unwrap_or(Micros::MAX / 4)
    };

    let plain = |t: &&TrackEntry| t.content_encodings().is_none_or(|e| e.is_empty());
    let mut videos = file
        .tracks()
        .iter()
        .filter(|t| t.track_type() == TrackType::Video)
        .peekable();
    ensure!(videos.peek().is_some(), "the file has no video");
    let (track, codec) = videos
        .filter(plain)
        .find_map(|t| Some((t, video_codec(t)?)))
        .context("its pictures are in a format this app does not play")?;
    let mut color = Color::default();
    let mut size = (0, 0);
    if let Some(video) = track.video() {
        let side = |v: std::num::NonZeroU64| u32::try_from(v.get()).unwrap_or(0);
        size = (side(video.pixel_width()), side(video.pixel_height()));
        if let Some(said) = video.colour() {
            use matroska_demuxer::{MatrixCoefficients as Matrix, Range};
            color.matrix = match said.matrix_coefficients() {
                Some(Matrix::Bt709) => Some(1),
                Some(Matrix::Bt470bg | Matrix::Smpte170) => Some(6),
                Some(Matrix::Bt2020Ncl) => Some(9),
                _ => None,
            };
            color.full_range = match said.range() {
                Some(Range::Full) => Some(true),
                Some(Range::Broadcast) => Some(false),
                _ => None,
            };
        }
    }
    let every = |t: &TrackEntry| {
        t.default_duration()
            .map_or(0, |d| (d.get() / 1000) as Micros)
    };
    let picture_lasts = every(track);
    let video = track.track_number().get();
    let sound = file
        .tracks()
        .iter()
        .filter(|t| t.track_type() == TrackType::Audio)
        .filter(plain)
        .find_map(|t| {
            // Opus starts with a little that is not to be heard.
            let delay = t.codec_delay().unwrap_or(0) / 1000;
            let delay = Micros::try_from(delay).unwrap_or(0);
            Some((t.track_number().get(), sound_codec(t)?, delay))
        });
    let said = file
        .info()
        .duration()
        .filter(|d| d.is_finite() && *d > 0.)
        .map(|d| time(d as u64));

    let mut samples = Vec::new();
    let mut pieces = Vec::new();
    let mut end = 0;
    let mut frame = Frame::default();
    // A file cut off plays as far as it goes.
    while matches!(file.next_frame(&mut frame), Ok(true)) {
        ensure!(samples.len() + pieces.len() < MOST_FRAMES, "too long");
        let shown = time(frame.timestamp);
        let size = u32::try_from(frame.data.len())?;
        let offset = offset(&reads, frame.data.len());
        if frame.track == video {
            samples.push(Sample {
                at: shown,
                offset,
                size,
                key: frame.is_keyframe.unwrap_or(samples.is_empty()),
            });
            end = end.max(shown.saturating_add(picture_lasts));
        } else if let Some((_, _, delay)) = sound.as_ref().filter(|s| s.0 == frame.track) {
            pieces.push(Piece {
                at: shown.saturating_sub(*delay),
                offset,
                size,
            });
            end = end.max(shown);
        }
    }
    Ok(Media {
        codec,
        size,
        rotation: Rotation::None,
        color,
        samples,
        sound: sound.map(|(_, codec, _)| Sound { codec, pieces }),
        // Recordings made in browsers do not say how long they are.
        duration: said.unwrap_or(end),
    })
}

fn video_codec(track: &TrackEntry) -> Option<VideoCodec> {
    let private = || track.codec_private().map(<[u8]>::to_vec);
    match track.codec_id() {
        "V_VP8" => Some(VideoCodec::Vp8),
        "V_VP9" => Some(VideoCodec::Vp9),
        "V_AV1" => Some(VideoCodec::Av1(private().unwrap_or_default())),
        "V_MPEG4/ISO/AVC" => Some(VideoCodec::H264(private()?)),
        "V_MPEGH/ISO/HEVC" => Some(VideoCodec::H265(private()?)),
        _ => None,
    }
}

fn sound_codec(track: &TrackEntry) -> Option<AudioCodec> {
    let private = track.codec_private().unwrap_or_default();
    match track.codec_id() {
        "A_OPUS" => Some(AudioCodec::Opus),
        "A_VORBIS" => Some(AudioCodec::Vorbis(private.to_vec())),
        "A_MPEG/L3" => Some(AudioCodec::Mp3),
        id if id.starts_with("A_AAC") => Some(AudioCodec::Aac(private.to_vec())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_lie_where_they_were_read() {
        for name in ["vp8.webm", "vp9.webm"] {
            let path = format!("{}/tests/videos/{name}", env!("CARGO_MANIFEST_DIR"));
            let whole = std::fs::read(path).unwrap();
            let reads = Reads::default();
            let mut file = MatroskaFile::open(Tracked {
                input: std::io::Cursor::new(&whole),
                at: 0,
                reads: reads.clone(),
            })
            .unwrap();
            let mut frame = Frame::default();
            let mut frames = 0;
            while file.next_frame(&mut frame).unwrap() {
                let at = offset(&reads, frame.data.len()) as usize;
                assert_eq!(whole[at..at + frame.data.len()], frame.data);
                frames += 1;
            }
            assert!(frames > 100, "{name}: {frames}");
        }
    }
}
