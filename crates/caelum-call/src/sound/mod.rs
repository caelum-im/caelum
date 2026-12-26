// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The sound of a call: what the microphone hears goes out as Opus, without
//! the others' voices that the speakers play into it, and the voices that
//! arrive are mixed and played.

mod device;
mod jitter;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, MaxProcessingRate,
    NoiseSuppression, Pipeline,
};
use sonora::{AudioProcessing, Config, StreamConfig};

pub use device::{Devices, Io, Open, Opened, Resampler};
#[cfg(not(target_os = "android"))]
pub use device::{Ringing, System};
use jitter::Jitter;

/// Samples a second, as Opus works.
pub const RATE: u32 = 48_000;
const MS: usize = RATE as usize / 1000;
/// Sound is worked on 10 ms at a time, and sent 20 ms at a time.
const PIECE: usize = 10 * MS;
const PACKET: usize = 20 * MS;
const BITRATE: i32 = 40_000;
/// The same for what a shared screen plays, which may be music.
const SCREEN_BITRATE: i32 = 64_000;
/// How much of a screen's sound is there before it is mixed into the voice,
/// as it comes by another clock, and the most that waits.
const SCREEN_AHEAD: usize = 40 * MS;
const MOST_SCREEN: usize = 200 * MS;
/// Without a microphone for this long, the screen's sound goes out alone.
const NO_MICROPHONE: Duration = Duration::from_millis(200);
/// Sound that is missing for this long leaves a pause.
const GAP: Duration = Duration::from_millis(200);
/// How long after a device broke to look for another.
const REOPEN: Duration = Duration::from_secs(1);

/// Whose voice it is.
pub type Voice = u64;

/// An encoded piece of what the microphone heard.
pub struct Packet {
    /// In samples.
    pub time: u64,
    /// In decibels below the loudest there can be: from -127 to 0.
    pub loudness: i8,
    pub data: Vec<u8>,
}

fn loudness(samples: &[f32]) -> i8 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    (10. * power.log10()).clamp(-127., 0.) as i8
}

struct Heard {
    jitter: Jitter,
    level: f32,
}

/// What a shared screen plays, on its way into the voice.
#[derive(Default)]
struct Beside {
    samples: VecDeque<f32>,
    flows: bool,
}

impl Beside {
    fn push(&mut self, samples: &[f32]) {
        self.samples.extend(samples);
        let extra = self.samples.len().saturating_sub(MOST_SCREEN);
        self.samples.drain(..extra);
        self.flows |= self.samples.len() >= SCREEN_AHEAD;
    }

    /// Adds the next of it to a piece, if there is enough.
    fn mix(&mut self, piece: &mut [f32; PIECE]) {
        self.flows &= self.samples.len() >= PIECE;
        if self.flows {
            for (out, sample) in piece.iter_mut().zip(self.samples.drain(..PIECE)) {
                *out = (*out + sample).clamp(-1., 1.);
            }
        }
    }
}

struct Shared {
    io: Arc<Io>,
    beside: Mutex<Beside>,
    voices: Mutex<HashMap<Voice, Heard>>,
    muted: AtomicBool,
    /// The user hears nothing.
    deaf: AtomicBool,
    stop: AtomicBool,
    /// How loud the user speaks, as `f32` bits.
    level: AtomicU32,
    problem: Mutex<Option<String>>,
}

/// The sound of one call. It ends when this is dropped.
pub struct Sound {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sound {
    /// Opens the devices, and hands `send` what the microphone hears.
    pub fn start(
        devices: Arc<dyn Devices>,
        muted: bool,
        send: impl FnMut(Packet) + Send + 'static,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            io: Arc::default(),
            beside: Mutex::default(),
            voices: Mutex::default(),
            muted: muted.into(),
            deaf: false.into(),
            stop: false.into(),
            level: 0.into(),
            problem: Mutex::default(),
        });
        let mut worker = Worker::new(shared.clone(), devices.cancel_echo(), send)?;
        let thread = std::thread::Builder::new()
            .name("caelum-call-sound".into())
            .spawn(move || worker.run(&*devices))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    /// Sends this too, which a shared screen plays, whether or not the user
    /// is muted.
    pub fn send_beside(&self, samples: &[f32]) {
        lock(&self.shared.beside).push(samples);
    }

