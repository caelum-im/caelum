// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The sound track of a video: packets a container was taken apart into,
//! decoded one after the other as they play.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use lewton::audio::{PreviousWindowRight, read_audio_packet_generic};
use lewton::header::{IdentHeader, SetupHeader, read_header_ident, read_header_setup};
use lewton::samples::InterleavedSamples;
use rodio::source::SeekError;
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_MP3, CodecParameters, DecoderOptions};
use symphonia::core::formats::Packet as SymphoniaPacket;

use crate::opus_ogg::{MAX_FRAME, RATE};

/// How a track is encoded, with the decoder's configuration where the
/// container keeps it.
pub enum Codec {
    /// With its `AudioSpecificConfig`.
    Aac(Vec<u8>),
    Mp3,
    /// With Matroska's `CodecPrivate`: Vorbis's three headers.
    Vorbis(Vec<u8>),
    Opus,
}

/// An encoded piece of sound.
pub struct Packet {
    /// When it plays, in microseconds. What comes before 0 is not heard.
    pub at: i64,
    pub data: Vec<u8>,
}

/// The packets of a track, in order, some of which may be yet to come.
#[derive(Default)]
pub struct Feed(Mutex<Fed>);

#[derive(Default)]
struct Fed {
    packets: Vec<Packet>,
    all: bool,
}

impl Feed {
    /// One with all its packets.
    pub fn whole(packets: Vec<Packet>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Fed { packets, all: true })))
    }

    fn lock(&self) -> MutexGuard<'_, Fed> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, packet: Packet) {
        self.lock().packets.push(packet);
    }

    /// That was the last one.
    pub fn finish(&self) {
        self.lock().all = true;
    }
}

/// How many packets a track looks at to know its format.
pub const TELLING: usize = 20;
/// Silence while a packet is awaited comes in pieces this long.
const PAUSE: i64 = 20_000;
/// Packets decoded before the one a seek goes to, for codecs whose sound
/// builds on what came before.
const LEAD_IN: usize = 5;
/// A hole between packets longer than this is silence; shorter ones are
/// timestamps rounded.
const HOLE: i64 = 60_000;
/// No hole is longer than this, whatever the file says.
const LONGEST_HOLE: i64 = 3600 * 1_000_000;

enum Decoder {
    Symphonia(Box<dyn symphonia::core::codecs::Decoder>),
    /// Symphonia's own panics on damaged sound.
    Vorbis(Box<Vorbis>),
    /// Always as stereo, which libopus makes of mono too.
    Opus(opus::Decoder, Vec<f32>),
}

struct Vorbis {
    identification: IdentHeader,
    setup: SetupHeader,
    /// The end of the last packet, which the next one starts under.
    overlap: PreviousWindowRight,
}

impl Vorbis {
    fn new(private: &[u8]) -> Result<Self> {
        let (identification, setup) = vorbis_headers(private).context("damaged Vorbis headers")?;
        let identification = read_header_ident(identification)?;
        let sizes = (identification.blocksize_0, identification.blocksize_1);
        let setup = read_header_setup(setup, identification.audio_channels, sizes)?;
        Ok(Self {
            identification,
            setup,
            overlap: PreviousWindowRight::new(),
        })
    }
}

/// A sound track as rodio plays it, from the film's start.
pub struct Track {
    decoder: Decoder,
    packets: Arc<Feed>,
    next: usize,
    channels: u16,
    rate: u32,
    /// Interleaved samples decoded and not yet played, from `played` on.
    decoded: Vec<f32>,
    played: usize,
    /// Samples of silence to play first.
    silence: u64,
    /// Where the sound goes on, in microseconds, once a packet reaches it.
    from: Option<i64>,
    /// Where the next packet should start.
    expected: i64,
    /// How long nothing was heard since, as the next one was not here yet.
    /// What of it should have played meanwhile is then skipped.
    missed: i64,
}

