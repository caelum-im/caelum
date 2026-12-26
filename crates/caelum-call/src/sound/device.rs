// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The microphone and the speakers.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::MS;

/// More than this of what the microphone heard is not kept: it would only
/// make the call late.
const MOST_HEARD: usize = 200 * MS;

/// Where the devices put what they hear and take what they play, as mono at
/// [`super::RATE`]. The devices' threads call this and must not wait, so nothing
/// holds the locks for longer than a copy takes.
#[derive(Default)]
pub struct Io {
    heard: Mutex<VecDeque<f32>>,
    playing: Mutex<Playing>,
    wake: Condvar,
    broken: AtomicBool,
}

#[derive(Default)]
struct Playing {
    samples: VecDeque<f32>,
    /// The most the speakers took at once lately.
    piece: usize,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Io {
    /// The microphone heard this.
    pub fn heard(&self, samples: impl IntoIterator<Item = f32>) {
        let mut heard = lock(&self.heard);
        heard.extend(samples);
        let extra = heard.len().saturating_sub(MOST_HEARD);
        heard.drain(..extra);
        drop(heard);
        self.wake.notify_one();
    }

    /// The speakers want this many samples; silence where there are none.
    pub fn play(&self, count: usize, mut take: impl FnMut(f32)) {
        let mut playing = lock(&self.playing);
        playing.piece = playing.piece.max(count);
        for _ in 0..count {
            take(playing.samples.pop_front().unwrap_or(0.));
        }
        drop(playing);
        self.wake.notify_one();
    }

    /// A device stopped working, such as by being unplugged.
    pub fn fail(&self) {
        self.broken.store(true, Ordering::Relaxed);
        self.wake.notify_one();
    }

    pub(super) fn take_broken(&self) -> bool {
        self.broken.swap(false, Ordering::Relaxed)
    }

    /// Waits until a device was here, or for a moment.
    pub(super) fn wait(&self) {
        let heard = lock(&self.heard);
        if heard.len() < 10 * MS {
            let _ = self.wake.wait_timeout(heard, Duration::from_millis(10));
        }
    }

    /// Fills `out` with the next of what the microphone heard, if there is
    /// enough.
    pub(super) fn take_heard(&self, out: &mut [f32]) -> bool {
        let mut heard = lock(&self.heard);
        let count = out.len();
        if heard.len() < count {
            return false;
        }
        for (out, sample) in out.iter_mut().zip(heard.drain(..count)) {
            *out = sample;
        }
        true
    }

    /// Whether the speakers may soon run out.
    pub(super) fn wants_more(&self) -> bool {
        let playing = lock(&self.playing);
        playing.piece > 0 && playing.samples.len() < playing.piece + 20 * MS
    }

    pub(super) fn give(&self, samples: &[f32]) {
        lock(&self.playing).samples.extend(samples);
    }
}

/// The devices while they are open. They close when it is dropped.
pub trait Open {}

/// A platform's microphone and speakers.
pub trait Devices: Send + Sync {
    /// Opens both, on the thread that keeps them. Without a microphone the
    /// call goes on, and `Opened::problem` says why.
    fn open(&self, io: std::sync::Arc<Io>) -> Opened;
    /// The platform takes the echo out itself.
    fn cancel_echo(&self) -> bool {
        false
    }
}

pub struct Opened {
    pub open: Option<Box<dyn Open>>,
    /// What does not work, for the user.
    pub problem: Option<String>,
}

/// Changes the sample rate by drawing lines between samples: plenty for
/// speech, whose rates are close.
pub struct Resampler {
    /// Samples that come in for each that goes out.
    step: f64,
    /// Where the next one falls, counted from `last`.
    position: f64,
    last: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: f64::from(from) / f64::from(to),
            position: 1.,
            last: 0.,
        }
    }

    pub fn push(&mut self, sample: f32, mut out: impl FnMut(f32)) {
        // `last` is at 0 and `sample` at 1.
        while self.position <= 1. {
            out(self.last + (sample - self.last) * self.position as f32);
            self.position += self.step;
        }
        self.position -= 1.;
        self.last = sample;
    }
}

#[cfg(not(target_os = "android"))]
pub use desktop::{Ringing, System};

#[cfg(not(target_os = "android"))]
mod desktop {
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{Context as _, Result, bail};
    use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
    use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

    use super::super::RATE;
    use super::{Devices, Io, MS, Open, Opened, Resampler};

    /// The system's default microphone and speakers.
    pub struct System;

    struct Streams {
        _microphone: Option<Stream>,
        _speakers: Option<Stream>,
    }

    impl Open for Streams {}