    pub fn set_deaf(&self, deaf: bool) {
        self.shared.deaf.store(deaf, Ordering::Relaxed);
    }

    /// A packet of someone's voice arrived.
    pub fn receive(&self, voice: Voice, time: u64, data: Arc<[u8]>) {
        let mut voices = lock(&self.shared.voices);
        let heard = match voices.entry(voice) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => match Jitter::new() {
                Ok(jitter) => entry.insert(Heard { jitter, level: 0. }),
                Err(e) => {
                    log::warn!("call: {e:#}");
                    return;
                }
            },
        };
        heard.jitter.push(time, data);
    }

    /// Someone is gone.
    pub fn forget(&self, voice: Voice) {
        lock(&self.shared.voices).remove(&voice);
    }

    /// How loud someone speaks, from 0 to 1.
    pub fn level(&self, voice: Voice) -> f32 {
        lock(&self.shared.voices)
            .get(&voice)
            .map_or(0., |v| v.level)
    }

    /// How loud the user speaks, from 0 to 1.
    pub fn own_level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Ordering::Relaxed))
    }

    /// What does not work, for the user.
    pub fn problem(&self) -> Option<String> {
        lock(&self.shared.problem).clone()
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // It ends within 10 ms, but closing a device may take longer, which
        // the UI does not wait for.
        drop(self.thread.take());
    }
}

struct Worker<F> {
    shared: Arc<Shared>,
    send: F,
    encoder: opus::Encoder,
    /// Takes echo and noise away, where the platform does not.
    cleaner: Option<AudioProcessing>,
    /// Encoded so far, in samples.
    time: u64,
    pending: Vec<f32>,
    /// When the microphone last heard anything.
    heard: Instant,
    /// The encoder has what a screen takes.
    richer: bool,
}

/// Levels fall slowly, so that a voice's pauses do not flicker.
fn follow(level: f32, piece: &[f32]) -> f32 {
    let loudest = piece.iter().fold(0f32, |m, s| m.max(s.abs())).min(1.);
    loudest.max(level * 0.9)
}