impl Track {
    /// The first [`TELLING`] packets have to be there.
    pub fn new(codec: Codec, packets: Arc<Feed>) -> Result<Self> {
        let decoder = match codec {
            Codec::Opus => Decoder::Opus(
                opus::Decoder::new(RATE, opus::Channels::Stereo)
                    .map_err(|e| anyhow!("cannot start the Opus decoder: {e}"))?,
                vec![0.; MAX_FRAME * 2],
            ),
            Codec::Vorbis(private) => Decoder::Vorbis(Box::new(Vorbis::new(&private)?)),
            codec => Decoder::Symphonia(symphonia_decoder(codec)?),
        };
        let mut track = Self {
            decoder,
            packets,
            next: 0,
            channels: 0,
            rate: 0,
            decoded: Vec::new(),
            played: 0,
            silence: 0,
            from: None,
            expected: 0,
            missed: 0,
        };
        // The packets know the format better than the container.
        let here = track.packets.lock().packets.len();
        for i in 0..here.min(TELLING) {
            if track.decode(i).is_ok() && !track.decoded.is_empty() {
                break;
            }
        }
        if track.channels == 0 || track.rate == 0 {
            bail!("the sound cannot be decoded");
        }
        track.go_to(0);
        Ok(track)
    }

    /// Goes on from `at`, in microseconds.
    fn go_to(&mut self, at: i64) {
        let packet = self.packets.lock().packets.partition_point(|p| p.at <= at);
        self.next = packet.saturating_sub(1 + LEAD_IN);
        self.from = Some(at);
        self.silence = 0;
        self.missed = 0;
        self.decoded.clear();
        self.played = 0;
        match &mut self.decoder {
            Decoder::Symphonia(decoder) => decoder.reset(),
            Decoder::Vorbis(vorbis) => vorbis.overlap = PreviousWindowRight::new(),
            Decoder::Opus(decoder, _) => {
                let _ = decoder.reset_state();
            }
        }
    }

    /// Decodes packet `i` into `decoded`, as at most two channels.
    fn decode(&mut self, i: usize) -> Result<()> {
        self.decoded.clear();
        self.played = 0;
        let feed = self.packets.clone();
        let fed = feed.lock();
        let data = &fed.packets[i].data;
        match &mut self.decoder {
            Decoder::Opus(decoder, frame) => {
                let frames = decoder
                    .decode_float(data, frame, false)
                    .map_err(|e| anyhow!("cannot decode Opus: {e}"))?;
                self.decoded.extend_from_slice(&frame[..frames * 2]);
                (self.channels, self.rate) = (2, RATE);
            }
            Decoder::Symphonia(decoder) => {
                let packet = SymphoniaPacket::new_from_slice(0, 0, 0, data);
                let sound = decoder.decode(&packet)?;
                let spec = *sound.spec();
                let mut samples = SampleBuffer::<f32>::new(sound.capacity() as u64, spec);
                samples.copy_interleaved_ref(sound);
                let speakers: Vec<Speaker> = spec.channels.iter().map(speaker).collect();
                self.add(samples.samples(), &speakers, spec.rate)?;
            }
            Decoder::Vorbis(vorbis) => {
                let samples: InterleavedSamples<f32> = read_audio_packet_generic(
                    &vorbis.identification,
                    &vorbis.setup,
                    data,
                    &mut vorbis.overlap,
                )?;
                let rate = vorbis.identification.audio_sample_rate;
                let speakers = vorbis_speakers(vorbis.identification.audio_channels);
                self.add(&samples.samples, &speakers, rate)?;
            }
        }
        Ok(())
    }

    /// Takes decoded samples over, interleaved in the order of `speakers`.
    fn add(&mut self, samples: &[f32], speakers: &[Speaker], rate: u32) -> Result<()> {
        if speakers.is_empty() || rate == 0 {
            bail!("a packet of no sound");
        }
        let format = (speakers.len().min(2) as u16, rate);
        // rodio is told the format once.
        if self.rate != 0 && format != (self.channels, self.rate) {
            bail!("the sound changes its format");
        }
        (self.channels, self.rate) = format;
        if speakers.len() <= 2 {
            self.decoded.extend_from_slice(samples);
        } else {
            mix_down(samples, speakers, &mut self.decoded);
        }
        Ok(())
    }

    /// A length of time in samples, over all channels.
    fn samples(&self, micros: i64) -> u64 {
        micros.max(0) as u64 * u64::from(self.rate) / 1_000_000 * u64::from(self.channels)
    }

