// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What calls use of the computer: the system's microphone and speakers, and
//! the camera and the screen through `caelum-camera`.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use caelum_call::Devices;
use caelum_call::picture::{self, I420};
use caelum_call::sound::{Ringing, System};
use caelum_ui::CallDevice;

/// What is said to the user when something does not work.
fn told(problem: impl std::fmt::Display + std::fmt::Debug) -> String {
    log::warn!("pictures for a call: {problem:?}");
    problem.to_string()
}

fn readable(picture: Option<caelum_camera::Picture>) -> Option<I420> {
    picture.and_then(|p| {
        I420::from_bgra(p.width, p.height, &p.bgra)
            .inspect_err(|e| log::debug!("a picture for a call: {e:#}"))
            .ok()
    })
}

struct Camera(caelum_camera::Camera);

impl picture::Camera for Camera {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        self.0.next(wait).map(readable).map_err(told)
    }
}

struct Screen(caelum_camera::Screen);

impl picture::Camera for Screen {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        self.0.next(wait).map(readable).map_err(told)
    }

    fn is_over(&self) -> bool {
        self.0.is_over()
    }

    fn listen(&mut self, to: picture::Listen) -> bool {
        const { assert!(caelum_camera::SOUND_RATE == caelum_call::sound::RATE) };
        self.0.listen(to)
    }
}

#[derive(Default)]
pub struct DesktopCalls(RefCell<Option<Ringing>>);

impl CallDevice for DesktopCalls {
    fn devices(&self) -> Devices {
        Devices {
            sound: Arc::new(System),
            camera: Some(Arc::new(|| {
                let camera = caelum_camera::Camera::open().map_err(told)?;
                Ok(Box::new(Camera(camera)))
            })),
            screen: Some(Arc::new(|| {
                let screen = caelum_camera::Screen::choose().map_err(told)?;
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::*;

    /// Needs the desktop of `scripts/try-screen.py`: see the README.
    #[test]
    #[ignore]
    fn what_caelum_plays_does_not_go_out_with_the_screen() {
        assert!(caelum_camera::Screen::choose().unwrap().is_none());
        let mut screen = caelum_camera::Screen::choose().unwrap().expect("a screen");
        let loudest = Arc::new(Mutex::new(0f32));
        let to = loudest.clone();
        let listens = screen.listen(Arc::new(move |samples: &[f32]| {
            let mut loudest = to.lock().unwrap();
            *loudest = samples.iter().fold(*loudest, |most, s| most.max(s.abs()));
        }));
        assert!(listens);
        let ringing = Ringing::start();
        std::thread::sleep(Duration::from_millis(2500));
        let own = std::mem::take(&mut *loudest.lock().unwrap());
        // It plays, and the same way from another program is heard.
        let streams = Command::new("pw-cli").args(["ls", "Node"]).output();
        let streams = String::from_utf8(streams.unwrap().stdout).unwrap();
        assert!(streams.contains("Stream/Output/Audio"), "{streams}");
        assert!(own < 0.001, "{own}");
        let mut noise = Command::new("aplay")
            .args(["-q", "-f", "S16_LE", "-r", "48000", "/dev/urandom"])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        noise.kill().unwrap();
        noise.wait().unwrap();
        drop(ringing);
        assert!(*loudest.lock().unwrap() > 0.1);
    }
}