impl<F: FnMut(Packet)> Worker<F> {
    fn new(shared: Arc<Shared>, clean_already: bool, send: F) -> Result<Self> {
        let opus = |e| anyhow!("cannot start the Opus encoder: {e}");
        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)
            .map_err(opus)?;
        encoder
            .set_bitrate(opus::Bitrate::Bits(BITRATE))
            .map_err(opus)?;
        // Each packet carries a little of the one before, for when that is
        // lost.
        encoder.set_inband_fec(true).map_err(opus)?;
        encoder.set_packet_loss_perc(8).map_err(opus)?;
        Ok(Self {
            shared,
            send,
            encoder,
            cleaner: (!clean_already).then(cleaner),
            time: 0,
            pending: Vec::with_capacity(PACKET),
            heard: Instant::now(),
            richer: false,
        })
    }

    fn run(&mut self, devices: &dyn Devices) {
        let mut open = None;
        let mut again = Some(Instant::now());
        while !self.shared.stop.load(Ordering::Relaxed) {
            if self.shared.io.take_broken() {
                open = None;
                again = Some(Instant::now() + REOPEN);
            }
            if again.is_some_and(|at| at <= Instant::now()) {
                again = None;
                let opened = devices.open(self.shared.io.clone());
                open = opened.open;
                *lock(&self.shared.problem) = opened.problem;
            }
            self.shared.io.wait();
            self.work();
        }
        drop(open);
    }

    /// Does what the devices need now.
    fn work(&mut self) {
        while self.shared.io.wants_more() {
            let mut piece = [0.; PIECE];
            self.mix(&mut piece);
            self.shared.io.give(&piece);
        }
        let mut piece = [0.; PIECE];
        while self.shared.io.take_heard(&mut piece) {
            self.heard = Instant::now();
            self.hear(&mut piece);
        }
        while self.heard.elapsed() > NO_MICROPHONE && lock(&self.shared.beside).flows {
            self.hear(&mut [0.; PIECE]);
        }
    }

    fn mix(&mut self, piece: &mut [f32; PIECE]) {
        for heard in lock(&self.shared.voices).values_mut() {
            let mut voice = [0.; PIECE];
            heard.jitter.mix(&mut voice);
            heard.level = follow(heard.level, &voice);
            for (out, sample) in piece.iter_mut().zip(voice) {
                *out += sample;
            }
        }
        if self.shared.deaf.load(Ordering::Relaxed) {
            piece.fill(0.);
        }
        // Several voices at once may be louder than there is room for.
        for sample in piece.iter_mut() {
            *sample = sample.clamp(-1., 1.);
        }
        if let Some(cleaner) = &mut self.cleaner {
            let mut unused = [0.; PIECE];
            if let Err(e) = cleaner.process_render_f32(&[&piece[..]], &mut [&mut unused[..]]) {
                log::debug!("call: the echo canceller: {e:?}");
            }
        }
    }

    fn hear(&mut self, piece: &mut [f32; PIECE]) {
        if let Some(cleaner) = &mut self.cleaner {
            let heard = *piece;
            if let Err(e) = cleaner.process_capture_f32(&[&heard[..]], &mut [&mut piece[..]]) {
                log::debug!("call: the echo canceller: {e:?}");
                *piece = heard;
            }
        }
        // Silence goes out all the same, so that the other side knows that
        // the connection stands.
        if self.shared.muted.load(Ordering::Relaxed) {
            piece.fill(0.);
        }
        let level = f32::from_bits(self.shared.level.load(Ordering::Relaxed));
        let level = follow(level, &piece[..]);
        self.shared.level.store(level.to_bits(), Ordering::Relaxed);
        let mut beside = lock(&self.shared.beside);
        beside.mix(piece);
        let flows = beside.flows;
        drop(beside);
        if flows != self.richer {
            self.richer = flows;
            let bitrate = if flows { SCREEN_BITRATE } else { BITRATE };
            if let Err(e) = self.encoder.set_bitrate(opus::Bitrate::Bits(bitrate)) {
                log::debug!("call: the Opus encoder: {e}");
            }
        }
        self.pending.extend_from_slice(&piece[..]);
        if self.pending.len() < PACKET {
            return;
        }
        match self.encoder.encode_vec_float(&self.pending, 1275) {
            Ok(data) => (self.send)(Packet {
                time: self.time,
                loudness: loudness(&self.pending),
                data,
            }),
            Err(e) => log::debug!("call: cannot encode sound: {e}"),
        }
        self.time += PACKET as u64;
        self.pending.clear();
    }
}

/// Encodes what a shared screen plays, where it goes out by itself.
pub struct ScreenSound {
    encoder: opus::Encoder,
    pending: Vec<f32>,
    /// Encoded so far, or left out, in samples.
    time: u64,
    began: Option<Instant>,
}

