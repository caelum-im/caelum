//! What calls use of the computer: the system's microphone and speakers, and
//! the camera through `anemo-camera`.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use anemo_call::Devices;
use anemo_call::picture::{self, I420};
use anemo_call::sound::{Ringing, System};
use anemo_ui::CallDevice;

struct Camera(anemo_camera::Camera);

impl picture::Camera for Camera {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        let picture = self.0.next(wait).map_err(|problem| {
            log::warn!("the camera: {problem:?}");
            problem.to_string()
        })?;
        Ok(picture.and_then(|p| {
            I420::from_bgra(p.width, p.height, &p.bgra)
                .inspect_err(|e| log::debug!("a picture of the camera: {e:#}"))
                .ok()
        }))
    }
}

#[derive(Default)]
pub struct DesktopCalls(RefCell<Option<Ringing>>);

impl CallDevice for DesktopCalls {
    fn devices(&self) -> Devices {
        Devices {
            sound: Arc::new(System),
            camera: Some(Arc::new(|| {
                let camera = anemo_camera::Camera::open().map_err(|problem| {
                    log::warn!("the camera: {problem:?}");
                    problem.to_string()
                })?;
                Ok(Box::new(Camera(camera)))
            })),
            network: Default::default(),
            relayed: false,
        }
    }

    fn ring(&self, on: bool) {
        let mut ringing = self.0.borrow_mut();
        if !on {
            ringing.take();
        } else if ringing.is_none() {
            *ringing = Some(Ringing::start());
        }
    }
}
