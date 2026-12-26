// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Cameras through V4L2: those plugged in, and most built in.

use std::io;
use std::os::fd::AsFd as _;
use std::time::{Duration, Instant};

use linuxvideo::format::{PixFormat, PixelFormat};
use linuxvideo::stream::ReadStream;
use linuxvideo::{BufType, CapabilityFlags, Device};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::{Picture, Problem, convert};

/// The best first: JPEG pictures come more often a second at this size.
const FORMATS: [PixelFormat; 2] = [PixelFormat::MJPG, PixelFormat::YUYV];

pub fn is_there() -> bool {
    !found().0.is_empty()
}

/// The cameras that send pictures read here, real ones first, and why
/// others could not be asked.
fn found() -> (Vec<(Device, PixelFormat)>, Option<io::Error>) {
    let mut refused = None;
    let devices = match linuxvideo::list() {
        Ok(devices) => devices,
        Err(e) => return (Vec::new(), Some(e)),
    };
    let mut found: Vec<(bool, Device, PixelFormat)> = Vec::new();
    for device in devices {
        let asked = device.and_then(|device| {
            let about = device.capabilities()?;
            // A camera has another device for what is not a picture.
            let films = about
                .device_capabilities()
                .contains(CapabilityFlags::VIDEO_CAPTURE);
            if !films {
                return Ok(None);
            }
            let formats: Vec<PixelFormat> = device
                .formats(BufType::VIDEO_CAPTURE)
                .filter_map(|format| Some(format.ok()?.pixel_format()))
                .collect();
            let format = FORMATS.into_iter().find(|format| formats.contains(format));
            let made_up = about.driver() == "v4l2 loopback";
            Ok(format.map(|format| (made_up, device, format)))
        });
        match asked {
            Ok(camera) => found.extend(camera),
            Err(e) => {
                log::debug!("asking a video device: {e}");
                refused = Some(e);
            }
        }
    }
    found.sort_by_key(|(made_up, ..)| *made_up);
    let found = found
        .into_iter()
        .map(|(_, device, format)| (device, format));
    (found.collect(), refused)
}

pub struct Camera {
    stream: ReadStream,
    format: PixelFormat,
    width: u32,
    height: u32,
    /// How many bytes from one row to the next.
    stride: u32,
}

impl Camera {
    pub fn open() -> Result<Self, Problem> {
        let (cameras, mut refused) = found();
        for (device, format) in cameras {
            match Self::start(device, format) {
                Ok(camera) => return Ok(camera),
                Err(e) => {
                    log::warn!("starting a camera: {e}");
                    refused = Some(e);
                }
            }
        }
        Err(refused.map_or(Problem::NotThere, problem))
    }

    fn start(device: Device, wanted: PixelFormat) -> io::Result<Self> {
        let (width, height) = crate::WANTED;
        let capture = device.video_capture(PixFormat::new(width, height, wanted))?;
        let given = capture.format();
        if given.pixel_format() != wanted {
            return Err(io::Error::other("it sends another format than it said"));
        }
        let (width, height) = (given.width(), given.height());
        let stride = given.bytes_per_line();
        Ok(Self {
            stream: capture.into_stream()?,
            format: wanted,
            width,
            height,
            stride,
        })
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, Problem> {
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).map_err(|e| Problem::Other(e.into()))?;
            let mut fds = [PollFd::from_borrowed_fd(self.stream.as_fd(), PollFlags::IN)];
            match poll(&mut fds, Some(&left)) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(problem(e.into())),
            }
        }
        let (format, width, height) = (self.format, self.width, self.height);
        let stride = self.stride;
        self.stream
            .dequeue(|data| {
                if data.is_error() {
                    return Ok(None);
                }
                let picture = match format {
                    PixelFormat::MJPG => convert::jpeg(&data),
                    _ => convert::yuyv(&data, width, height, stride),
                };
                Ok(picture
                    .inspect_err(|e| log::debug!("a broken picture: {e:#}"))
                    .ok())
            })
            .map_err(problem)
    }
}

fn problem(error: io::Error) -> Problem {
    match error.kind() {
        io::ErrorKind::PermissionDenied => Problem::NotAllowed,
        io::ErrorKind::ResourceBusy => Problem::Busy,
        io::ErrorKind::NotFound => Problem::NotThere,
        _ => Problem::Other(error.into()),
    }
}
