// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Audio playback and voice recording for Caelum on Linux, macOS and Windows:
//! rodio for the sound devices and the formats it decodes, libopus for Ogg
//! Opus, which voice messages use. Android plays and records through its
//! own media APIs instead.

mod opus_ogg;
pub mod track;

use std::cell::RefCell;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
pub use rodio::Source;

pub use opus_ogg::{Decoded, OpusWriter, decode};

/// What recordings are saved as.
pub const RECORDING_MIME: &str = "audio/ogg";
/// The file extension of recordings.
pub const RECORDING_EXTENSION: &str = "ogg";

/// Where playback stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub position: Duration,
    /// How long the file plays, when its format says.
    pub duration: Option<Duration>,
    pub playing: bool,
    /// It played to the end.
    pub finished: bool,
}

/// Plays one file at a time and records one voice message at a time. The
/// sound device opens on first use.
#[derive(Default)]
pub struct Audio {
    output: RefCell<Option<Output>>,
    recording: RefCell<Option<Recording>>,
}

struct Output {
    /// Playback stops when this goes.
    sink: rodio::MixerDeviceSink,
    player: Option<rodio::Player>,
    duration: Option<Duration>,
}

impl Output {
    /// The sound device in `slot`, opened if it was not yet.
    fn open(slot: &mut Option<Self>) -> Result<&mut Self> {
        if let Some(output) = slot {
            return Ok(output);
        }
        let sink = rodio::DeviceSinkBuilder::open_default_sink()
            .map_err(|e| anyhow!("cannot open the sound device: {e}"))?;
        Ok(slot.insert(Self {
            sink,
            player: None,
            duration: None,
        }))
    }
}

/// The sound track of a video, playing next to whatever else does. It stops
/// when this goes.
pub struct Playing(rodio::Player);

impl Playing {
    pub fn pause(&self) {
        self.0.pause();
    }

    pub fn resume(&self) {
        self.0.play();
    }

    pub fn seek(&self, to: Duration) -> Result<()> {
        self.0.try_seek(to).map_err(|e| anyhow!("cannot seek: {e}"))
    }

    /// How loud it plays, from 0 to 1.
    pub fn set_volume(&self, volume: f32) {
        self.0.set_volume(volume);
    }

    pub fn position(&self) -> Duration {
        self.0.get_pos()
    }
}

/// A track followed by silence without end, so that it can seek back after
/// its end, and tells the time to pictures that go on for longer.
struct Endless(track::Track);

impl Iterator for Endless {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        Some(self.0.next().unwrap_or(0.))
    }
}

impl rodio::Source for Endless {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.0.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.0.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }

    fn try_seek(&mut self, to: Duration) -> Result<(), rodio::source::SeekError> {
        self.0.try_seek(to)
    }
}

impl Audio {
    pub fn new() -> Self {
        Self::default()
    }

    /// Gets a sound track ready to play, paused.
    pub fn load(&self, track: track::Track) -> Result<Playing> {
        let mut output = self.output.borrow_mut();
        let output = Output::open(&mut output)?;
        let player = rodio::Player::connect_new(output.sink.mixer());
        player.pause();
        player.append(Endless(track));
        Ok(Playing(player))
    }

    /// Plays the file from its start, stopping what played before.
    pub fn play(&self, path: &Path) -> Result<()> {
        let mut output = self.output.borrow_mut();
        let output = Output::open(&mut output)?;
        if let Some(player) = output.player.take() {
            player.stop();
        }
        let player = rodio::Player::connect_new(output.sink.mixer());
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        match decode(std::io::BufReader::new(file))? {
            Some(Decoded { channels, samples }) => {
                let channels = std::num::NonZero::new(channels.max(1)).unwrap_or(rodio::nz!(1));
                let frames = samples.len() / usize::from(channels.get());
                output.duration = Some(Duration::from_secs_f64(
                    frames as f64 / f64::from(opus_ogg::RATE),
                ));
                player.append(rodio::buffer::SamplesBuffer::new(
                    channels,
                    rodio::nz!(48_000),
                    samples,
                ));
            }
            None => {
                let file = File::open(path)?;
                let source = rodio::Decoder::try_from(file)
                    .map_err(|e| anyhow!("cannot play this file: {e}"))?;
                output.duration = source.total_duration();
                player.append(source);
            }
        }
        player.play();
        output.player = Some(player);
        Ok(())
    }

