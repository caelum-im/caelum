// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The cameras and screens of Linux. Cameras come through V4L2, or else through PipeWire, which has
//! those that need libcamera, as some newer laptops' do.

use std::time::Duration;

use crate::{Picture, Problem};

#[path = "pipewire.rs"]
mod pipewire;
#[path = "portal.rs"]
mod portal;
#[path = "v4l2.rs"]
mod v4l2;

pub use portal::Screen;

pub fn is_there() -> bool {
    v4l2::is_there() || pipewire::is_there()
}

pub enum Camera {
    V4l2(v4l2::Camera),
    PipeWire(pipewire::Capture),
}

impl Camera {
    pub fn open() -> Result<Self, Problem> {
        let first = match v4l2::Camera::open() {
            Ok(camera) => return Ok(Self::V4l2(camera)),
            Err(problem) => problem,
        };
        // Its server answers in a moment, so nothing waits for a camera that
        // is not there.
        if !pipewire::is_there() {
            return Err(first);
        }
        pipewire::Capture::of_camera().map(Self::PipeWire)
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        match self {
            Self::V4l2(camera) => camera.next(wait),
            Self::PipeWire(camera) => Ok(camera.next(wait)?),
        }
    }
}