    /// Decodes until there is something to play, or says there is no more.
    fn refill(&mut self) -> bool {
        loop {
            let i = self.next;
            let Some(starts) = self.packets.lock().packets.get(i).map(|p| p.at) else {
                return false;
            };
            if self.missed > 0 {
                let from = self.from.unwrap_or(self.expected);
                self.from = Some(from.saturating_add(std::mem::take(&mut self.missed)));
            }
            self.next += 1;
            if let Err(e) = self.decode(i) {
                // The next one may be whole again.
                log::debug!("sound: {e:#}");
                continue;
            }
            if self.decoded.is_empty() {
                continue;
            }
            let frames = (self.decoded.len() / usize::from(self.channels)) as i64;
            let ends = starts.saturating_add(frames * 1_000_000 / i64::from(self.rate));
            let hole = match self.from {
                Some(from) if ends <= from => continue,
                Some(from) => {
                    self.from = None;
                    if starts < from {
                        self.played = self.samples(from - starts) as usize;
                    }
                    starts - from
                }
                None => Some(starts.saturating_sub(self.expected))
                    .filter(|&hole| hole > HOLE)
                    .unwrap_or(0),
            };
            self.silence = self.samples(hole.min(LONGEST_HOLE));
            self.expected = ends;
            if self.played < self.decoded.len() {
                return true;
            }
        }
    }

    /// Waits for the next packet in silence, unless there are no more.
    fn await_packet(&mut self) -> bool {
        if self.packets.lock().all {
            return false;
        }
        self.missed += PAUSE;
        self.silence = self.samples(PAUSE);
        true
    }
}

fn symphonia_decoder(codec: Codec) -> Result<Box<dyn symphonia::core::codecs::Decoder>> {
    let mut params = CodecParameters::new();
    match codec {
        Codec::Aac(config) => {
            params.for_codec(CODEC_TYPE_AAC);
            params.with_extra_data(config.into());
        }
        Codec::Mp3 => {
            params.for_codec(CODEC_TYPE_MP3);
        }
        Codec::Vorbis(_) | Codec::Opus => unreachable!("they have their own decoders"),
    }
    symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| anyhow!("cannot decode the sound: {e}"))
}

/// Vorbis's identification and setup headers, from all three as Matroska
/// packs them.
fn vorbis_headers(private: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&2, mut rest) = private.split_first()? else {
        return None;
    };
    let mut lengths = [0usize; 2];
    for length in &mut lengths {
        loop {
            let (&byte, after) = rest.split_first()?;
            rest = after;
            *length += usize::from(byte);
            if byte != 255 {
                break;
            }
        }
    }
    let (identification, rest) = rest.split_at_checked(lengths[0])?;
    let setup = rest.get(lengths[1]..)?;
    Some((identification, setup))
}

/// How much of a channel of surround sound goes to the left and the right.
type Speaker = (f32, f32);

const LEFT: Speaker = (1., 0.);
const RIGHT: Speaker = (0., 1.);
const MIDDLE: Speaker = (QUIETER, QUIETER);
const BACK_LEFT: Speaker = (QUIETER, 0.);
const BACK_RIGHT: Speaker = (0., QUIETER);
/// The bass alone is left out.
const BASS: Speaker = (0., 0.);
const QUIETER: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn speaker(channel: Channels) -> Speaker {
    match channel {
        Channels::FRONT_LEFT => LEFT,
        Channels::FRONT_RIGHT => RIGHT,
        Channels::FRONT_CENTRE => MIDDLE,
        Channels::SIDE_LEFT | Channels::REAR_LEFT => BACK_LEFT,
        Channels::SIDE_RIGHT | Channels::REAR_RIGHT => BACK_RIGHT,
        Channels::LFE1 | Channels::LFE2 => BASS,
        _ => (0.5, 0.5),
    }
}

/// The order of Vorbis's channels, section 4.3.9 of its specification.
fn vorbis_speakers(channels: u8) -> Vec<Speaker> {
    match channels {
        3 => vec![LEFT, MIDDLE, RIGHT],
        4 => vec![LEFT, RIGHT, BACK_LEFT, BACK_RIGHT],
        5 => vec![LEFT, MIDDLE, RIGHT, BACK_LEFT, BACK_RIGHT],
        6 => vec![LEFT, MIDDLE, RIGHT, BACK_LEFT, BACK_RIGHT, BASS],
        other => vec![(0.5, 0.5); other.into()],
    }
}

/// Mixes surround sound down to stereo.
fn mix_down(samples: &[f32], gains: &[Speaker], out: &mut Vec<f32>) {
    let total = |side: fn(&Speaker) -> f32| gains.iter().map(side).sum::<f32>().max(1.);
    let (left_total, right_total) = (total(|g| g.0), total(|g| g.1));
    for frame in samples.chunks_exact(gains.len()) {
        let (mut left, mut right) = (0., 0.);
        for (sample, gain) in frame.iter().zip(gains) {
            left += sample * gain.0;
            right += sample * gain.1;
        }
        out.extend([left / left_total, right / right_total]);
    }
}