    pub fn pause(&self) {
        if let Some(player) = self.player() {
            player.pause();
        }
    }

    pub fn resume(&self) {
        if let Some(player) = self.player() {
            player.play();
        }
    }

    /// Stops playing, forgetting the file.
    pub fn stop(&self) {
        if let Some(output) = self.output.borrow_mut().as_mut()
            && let Some(player) = output.player.take()
        {
            player.stop();
        }
    }

    pub fn seek(&self, to: Duration) -> Result<()> {
        match self.player() {
            Some(player) => player.try_seek(to).map_err(|e| anyhow!("cannot seek: {e}")),
            None => Ok(()),
        }
    }

    /// Where the file playing stands, or `None` when none plays.
    pub fn status(&self) -> Option<Status> {
        let output = self.output.borrow();
        let output = output.as_ref()?;
        let player = output.player.as_ref()?;
        let finished = player.empty();
        Some(Status {
            position: if finished {
                output.duration.unwrap_or_else(|| player.get_pos())
            } else {
                player.get_pos()
            },
            duration: output.duration,
            playing: !finished && !player.is_paused(),
            finished,
        })
    }

    fn player(&self) -> Option<std::cell::Ref<'_, rodio::Player>> {
        std::cell::Ref::filter_map(self.output.borrow(), |o| o.as_ref()?.player.as_ref()).ok()
    }

    /// Starts recording from the default microphone into an Ogg Opus file
    /// at `path`, stopping any recording before.
    pub fn start_recording(&self, path: &Path) -> Result<()> {
        self.cancel_recording();
        let file =
            File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
        let writer = OpusWriter::new(BufWriter::new(file))?;
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (opened, opening) = std::sync::mpsc::sync_channel(1);
        let thread = {
            let stop = stop.clone();
            let level = level.clone();
            std::thread::Builder::new()
                .name("caelum-recording".into())
                .spawn(move || record(writer, &stop, &level, opened))?
        };
        // The microphone opens on the thread, which owns it.
        match opening.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = thread.join();
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
            Err(_) => {
                let _ = std::fs::remove_file(path);
                return Err(anyhow!("the recording stopped at once"));
            }
        }
        *self.recording.borrow_mut() = Some(Recording {
            path: path.to_owned(),
            stop,
            level,
            thread,
        });
        Ok(())
    }

    /// The loudest the microphone was since this was last asked, from 0 to
    /// 1, while recording.
    pub fn level(&self) -> f32 {
        self.recording
            .borrow()
            .as_ref()
            .map_or(0.0, |r| f32::from_bits(r.level.swap(0, Ordering::Relaxed)))
    }

    /// Ends the recording, and says how long it is.
    pub fn finish_recording(&self) -> Result<Duration> {
        let recording = self
            .recording
            .borrow_mut()
            .take()
            .ok_or_else(|| anyhow!("nothing is recording"))?;
        recording.stop.store(true, Ordering::Relaxed);
        let samples = recording
            .thread
            .join()
            .map_err(|_| anyhow!("the recording failed"))??;
        Ok(Duration::from_secs_f64(
            samples as f64 / f64::from(opus_ogg::RATE),
        ))
    }

    /// Ends the recording and deletes it.
    pub fn cancel_recording(&self) {
        if let Some(recording) = self.recording.borrow_mut().take() {
            recording.stop.store(true, Ordering::Relaxed);
            let _ = recording.thread.join();
            let _ = std::fs::remove_file(&recording.path);
        }
    }
}

