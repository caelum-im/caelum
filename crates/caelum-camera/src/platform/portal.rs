// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The screens and windows of Linux: the desktop's portal asks the user
//! which, and PipeWire has the pictures.

use std::cell::Cell;
use std::future::poll_fn;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use anyhow::anyhow;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError};
use futures_util::{FutureExt as _, StreamExt as _};

use super::pipewire::Capture;
use super::pipewire::sound::Sound;
use crate::{Listen, Picture, ScreenProblem};

type Session = ashpd::desktop::Session<Screencast>;

pub struct Screen {
    capture: Capture,
    /// Done once the desktop ended it, as its own buttons can.
    closed: Pin<Box<dyn Future<Output = ()>>>,
    session: Rc<Session>,
    over: bool,
    /// All of a screen, whose sound is everything that plays. Whose window
    /// it is otherwise, the portal does not tell.
    whole: bool,
    sound: Option<Sound>,
}

impl Screen {
    pub fn choose() -> Result<Option<Self>, ScreenProblem> {
        if !super::pipewire::is_installed() {
            return Err(ScreenProblem::NotSupported);
        }
        async_io::block_on(choose())
    }

    pub fn next(&mut self, wait: Duration) -> Result<Option<Picture>, ScreenProblem> {
        self.over = self.over || self.closed.as_mut().now_or_never().is_some();
        if self.is_over() {
            return Ok(None);
        }
        let next = self.capture.next(wait);
        next.map_err(|why| ScreenProblem::Other(anyhow!("PipeWire: {why}")))
    }

    pub fn listen(&mut self, to: Listen) -> bool {
        if self.whole {
            self.sound = Sound::start(to);
        }
        self.sound.is_some()
    }

    pub fn is_over(&self) -> bool {
        self.over || self.capture.is_over()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // The desktop shows that the screen is shared until then.
        if let Err(e) = async_io::block_on(self.session.close()) {
            log::debug!("the portal's session: {e}");
        }
    }
}

/// Waits until the desktop ends the session, or went away itself. Says when
/// it `listens`.
async fn closed(session: Rc<Session>, listens: Rc<Cell<bool>>) {
    let closed = session.receive_closed().await;
    listens.set(true);
    match closed {
        Ok(mut closed) => {
            closed.next().await;
        }
        Err(e) => {
            log::debug!("the portal's session: {e}");
            std::future::pending().await
        }
    }
}

async fn choose() -> Result<Option<Screen>, ScreenProblem> {
    let portal = Screencast::new().await.map_err(problem)?;
    let kinds = portal.available_source_types().await.map_err(problem)?;
    let cursors = portal.available_cursor_modes().await.unwrap_or_default();
    let session = portal
        .create_session(Default::default())
        .await
        .map_err(problem)?;
    let session = Rc::new(session);
    let listens = Rc::new(Cell::new(false));
    let mut closed = Box::pin(closed(session.clone(), listens.clone()));
    // Nothing else is answered on the connection while that is under way.
    let over = poll_fn(|cx| match closed.as_mut().poll(cx) {
        Poll::Ready(()) => Poll::Ready(true),
        Poll::Pending if listens.get() => Poll::Ready(false),
        Poll::Pending => Poll::Pending,
    });
    if over.await {
        return Ok(None);
    }
    let options = SelectSourcesOptions::default()
        .set_multiple(false)
        .set_sources(kinds & (SourceType::Monitor | SourceType::Window))
        .set_persist_mode(PersistMode::DoNot)
        // Others are to see what the user points at.
        .set_cursor_mode(
            cursors
                .contains(CursorMode::Embedded)
                .then_some(CursorMode::Embedded),
        );
    let selected = portal.select_sources(&session, options).await;
    selected.map_err(problem)?;
    let started = portal.start(&session, None, Default::default()).await;
    let chosen = match started.and_then(|request| request.response()) {
        Ok(chosen) => chosen,
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return Ok(None),
        Err(e) => return Err(problem(e)),
    };
    let Some(stream) = chosen.streams().first() else {
        return Ok(None);
    };
    let remote = portal
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(problem)?;
    let capture =
        Capture::of_screen(remote, stream.pipe_wire_node_id()).map_err(ScreenProblem::Other)?;
    Ok(Some(Screen {
        capture,
        closed,
        session,
        over: false,
        whole: stream.source_type() == Some(SourceType::Monitor),
        sound: None,
    }))
}

fn problem(error: ashpd::Error) -> ScreenProblem {
    match error {
        ashpd::Error::PortalNotFound(_) | ashpd::Error::RequiresVersion(..) => {
            ScreenProblem::NotSupported
        }
        other => ScreenProblem::Other(other.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Needs the desktop of `scripts/try-screen.py`: see the README.
    #[test]
    #[ignore]
    fn a_screen_is_shared_until_either_side_ends_it() {
        assert!(Screen::choose().unwrap().is_none(), "the user declined");
        // The desktop ends the first, and the second closes.
        for lasts in [2..6, 8..14] {
            let mut screen = Screen::choose().unwrap().expect("a screen");
            let started = Instant::now();
            let mut pictures = 0;
            while !screen.is_over() {
                assert!(started.elapsed().as_secs() < lasts.end, "it goes on");
                let Some(picture) = screen.next(Duration::from_millis(200)).unwrap() else {
                    continue;
                };
                pictures += 1;
                assert_eq!((picture.width, picture.height), (1366, 768));
                // The pattern begins with light gray, and has blue on the
                // right.
                let gray = &picture.bgra[..3];
                assert!(gray.iter().all(|c| c.abs_diff(gray[0]) < 3 && *c > 150));
                let [b, g, r, 255] = picture.bgra[1360 * 4..][..4] else {
                    panic!("see-through");
                };
                assert!(b > 150 && g < 50 && r < 50, "{b} {g} {r}");
            }
            let took = started.elapsed().as_secs();
            assert!(lasts.contains(&took), "it ended after {took} s");
            assert!(pictures > 20, "only {pictures} pictures");
        }
    }
}
