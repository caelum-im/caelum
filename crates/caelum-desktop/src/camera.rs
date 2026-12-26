// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Scanning QR codes with the computer's camera, through `caelum-camera`. The
//! UI shows what it sees.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caelum_camera::{Camera, Picture, Problem};
use caelum_ui::{CameraShows, CameraView, QrScanner, VideoFrame};

/// How long to wait for a picture before looking whether the user left.
const WAIT: Duration = Duration::from_millis(200);
/// A camera that shows nothing for this long does not work.
const PATIENCE: Duration = Duration::from_secs(10);
/// How wide the picture shows at most, in the screen's pixels.
const SHOWN: u32 = 960;

/// The scanner, which knows whether there is a camera now.
pub fn scanner() -> QrScanner {
    QrScanner {
        is_there: Some(Arc::new(caelum_camera::is_there)),
        ..with(Camera::open, Camera::next)
    }
}

/// One opening of the camera. It gives one answer, and is over then.
struct Scan {
    over: AtomicBool,
    scanned: async_channel::Sender<Option<Vec<u8>>>,
    shows: async_channel::Sender<CameraShows>,
}

impl Scan {
    fn is_over(&self) -> bool {
        self.over.load(Ordering::Acquire)
    }

    fn answer(&self, code: Option<Vec<u8>>) {
        if !self.over.swap(true, Ordering::AcqRel) {
            self.scanned.try_send(code).ok();
            self.shows.try_send(CameraShows::Closed).ok();
        }
    }

    /// Looks for a code until there is one or the user leaves.
    fn run<C>(
        &self,
        open: impl FnOnce() -> Result<C, Problem>,
        next: impl Fn(&mut C, Duration) -> Result<Option<Picture>, Problem>,
    ) -> Result<(), Problem> {
        let mut camera = open()?;
        let mut last = Instant::now();
        while !self.is_over() {
            let Some(picture) = next(&mut camera, WAIT)? else {
                if last.elapsed() > PATIENCE {
                    return Err(Problem::Other(anyhow::anyhow!("no picture came")));
                }
                continue;
            };
            last = Instant::now();
            // Left out while the window is busy with earlier ones.
            if self.shows.is_empty() {
                let Picture {
                    width,
                    height,
                    bgra,
                } = picture.mirror(SHOWN);
                let frame = VideoFrame {
                    width,
                    height,
                    bgra,
                };
                self.shows.try_send(CameraShows::Picture(frame)).ok();
            }
            let (width, height) = (picture.width as usize, picture.height as usize);
            if let Some(code) = caelum_image::qr::read(&picture.luma(), width, height, width) {
                self.answer(Some(code));
            }
        }
        Ok(())
    }
}

/// A scanner for the camera that `open` turns on and `next` asks for
/// pictures.
fn with<C: 'static>(
    open: fn() -> Result<C, Problem>,
    next: fn(&mut C, Duration) -> Result<Option<Picture>, Problem>,
) -> QrScanner {
    let (scanned_tx, scanned) = async_channel::unbounded();
    let (shows_tx, shows) = async_channel::unbounded();
    let current: Arc<Mutex<Option<Arc<Scan>>>> = Arc::default();
    let close = {
        let current = current.clone();
        move || {
            let scan = current.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(scan) = scan {
                scan.answer(None);
            }
        }
    };
    let close = Rc::new(close);
    let close_earlier = close.clone();
    let open = move || {
        close_earlier();
        let scan = Arc::new(Scan {
            over: AtomicBool::new(false),
            scanned: scanned_tx.clone(),
            shows: shows_tx.clone(),
        });
        let running = scan.clone();
        scan.shows.try_send(CameraShows::Starting).ok();
        std::thread::Builder::new()
            .name("qr-scanner".into())
            .spawn(move || {
                if let Err(problem) = running.run(open, next) {
                    log::warn!("the camera: {problem:?}");
                    if !running.is_over() {
                        let problem = CameraShows::Problem(problem.to_string());
                        running.shows.try_send(problem).ok();
                    }
                }
            })
            .map_err(|e| {
                log::warn!("starting the scanner: {e}");
                scan.answer(None);
                "The camera does not open.".to_owned()
            })?;
        *current.lock().unwrap_or_else(|e| e.into_inner()) = Some(scan);
        Ok(())
    };
    QrScanner {
        open: Arc::new(open),
        scanned,
        view: Some(CameraView { shows, close }),
        is_there: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A camera that sees a code after a while.
    fn sees_a_code(seen: &mut u32, _: Duration) -> Result<Option<Picture>, Problem> {
        *seen += 1;
        std::thread::sleep(Duration::from_millis(10));
        let code = qrcode::QrCode::new(b"MATRIX\x02").unwrap();
        let side = code.width() * 6 + 80;
        let colors = code.to_colors();
        let mut bgra = Vec::new();
        for y in 0..side {
            for x in 0..side {
                let at = |n: usize| n.checked_sub(40).map(|n| n / 6);
                let dark = *seen > 20
                    && at(x).zip(at(y)).is_some_and(|(x, y)| {
                        x < code.width()
                            && y < code.width()
                            && colors[y * code.width() + x] == qrcode::Color::Dark
                    });
                let shade = if dark { 30 } else { 220 };
                bgra.extend([shade, shade, shade, 255]);
            }
        }
        Ok(Some(Picture {
            width: side as u32,
            height: side as u32,
            bgra,
        }))
    }

    fn sees_nothing(_: &mut u32, wait: Duration) -> Result<Option<Picture>, Problem> {
        std::thread::sleep(wait);
        Ok(None)
    }

    #[test]
    fn a_code_closes_the_camera() {
        let scanner = with(|| Ok(0), sees_a_code);
        (scanner.open)().unwrap();
        let shows = &scanner.view.as_ref().unwrap().shows;
        assert!(matches!(shows.recv_blocking(), Ok(CameraShows::Starting)));
        let code = scanner.scanned.recv_blocking().unwrap();
        assert_eq!(code.as_deref(), Some(&b"MATRIX\x02"[..]));
        let rest: Vec<_> = std::iter::from_fn(|| match shows.recv_blocking().unwrap() {
            CameraShows::Closed => None,
            shows => Some(shows),
        })
        .collect();
        assert!(!rest.is_empty());
        assert!(rest.iter().all(|s| matches!(s, CameraShows::Picture(_))));
    }

    #[test]
    fn the_user_closes_the_camera_once() {
        let scanner = with(|| Ok(0), sees_nothing);
        let view = scanner.view.as_ref().unwrap();
        (scanner.open)().unwrap();
        (view.close)();
        (view.close)();
        assert_eq!(scanner.scanned.recv_blocking().unwrap(), None);
        assert!(scanner.scanned.is_empty());

        // Without a camera it says so, and stays until the user leaves.
        let scanner = with::<u32>(|| Err(Problem::NotThere), sees_nothing);
        let view = scanner.view.as_ref().unwrap();
        (scanner.open)().unwrap();
        let starting = view.shows.recv_blocking();
        assert!(matches!(starting, Ok(CameraShows::Starting)));
        let problem = view.shows.recv_blocking();
        assert!(matches!(problem, Ok(CameraShows::Problem(_))));
        assert!(scanner.scanned.is_empty());
        (view.close)();
        assert_eq!(scanner.scanned.recv_blocking().unwrap(), None);
    }
}