struct Recording {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    /// The loudest sample since the UI last asked, as `f32` bits.
    level: Arc<AtomicU32>,
    thread: JoinHandle<Result<u64>>,
}

/// Records until `stop`, and says how many samples it wrote.
fn record(
    mut writer: OpusWriter<BufWriter<File>>,
    stop: &AtomicBool,
    level: &AtomicU32,
    opened: std::sync::mpsc::SyncSender<Result<()>>,
) -> Result<u64> {
    let microphone = rodio::microphone::MicrophoneBuilder::new()
        .default_device()
        .and_then(|b| b.default_config())
        .map(|b| {
            b.prefer_channel_counts([rodio::nz!(1), rodio::nz!(2)])
                .prefer_sample_rates([rodio::nz!(48_000), rodio::nz!(44_100)])
        })
        .map_err(|e| anyhow!("no microphone: {e}"))
        .and_then(|b| {
            b.open_stream()
                .map_err(|e| anyhow!("cannot open the microphone: {e}"))
        });
    let mut microphone = match microphone {
        Ok(microphone) => {
            let _ = opened.send(Ok(()));
            microphone
        }
        Err(e) => {
            let _ = opened.send(Err(e));
            return Ok(0);
        }
    };
    let channels = usize::from(microphone.channels().get());
    let mut resampler = Resampler::new(microphone.sample_rate().get(), opus_ogg::RATE);
    let mut mono = Vec::with_capacity(960);
    let mut resampled = Vec::with_capacity(1100);
    let mut frame = Vec::with_capacity(channels);
    while !stop.load(Ordering::Relaxed) {
        // A few milliseconds at a time, to notice `stop` soon.
        for sample in microphone.by_ref().take(480 * channels) {
            frame.push(sample);
            if frame.len() == channels {
                mono.push(frame.iter().sum::<f32>() / channels as f32);
                frame.clear();
            }
        }
        if mono.is_empty() {
            // The microphone failed.
            break;
        }
        let loudest = mono.iter().fold(0f32, |m, s| m.max(s.abs())).min(1.0);
        // Non-negative floats order as their bits do.
        level.fetch_max(loudest.to_bits(), Ordering::Relaxed);
        resampler.process(&mono, &mut resampled);
        writer.write(&resampled)?;
        mono.clear();
        resampled.clear();
    }
    drop(microphone);
    let samples = writer.samples();
    writer.finish()?.into_inner().map_err(|e| e.into_error())?;
    Ok(samples)
}

/// Linear interpolation from one sample rate to another: plenty for
/// speech going to a 32 kbit/s codec.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output sample falls, counted from `last`.
    position: f64,
    last: f32,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Self {
            step: f64::from(from) / f64::from(to),
            // The first output sample is the first input sample.
            position: 1.0,
            last: 0.0,
        }
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if self.step == 1.0 {
            output.extend_from_slice(input);
            return;
        }
        // Positions run from `last` (0) through input[0] (1) onwards.
        let at = |i: usize| if i == 0 { self.last } else { input[i - 1] };
        while self.position < input.len() as f64 {
            let i = self.position as usize;
            let fraction = (self.position - i as f64) as f32;
            output.push(at(i) + (at(i + 1) - at(i)) * fraction);
            self.position += self.step;
        }
        self.position -= input.len() as f64;
        if let Some(&last) = input.last() {
            self.last = last;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_the_length_in_time() {
        let mut resampler = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        // One second in uneven pieces.
        let input = vec![0.25f32; 44_100];
        for piece in input.chunks(1_000) {
            resampler.process(piece, &mut out);
        }
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        // A constant stays constant.
        assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn the_same_rate_passes_through() {
        let mut resampler = Resampler::new(48_000, 48_000);
        let mut out = Vec::new();
        resampler.process(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
    }
}