impl ScreenSound {
    pub fn new() -> Result<Self> {
        let opus = |e| anyhow!("cannot start the Opus encoder: {e}");
        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio)
            .map_err(opus)?;
        encoder
            .set_bitrate(opus::Bitrate::Bits(SCREEN_BITRATE))
            .map_err(opus)?;
        Ok(Self {
            encoder,
            pending: Vec::with_capacity(PACKET),
            time: 0,
            began: None,
        })
    }

    /// Hands the packets that `samples` make whole to `send`.
    pub fn hear(&mut self, samples: &[f32], now: Instant, mut send: impl FnMut(Packet)) {
        // Some systems are silent by sending nothing.
        let began = *self.began.get_or_insert(now);
        let passed = now.saturating_duration_since(began);
        let sent = Duration::from_millis((self.time + self.pending.len() as u64) / MS as u64);
        if passed > sent + GAP {
            self.pending.clear();
            let packets = passed.as_millis() as u64 * MS as u64 / PACKET as u64;
            self.time = packets * PACKET as u64;
        }
        self.pending.extend_from_slice(samples);
        let (whole, rest) = self.pending.as_chunks::<PACKET>();
        for packet in whole {
            match self.encoder.encode_vec_float(packet, 1275) {
                Ok(data) => send(Packet {
                    time: self.time,
                    loudness: loudness(packet),
                    data,
                }),
                Err(e) => log::debug!("call: cannot encode sound: {e}"),
            }
            self.time += PACKET as u64;
        }
        self.pending = rest.to_vec();
    }
}

