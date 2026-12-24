//! What calls use of the computer: the system's microphone and speakers, and
//! the camera and the screen through `anemo-camera`.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use anemo_call::Devices;
use anemo_call::picture::{self, I420};
use anemo_call::sound::{Ringing, System};
use anemo_ui::CallDevice;

/// What is said to the user when something does not work.
fn told(problem: impl std::fmt::Display + std::fmt::Debug) -> String {
    log::warn!("pictures for a call: {problem:?}");
    problem.to_string()
}

fn readable(picture: Option<anemo_camera::Picture>) -> Option<I420> {
    picture.and_then(|p| {
        I420::from_bgra(p.width, p.height, &p.bgra)
            .inspect_err(|e| log::debug!("a picture for a call: {e:#}"))
            .ok()
    })
}

struct Camera(anemo_camera::Camera);

impl picture::Camera for Camera {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        self.0.next(wait).map(readable).map_err(told)
    }
}

struct Screen(anemo_camera::Screen);

impl picture::Camera for Screen {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        self.0.next(wait).map(readable).map_err(told)
    }

    fn is_over(&self) -> bool {
        self.0.is_over()
    }
}

#[derive(Default)]
pub struct DesktopCalls(RefCell<Option<Ringing>>);

impl CallDevice for DesktopCalls {
    fn devices(&self) -> Devices {
        Devices {
            sound: Arc::new(System),
            camera: Some(Arc::new(|| {
                let camera = anemo_camera::Camera::open().map_err(told)?;
                Ok(Box::new(Camera(camera)))
            })),
            screen: Some(Arc::new(|| {
                let screen = anemo_camera::Screen::choose().map_err(told)?;
                Ok(screen.map(|screen| Box::new(Screen(screen)) as Box<dyn picture::Camera>))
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
