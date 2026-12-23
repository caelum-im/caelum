//! The cameras of Linux: through V4L2, or else through PipeWire, which has
//! those that need libcamera, as some newer laptops' do.

use std::time::Duration;

use crate::{Picture, Problem};

#[path = "pipewire.rs"]
mod pipewire;
#[path = "v4l2.rs"]
mod v4l2;

pub fn is_there() -> bool {
    v4l2::is_there() || pipewire::is_there()
}

pub enum Camera {
    V4l2(v4l2::Camera),
    PipeWire(pipewire::Camera),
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
        pipewire::Camera::open().map(Self::PipeWire)
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        match self {
            Self::V4l2(camera) => camera.next(wait),
            Self::PipeWire(camera) => camera.next(wait),
        }
    }
}
