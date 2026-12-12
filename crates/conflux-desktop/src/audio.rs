//! The UI's audio through `conflux-audio`.

use std::path::Path;
use std::time::Duration;

use conflux_ui::{AudioDevice, PlaybackStatus};

pub struct DesktopAudio(conflux_audio::Audio);

impl DesktopAudio {
    pub fn new() -> Self {
        Self(conflux_audio::Audio::new())
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

impl AudioDevice for DesktopAudio {
    fn play(&self, path: &Path) -> Result<(), String> {
        self.0.play(path).map_err(|e| format!("{e:#}"))
    }

    fn pause(&self) {
        self.0.pause();
    }

    fn resume(&self) {
        self.0.resume();
    }

    fn stop(&self) {
        self.0.stop();
    }

    fn seek(&self, position_ms: u64) {
        if let Err(e) = self.0.seek(Duration::from_millis(position_ms)) {
            log::warn!("{e:#}");
        }
    }

    fn status(&self) -> Option<PlaybackStatus> {
        self.0.status().map(|s| PlaybackStatus {
            position_ms: ms(s.position),
            duration_ms: s.duration.map(ms),
            playing: s.playing,
            finished: s.finished,
        })
    }

    fn recording_extension(&self) -> String {
        conflux_audio::RECORDING_EXTENSION.to_owned()
    }

    fn start_recording(&self, path: &Path) -> Result<(), String> {
        self.0
            .start_recording(path)
            .map_err(|e| format!("Could not record: {e:#}"))
    }

    fn level(&self) -> f32 {
        self.0.level()
    }

    fn finish_recording(&self) -> Result<u64, String> {
        self.0
            .finish_recording()
            .map(ms)
            .map_err(|e| format!("{e:#}"))
    }

    fn cancel_recording(&self) {
        self.0.cancel_recording();
    }
}