    /// Rings through the speakers until it is dropped.
    pub struct Ringing(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

    impl Ringing {
        pub fn start() -> Self {
            let (ringing, over) = std::sync::mpsc::channel();
            // Opening a device may take a while.
            let spawned = std::thread::Builder::new()
                .name("caelum-ring".into())
                .spawn(move || {
                    let io: Arc<Io> = Arc::default();
                    let speakers = match speakers(&io) {
                        Ok(speakers) => speakers,
                        Err(e) => return log::warn!("no sound to ring with: {e:#}"),
                    };
                    let mut tone = crate::ring::Tone::default();
                    use std::sync::mpsc::RecvTimeoutError::Timeout;
                    while over.recv_timeout(Duration::from_millis(5)) == Err(Timeout) {
                        while io.wants_more() {
                            let piece: Vec<f32> = tone.by_ref().take(10 * MS).collect();
                            io.give(&piece);
                        }
                    }
                    drop(speakers);
                });
            if let Err(e) = spawned {
                log::warn!("no sound to ring with: {e}");
            }
            Self(ringing)
        }
    }

    impl Devices for System {
        fn open(&self, io: Arc<Io>) -> Opened {
            let microphone = microphone(&io);
            let speakers = speakers(&io);
            let problem = match (&microphone, &speakers) {
                (Ok(_), Ok(_)) => None,
                (Err(e), Ok(_)) => {
                    log::warn!("call: no microphone: {e:#}");
                    Some("There is no microphone to use, so the others do not hear you.")
                }
                (Ok(_), Err(e)) => {
                    log::warn!("call: no speakers: {e:#}");
                    Some("No sound can be played, so you do not hear the others.")
                }
                (Err(e), Err(f)) => {
                    log::warn!("call: no microphone: {e:#}; no speakers: {f:#}");
                    Some("There are neither a microphone nor speakers to use.")
                }
            };
            Opened {
                open: Some(Box::new(Streams {
                    _microphone: microphone.ok(),
                    _speakers: speakers.ok(),
                })),
                problem: problem.map(ToOwned::to_owned),
            }
        }
    }

    fn failed(io: &Arc<Io>) -> impl FnMut(cpal::Error) + Send + 'static {
        let io = io.clone();
        move |e| {
            use cpal::ErrorKind;
            log::debug!("call: a sound device: {e}");
            if matches!(
                e.kind(),
                ErrorKind::DeviceNotAvailable
                    | ErrorKind::HostUnavailable
                    | ErrorKind::StreamInvalidated
            ) {
                io.fail();
            }
        }
    }

    fn microphone(io: &Arc<Io>) -> Result<Stream> {
        let device = cpal::default_host()
            .default_input_device()
            .context("there is none")?;
        let config = device.default_input_config()?;
        let stream = match config.sample_format() {
            SampleFormat::F32 => listen::<f32>(&device, config.config(), io)?,
            SampleFormat::I16 => listen::<i16>(&device, config.config(), io)?,
            SampleFormat::I32 => listen::<i32>(&device, config.config(), io)?,
            SampleFormat::U8 => listen::<u8>(&device, config.config(), io)?,
            other => bail!("it speaks {other}"),
        };
        stream.play()?;
        Ok(stream)
    }

    fn listen<T: SizedSample>(
        device: &cpal::Device,
        config: StreamConfig,
        io: &Arc<Io>,
    ) -> Result<Stream>
    where
        f32: FromSample<T>,
    {
        let channels = usize::from(config.channels).max(1);
        let mut resampler = Resampler::new(config.sample_rate, RATE);
        let mut mono = Vec::with_capacity(4096);
        let to = io.clone();
        Ok(device.build_input_stream(
            config,
            move |data: &[T], _| {
                mono.clear();
                for frame in data.chunks_exact(channels) {
                    let sum: f32 = frame.iter().map(|s| f32::from_sample_(*s)).sum();
                    resampler.push(sum / channels as f32, |s| mono.push(s));
                }
                to.heard(mono.iter().copied());
            },
            failed(io),
            None,
        )?)
    }

    fn speakers(io: &Arc<Io>) -> Result<Stream> {
        let device = cpal::default_host()
            .default_output_device()
            .context("there are none")?;
        let config = device.default_output_config()?;
        let stream = match config.sample_format() {
            SampleFormat::F32 => speak::<f32>(&device, config.config(), io)?,
            SampleFormat::I16 => speak::<i16>(&device, config.config(), io)?,
            SampleFormat::I32 => speak::<i32>(&device, config.config(), io)?,
            SampleFormat::U8 => speak::<u8>(&device, config.config(), io)?,
            other => bail!("they speak {other}"),
        };
        stream.play()?;
        Ok(stream)
    }

    fn speak<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: StreamConfig,
        io: &Arc<Io>,
    ) -> Result<Stream> {
        let channels = usize::from(config.channels).max(1);
        let rate = config.sample_rate;
        let mut resampler = Resampler::new(RATE, rate);
        let mut ready = std::collections::VecDeque::with_capacity(8192);
        let from = io.clone();
        Ok(device.build_output_stream(
            config,
            move |data: &mut [T], _| {
                let frames = data.len() / channels;
                let missing = frames.saturating_sub(ready.len());
                if missing > 0 {
                    let needed = missing as u64 * u64::from(RATE);
                    let count = needed.div_ceil(u64::from(rate)) as usize + 1;
                    from.play(count, |s| resampler.push(s, |s| ready.push_back(s)));
                }
                for frame in data.chunks_exact_mut(channels) {
                    let sample = T::from_sample_(ready.pop_front().unwrap_or(0.));
                    frame.fill(sample);
                }
            },
            failed(io),
            None,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::RATE;
    use super::*;

    #[test]
    fn resampling_keeps_the_time() {
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (16_000, 48_000),
            (48_000, 48_000),
        ] {
            let mut resampler = Resampler::new(from, to);
            let mut out = Vec::new();
            for _ in 0..from {
                resampler.push(0.25, |s| out.push(s));
            }
            assert!(
                out.len().abs_diff(to as usize) <= 3,
                "{from} {to}: {}",
                out.len()
            );
            assert!(out[4..].iter().all(|s| (s - 0.25).abs() < 1e-6));
        }
    }

    #[test]
    fn what_nobody_takes_is_not_kept() {
        let io = Io::default();
        io.heard(std::iter::repeat_n(0.5, RATE as usize));
        let mut piece = [0.; 10 * MS];
        let mut pieces = 0;
        while io.take_heard(&mut piece) {
            pieces += 1;
        }
        assert_eq!(pieces, MOST_HEARD / piece.len());
        assert!(!io.wants_more(), "nobody plays yet");
        let mut got = Vec::new();
        io.play(4, |s| got.push(s));
        assert_eq!(got, [0.; 4]);
        assert!(io.wants_more());
        io.give(&[0.1; 40 * MS]);
        assert!(!io.wants_more());
    }
}