impl Iterator for Track {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.silence > 0 {
            self.silence -= 1;
            return Some(0.);
        }
        if self.played >= self.decoded.len() {
            if !self.refill() && !self.await_packet() {
                return None;
            }
            return self.next();
        }
        let sample = self.decoded[self.played];
        self.played += 1;
        Some(sample)
    }
}

impl rodio::Source for Track {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        rodio::ChannelCount::new(self.channels).unwrap_or(rodio::nz!(1))
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        rodio::SampleRate::new(self.rate).unwrap_or(rodio::nz!(48_000))
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }

    fn try_seek(&mut self, to: Duration) -> Result<(), SeekError> {
        self.go_to(i64::try_from(to.as_micros()).unwrap_or(i64::MAX));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Half a minute of 20 ms packets of a tone, the first starting at
    /// `start`.
    fn tones(start: i64) -> Vec<Packet> {
        let mut encoder =
            opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio).unwrap();
        (0..1500)
            .map(|i| {
                let samples: Vec<f32> = (0..960)
                    .map(|s| {
                        let t = (i * 960 + s) as f32 / RATE as f32;
                        (t * 440. * std::f32::consts::TAU).sin() * 0.5
                    })
                    .collect();
                Packet {
                    at: start + i as i64 * 20_000,
                    data: encoder.encode_vec_float(&samples, 4000).unwrap(),
                }
            })
            .collect()
    }

    fn track(packets: Vec<Packet>) -> Track {
        Track::new(Codec::Opus, Feed::whole(packets)).unwrap()
    }

    fn tone(start: i64) -> Track {
        track(tones(start))
    }

    fn seconds(track: &mut Track) -> f64 {
        track.count() as f64 / f64::from(RATE) / 2.
    }

    #[test]
    fn a_track_plays_from_its_start_and_from_where_it_is_sought() {
        use rodio::Source as _;
        let mut track = tone(0);
        assert!((seconds(&mut track) - 30.).abs() < 1e-3);
        track.try_seek(Duration::from_millis(12_345)).unwrap();
        assert!((seconds(&mut track) - 17.655).abs() < 1e-3);
        track.try_seek(Duration::from_secs(40)).unwrap();
        assert_eq!(track.next(), None);
        // And back, after its end.
        track.try_seek(Duration::ZERO).unwrap();
        assert!((seconds(&mut track) - 30.).abs() < 1e-3);
    }

    #[test]
    fn packets_yet_to_come_are_awaited_in_silence() {
        let mut packets = tones(0);
        let rest = packets.split_off(100);
        let feed = Feed::whole(packets);
        feed.lock().all = false;
        let mut track = Track::new(Codec::Opus, feed.clone()).unwrap();
        // Two seconds of sound, then one of waiting.
        let second = RATE as usize * 2;
        assert_eq!(track.by_ref().take(second * 2).count(), second * 2);
        assert!(track.by_ref().take(second).all(|s| s == 0.));
        for packet in rest {
            feed.push(packet);
        }
        feed.finish();
        // It goes on where it would be by now.
        assert!((seconds(&mut track) - 27.).abs() < 0.03);
    }

    #[test]
    fn what_comes_early_is_dropped_and_a_late_start_is_silent() {
        assert!((seconds(&mut tone(-15_000)) - 29.985).abs() < 1e-3);
        let mut late = tone(500_000);
        let silent = late.by_ref().take(48_000).all(|s| s == 0.);
        assert!(silent, "half a second of silence first");
        assert!((seconds(&mut late) - 30.).abs() < 1e-3);
    }

    #[test]
    fn surround_sound_keeps_the_voices_in_the_middle() {
        let mut out = Vec::new();
        mix_down(&[0., 1., 0.], &vorbis_speakers(3), &mut out);
        assert!(out[0] > 0.4 && out[0] == out[1], "{out:?}");
    }

    #[test]
    fn vorbis_headers_come_apart() {
        assert_eq!(
            vorbis_headers(&[2, 1, 2, 10, 20, 21, 30, 31]),
            Some((&[10][..], &[30, 31][..]))
        );
        assert_eq!(vorbis_headers(&[2, 255]), None);
        assert_eq!(vorbis_headers(&[2, 9, 9, 1]), None);
    }
}