fn cleaner() -> AudioProcessing {
    let mono = StreamConfig::new(RATE, 1);
    AudioProcessing::builder()
        .config(Config {
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                ..Pipeline::default()
            },
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital::default()),
                ..GainController2::default()
            }),
            ..Config::default()
        })
        .capture_config(mono)
        .render_config(mono)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    /// Something like speech: syllables of noise.
    fn babble(count: usize, mut seed: u32) -> Vec<f32> {
        let mut low = 0.;
        (0..count)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 16) as f32 / 32768. - 1.;
                low += (noise - low) * 0.15;
                let syllable = ((i as f32 / RATE as f32) * 4. * std::f32::consts::TAU).sin();
                low * syllable.max(0.) * 0.9
            })
            .collect()
    }

    /// What the speakers play comes back through the microphone, later and
    /// quieter. The other side should not hear itself.
    #[test]
    fn loudness_is_in_decibels() {
        assert_eq!(super::loudness(&[1., -1.]), 0);
        assert_eq!(super::loudness(&[0.1, -0.1]), -20);
        assert_eq!(super::loudness(&[0.; 480]), -127);
    }

    #[test]
    fn the_others_do_not_hear_themselves() {
        let shared = Arc::new(Shared {
            io: Arc::default(),
            beside: Mutex::default(),
            voices: Mutex::default(),
            muted: false.into(),
            deaf: false.into(),
            stop: false.into(),
            level: 0.into(),
            problem: Mutex::default(),
        });
        let mut worker = Worker::new(shared, false, |_| {}).unwrap();
        let far = babble(RATE as usize * 8, 7);
        let delay = 60 * MS;
        let mut echo = Vec::new();
        let mut left = Vec::new();
        for (ix, piece) in far.as_chunks::<PIECE>().0.iter().enumerate() {
            let mut unused = [0.; PIECE];
            let cleaner = worker.cleaner.as_mut().unwrap();
            cleaner
                .process_render_f32(&[piece], &mut [&mut unused[..]])
                .unwrap();
            let mut heard = [0.; PIECE];
            for (i, out) in heard.iter_mut().enumerate() {
                let at = ix * PIECE + i;
                *out = at.checked_sub(delay).map_or(0., |at| far[at] * 0.4);
            }
            echo.extend(heard);
            worker.hear(&mut heard);
            left.extend(heard);
        }
        // Once it has learned the room.
        let from = RATE as usize * 4;
        let (echo, left) = (loudness(&echo[from..]), loudness(&left[from..]));
        assert!(left < echo * 0.1, "{left} is left of {echo}");
    }

    /// The screen's sound is heard while the user is muted, and without a
    /// microphone.
    #[test]
    fn a_screen_sounds_beside_the_voice() {
        let shared = Arc::new(Shared {
            io: Arc::default(),
            beside: Mutex::default(),
            voices: Mutex::default(),
            muted: true.into(),
            deaf: false.into(),
            stop: false.into(),
            level: 0.into(),
            problem: Mutex::default(),
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let to = sent.clone();
        let send = move |packet: Packet| lock(&to).push(packet.loudness);
        let mut worker = Worker::new(shared.clone(), true, send).unwrap();
        let take = || std::mem::take(&mut *lock(&sent));
        shared.io.heard([0.5; PACKET]);
        worker.work();
        assert_eq!(take(), [-127], "muted");
        // Less than it takes to begin.
        lock(&shared.beside).push(&[0.09; SCREEN_AHEAD - 1]);
        shared.io.heard([0.5; PACKET]);
        worker.work();
        assert_eq!(take(), [-127]);
        lock(&shared.beside).push(&[0.09; 1]);
        shared.io.heard([0.5; PACKET]);
        worker.work();
        assert_eq!(take(), [-20]);
        assert_eq!(f32::from_bits(shared.level.load(Ordering::Relaxed)), 0.);
        worker.heard = Instant::now().checked_sub(NO_MICROPHONE * 2).unwrap();
        worker.work();
        assert_eq!(take(), [-20], "what was left");
        lock(&shared.beside).push(&[0.1; MOST_SCREEN * 2]);
        assert_eq!(lock(&shared.beside).samples.len(), MOST_SCREEN);
    }

    #[test]
    fn a_screen_that_was_silent_goes_on_at_the_right_time() {
        let mut sound = ScreenSound::new().unwrap();
        let start = Instant::now();
        let mut times = Vec::new();
        let mut hear = |count: usize, after: u64| {
            let now = start + Duration::from_millis(after);
            sound.hear(&vec![0.1; count], now, |p| times.push(p.time / MS as u64));
        };
        hear(30 * MS, 0);
        hear(30 * MS, 30);
        hear(20 * MS, 60);
        hear(20 * MS, 1000);
        hear(20 * MS, 1020);
        assert_eq!(times, [0, 20, 40, 60, 1000, 1020]);
    }

    /// Two calls' worth of sound without devices: what one hears, the other
    /// plays.
    #[test]
    fn a_voice_goes_from_one_side_to_the_other() {
        struct Nothing;
        impl Open for Nothing {}
        struct Silent;
        impl Devices for Silent {
            fn open(&self, _: Arc<Io>) -> Opened {
                Opened {
                    open: Some(Box::new(Nothing)),
                    problem: Some("only a test".into()),
                }
            }
            fn cancel_echo(&self) -> bool {
                true
            }
        }
        let listener = Arc::new(Sound::start(Arc::new(Silent), true, |_| {}).unwrap());
        let to = listener.clone();
        let speaker = Sound::start(Arc::new(Silent), false, move |packet| {
            to.receive(5, packet.time, packet.data.into());
        })
        .unwrap();
        let mut played = Vec::new();
        for ix in 0..60 {
            let tone = (0..PIECE).map(|i| {
                let t = (ix * PIECE + i) as f32 / RATE as f32;
                (t * 440. * std::f32::consts::TAU).sin() * 0.5
            });
            speaker.shared.io.heard(tone);
            listener.shared.io.play(PIECE, |s| played.push(s));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loudness(&played[played.len() / 2..]) > 0.2);
        assert!(listener.level(5) > 0.3 && speaker.own_level() > 0.3);
        assert_eq!(listener.own_level(), 0.);
        assert_eq!(listener.problem().as_deref(), Some("only a test"));

        speaker.set_muted(true);
        for _ in 0..30 {
            speaker.shared.io.heard([0.5; PIECE]);
            listener.shared.io.play(PIECE, |_| {});
            std::thread::sleep(Duration::from_millis(10));
        }
        played.clear();
        listener.shared.io.play(PIECE, |s| played.push(s));
        assert!(loudness(&played) < 0.01);
    }
}
