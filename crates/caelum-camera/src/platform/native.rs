// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The cameras and screens of macOS and Windows.

use std::time::Duration;

use anyhow::anyhow;
use cameras::{Error, PixelFormat, Resolution, StreamConfig};

use crate::{Picture, Problem, convert};

#[cfg_attr(target_os = "macos", path = "screencapturekit.rs")]
#[cfg_attr(target_os = "windows", path = "graphics_capture.rs")]
mod screen;

pub use screen::Screen;

/// Listing the cameras, as below, makes macOS ask the user.
#[cfg(target_os = "macos")]
pub fn is_there() -> bool {
    use objc2_av_foundation::{AVCaptureDevice, AVMediaTypeVideo};
    unsafe {
        AVMediaTypeVideo
            .is_some_and(|video| AVCaptureDevice::defaultDeviceWithMediaType(video).is_some())
    }
}

#[cfg(target_os = "windows")]
pub fn is_there() -> bool {
    cameras::devices().is_ok_and(|devices| !devices.is_empty())
}

pub struct Camera(cameras::Camera);

impl Camera {
    pub fn open() -> Result<Self, Problem> {
        let devices = cameras::devices().map_err(problem)?;
        let device = devices.first().ok_or(Problem::NotThere)?;
        let config = StreamConfig {
            resolution: Resolution {
                width: crate::WANTED.0,
                height: crate::WANTED.1,
            },
            framerate: 30,
            // What Windows makes of any camera's pictures; macOS always
            // sends BGRA.
            pixel_format: PixelFormat::Nv12,
        };
        cameras::open(device, config).map(Self).map_err(problem)
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        let frame = match cameras::next_frame(&self.0, wait) {
            Ok(frame) => frame,
            Err(Error::Timeout) => return Ok(None),
            Err(e) => return Err(problem(e)),
        };
        let (width, height, stride) = (frame.width, frame.height, frame.stride);
        let picture = match frame.pixel_format {
            PixelFormat::Bgra8 => convert::bgra(&frame.plane_primary, width, height, stride),
            PixelFormat::Nv12 => convert::nv12(
                &frame.plane_primary,
                &frame.plane_secondary,
                width,
                height,
                stride,
            ),
            PixelFormat::Yuyv => convert::yuyv(&frame.plane_primary, width, height, stride),
            PixelFormat::Mjpeg => convert::jpeg(&frame.plane_primary),
            other => return Err(Problem::Other(anyhow!("pictures in {other:?}"))),
        };
        Ok(picture
            .inspect_err(|e| log::debug!("a broken picture: {e:#}"))
            .ok())
    }
}

fn problem(error: Error) -> Problem {
    match error {
        Error::PermissionDenied => Problem::NotAllowed,
        Error::DeviceInUse => Problem::Busy,
        Error::DeviceNotFound(_) => Problem::NotThere,
        other => Problem::Other(other.into()),
    }
}
