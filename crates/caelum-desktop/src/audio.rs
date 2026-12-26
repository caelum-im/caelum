// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The UI's audio through `caelum-audio`.

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use caelum_ui::{AudioDevice, AudioTask, PlaybackStatus};

/// Shared with the videos, so there is one sound device.
pub struct DesktopAudio(pub Rc<caelum_audio::Audio>);

pub fn ms(d: Duration) -> u64 {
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
        caelum_audio::RECORDING_EXTENSION.to_owned()
    }

    fn start_recording(&self, path: &Path) -> AudioTask<()> {
        let started = self.0.start_recording(path);
        let started = started.map_err(|e| format!("Could not record: {e:#}"));
        Box::pin(std::future::ready(started))
    }

    fn level(&self) -> f32 {
        self.0.level()
    }

    fn finish_recording(&self) -> AudioTask<u64> {
        let length = self.0.finish_recording().map(ms);
        Box::pin(std::future::ready(length.map_err(|e| format!("{e:#}"))))
    }

    fn cancel_recording(&self) {
        self.0.cancel_recording();
    }
}
