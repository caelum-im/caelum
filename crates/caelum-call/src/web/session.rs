// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A call between two, in the browser.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use async_channel::Sender;
use tokio::sync::mpsc;
use web_sys::MediaStreamTrack;

use super::media::{Asked, Own, Problem, Voice, ask_for_screen};
use super::peer::{self, Input, Peer};
use super::view::View;
use super::{Devices, describe};
use crate::{CallDescription, Event, IceCandidate, Kind, SdpKind, Setup, Source};

enum Do {
    Describe(CallDescription),
    Candidates(Vec<IceCandidate>),
    Sound(bool),
    Camera(bool),
    /// The question which, or none to share no longer.
    Screen(Option<Asked>),
    TakeScreen,
}

struct Shared {
    /// What the other side sends, by its line.
    voices: RefCell<HashMap<String, Voice>>,
    theirs: Arc<View>,
    their_screen: Arc<View>,
    own: Arc<View>,
    problem: Problem,
}

/// A call between two, which ends when this is dropped.
pub struct Call {
    tasks: mpsc::UnboundedSender<Do>,
    shared: Rc<Shared>,
}

impl Call {
    /// The call, and what runs it: on tokio, or in the browser.
    pub fn new(
        _: Devices,
        setup: Setup,
        events: Sender<Event>,
    ) -> (Self, impl Future<Output = ()> + 'static) {
        let (tasks, todo) = mpsc::unbounded_channel();
        let shared = Rc::new(Shared {
            voices: RefCell::default(),
            theirs: View::new(),
            their_screen: View::new(),
            own: View::new(),
            problem: Problem::default(),
        });
        let running = run(setup, events, shared.clone(), todo);
        (Self { tasks, shared }, running)
    }

    /// What the other side offers or answers.
    pub fn describe(&self, description: CallDescription) {
        self.send(Do::Describe(description));
    }

    /// More addresses of the other side.
    pub fn add_candidates(&self, candidates: Vec<IceCandidate>) {
        self.send(Do::Candidates(candidates));
    }

    pub fn set_sound(&self, on: bool) {
        self.send(Do::Sound(on));
    }

    /// Turns the camera on or off, answered by [`Event::Camera`].
    pub fn set_camera(&self, on: bool) {
        self.send(Do::Camera(on));
    }

    /// Shares a screen the user chooses, or no longer, answered by
    /// [`Event::Screen`]. It takes the place of the camera's pictures unless
    /// the other side takes both.
    pub fn set_screen(&self, on: bool) {
        self.send(Do::Screen(on.then(ask_for_screen)));
    }

    /// The other side takes a screen beside the camera's pictures.
    pub fn take_screen(&self) {
        self.send(Do::TakeScreen);
    }

    /// The other side's picture.
    pub fn theirs(&self) -> &Arc<View> {
        &self.shared.theirs
    }

    /// The screen the other side shares beside that.
    pub fn their_screen(&self) -> &Arc<View> {
        &self.shared.their_screen
    }

    /// What the user shows: what the camera sees, or their screen.
    pub fn own(&self) -> &Arc<View> {
        &self.shared.own
    }

    /// How loud the other side speaks, from 0 to 1.
    pub fn level(&self) -> f32 {
        let voices = self.shared.voices.borrow();
        voices.values().map(Voice::level).fold(0., f32::max)
    }

    /// What does not work with the microphone or the speakers, for the user.
    pub fn problem(&self) -> Option<String> {
        self.shared.problem.borrow().clone()
    }

    fn send(&self, task: Do) {
        // Once it has ended nothing is to do.
        let _ = self.tasks.send(task);
    }
}

struct Session {
    peer: Peer,
    events: Sender<Event>,
    shared: Rc<Shared>,
    /// This side offered first. Where both offer at once later, its offer
    /// stands.
    first: bool,
    own: Own,
    /// The camera is to come back on once they stop sharing.
    camera_after: bool,
    /// An offer waits for its answer.
    offered: bool,
    /// It is to start over, and may be lost with the network. Another one is
    /// as good.
    restarting: bool,
    /// The other side takes each track over a connection of its own, as those
    /// do that know nothing of starting over.
    apart: bool,
    connected: bool,
    /// The other side takes a screen beside the camera's pictures, and gets
    /// one.
    takes_screen: bool,
    beside: bool,
    /// There are lines for pictures and for a screen, and this side can send
    /// in them without another offer.
    pictures: Line,
    screen: Line,
}

#[derive(Clone, Copy, Default)]
struct Line {
    there: bool,
    sends: bool,
}

async fn run(
    setup: Setup,
    events: Sender<Event>,
    shared: Rc<Shared>,
    mut todo: mpsc::UnboundedReceiver<Do>,
) {
    let (mut own, mut news) = Own::new(setup.sound, shared.own.clone(), shared.problem.clone());
    own.start(setup.pictures);
    // Browsers tell pages the device's own addresses only once the user let
    // them have the microphone, and without those two devices in one network
    // may not find each other.
    let mut early = Vec::new();
    let mut unknown = 1 + usize::from(setup.pictures);
    while unknown > 0 {
        tokio::select! {
            task = todo.recv() => match task {
                Some(task) => early.push(task),
                None => return,
            },
            Some(news) = news.recv() => {
                unknown -= 1;
                if let Some((Source::Camera, camera)) = own.hear(news) {
                    let _ = events.try_send(Event::Camera(camera));
                }
            }
        }
    }
    let (peer, mut output) = Peer::start(peer::Config {
        servers: setup.servers,
        both_ways: true,
        frames: None,
    });
    let mut session = Session {
        peer,
        events,
        shared,
        first: setup.offers,
        own,
        camera_after: false,
        offered: false,
        restarting: false,
        apart: false,
        connected: false,
        takes_screen: false,
        beside: false,
        pictures: Line::default(),
        screen: Line::default(),
    };
    session.supply_sound();
    session.supply_pictures();
    if setup.offers {
        session.offer(match session.own.is_filming() {
            true => &[Source::Microphone, Source::Camera],
            false => &[Source::Microphone],
        });
    }
    for task in early {
        session.carry_out(task);
    }
    loop {
        tokio::select! {
            task = todo.recv() => match task {
                Some(task) => session.carry_out(task),
                None => break,
            },
            event = output.recv() => {
                let Some(event) = event else { break };
                let over = matches!(event, peer::Event::Ended(_));
                session.event(event);
                if over { break }
            }
            Some(news) = news.recv() => session.hear(news),
        }
    }
    session.shared.voices.borrow_mut().clear();
    session.shared.theirs.show(None);
    session.shared.their_screen.show(None);
    session.shared.own.show(None);
}

impl Session {
    fn emit(&self, event: Event) {
        // The UI is gone if this fails, and the call ends with it.
        let _ = self.events.try_send(event);
    }

    fn supply_sound(&mut self) {
        let track = self.own.sounds();
        self.peer.send(Input::Send(Source::Microphone, track));
    }

    /// What goes where the camera's pictures do, which is the screen for those
    /// who do not know of one beside them, and that one.
    fn shown(&self) -> [Option<MediaStreamTrack>; 2] {
        match self.beside {
            true => [Source::Camera, Source::Screen].map(|source| self.own.track(source)),
            false => [self.own.pictures(), None],
        }
    }

    fn supply_pictures(&self) {
        let [pictures, screen] = self.shown();
        self.peer.send(Input::Send(Source::Camera, pictures));
        self.peer.send(Input::Send(Source::Screen, screen));
    }

    fn offer(&mut self, sources: &'static [Source]) {
        self.offered = true;
        self.peer.send(Input::Offer(sources));
    }

    /// Offers to send pictures where that is not agreed on yet, and where
    /// the other side did not want them only if it is to be asked `again`.
    fn offer_pictures(&mut self, again: bool) {
        let [pictures, screen] = self.shown();
        let missing = |line: Line| !line.sends && (again || !line.there);
        let camera = pictures.is_some() && missing(self.pictures);
        let screen = screen.is_some() && missing(self.screen);
        if !self.connected || self.offered {
            return;
        }
        match (camera, screen) {
            (true, true) => self.offer(&[Source::Camera, Source::Screen]),
            (true, false) => self.offer(&[Source::Camera]),
            (false, true) => self.offer(&[Source::Screen]),
            (false, false) => {}
        }
    }

    /// Has the shared screen go out where the camera's pictures would.
    fn share_instead(&mut self) {
        self.beside = false;
        self.supply_pictures();
        self.camera_after = self.own.is_filming();
        if self.camera_after {
            self.own.set_pictures(false);
            self.emit(Event::Camera(Ok(false)));
        }
    }

    fn end_screen(&mut self) {
        self.own.set_screen(None);
        self.beside = false;
        self.supply_pictures();
        self.supply_sound();
    }

    /// Turns the camera back on that went off for the screen.
    fn camera_again(&mut self) {
        if std::mem::take(&mut self.camera_after) {
            self.own.set_pictures(true);
        }
    }

    fn carry_out(&mut self, task: Do) {
        match task {
            Do::Describe(description) => {
                let offers = description.kind == SdpKind::Offer;
                if offers && self.offered && self.first {
                    log::debug!("call: both sides offer at once");
                    return;
                }
                self.offered = false;
                self.restarting = false;
                self.apart = !description.sdp.contains("a=group:BUNDLE");
                self.peer.send(Input::Remote {
                    kind: description.kind,
                    sdp: description.sdp,
                });
            }
            Do::Candidates(candidates) => {
                for one in candidates {
                    self.peer.send(Input::Candidate(one));
                }
            }
            Do::Sound(on) => self.own.set_sound(on),
            Do::Camera(on) => {
                if on && self.own.is_sharing() && !self.beside {
                    self.camera_after = false;
                    self.end_screen();
                    self.emit(Event::Screen(Ok(false)));
                }
                self.own.set_pictures(on);
                if !on {
                    self.supply_pictures();
                    self.emit(Event::Camera(Ok(false)));
                }
            }
            Do::Screen(Some(asked)) => self.own.set_screen(Some(asked)),
            Do::Screen(None) => {
                self.end_screen();
                self.emit(Event::Screen(Ok(false)));
                self.camera_again();
            }
            Do::TakeScreen => self.takes_screen = true,
        }
    }

    fn hear(&mut self, news: super::media::News) {
        let Some((source, there)) = self.own.hear(news) else {
            return;
        };
        match source {
            Source::Microphone | Source::ScreenSound => return self.supply_sound(),
            Source::Camera => {
                self.supply_pictures();
                self.emit(Event::Camera(there));
            }
            Source::Screen if self.own.is_sharing() => {
                if self.takes_screen {
                    self.beside = true;
                    self.supply_pictures();
                } else {
                    self.share_instead();
                }
                self.supply_sound();
                self.emit(Event::Screen(there));
                if self.own.track(Source::ScreenSound).is_some() {
                    self.emit(Event::ScreenSound);
                }
            }
            Source::Screen => {
                self.end_screen();
                self.emit(Event::Screen(there));
                self.camera_again();
            }
        }
        self.offer_pictures(true);
    }

    fn event(&mut self, event: peer::Event) {
        match event {
            peer::Event::Description { kind, sdp } => {
                self.emit(Event::Description(CallDescription { kind, sdp }));
            }
            peer::Event::Candidate(candidate) => self.emit(Event::Candidates {
                candidates: vec![candidate],
                last: false,
            }),
            peer::Event::AllCandidates => self.emit(Event::Candidates {
                candidates: Vec::new(),
                last: true,
            }),
            peer::Event::Agreed {
                pictures,
                sends_pictures,
                screen,
                sends_screen,
            } => {
                self.pictures = Line {
                    there: pictures,
                    sends: sends_pictures,
                };
                let sent = self.screen.sends;
                self.screen = Line {
                    there: screen,
                    sends: sends_screen,
                };
                if self.beside && screen && !sends_screen && !sent {
                    log::debug!("call: the other side takes no screen beside the camera");
                    self.takes_screen = false;
                    self.share_instead();
                }
                // What was offered may have lost to the other side's offer.
                self.offer_pictures(false);
            }
            peer::Event::Arrives {
                line,
                kind: Kind::Audio,
                receiver,
                ..
            } => match Voice::play(&receiver.track(), &self.shared.problem) {
                Ok(voice) => {
                    self.shared.voices.borrow_mut().insert(line, voice);
                }
                Err(e) => log::error!("call: no sound: {}", describe(&e)),
            },
            peer::Event::Arrives {
                kind: Kind::Video,
                screen,
                receiver,
                ..
            } => {
                let view = match screen {
                    true => &self.shared.their_screen,
                    false => &self.shared.theirs,
                };
                view.show(Some(&receiver.track()));
                self.emit(Event::Pictures);
            }
            peer::Event::Connected => {
                self.connected = true;
                self.offer_pictures(true);
                self.emit(Event::Connected);
            }
            peer::Event::Interrupted => self.emit(Event::Interrupted),
            // What was offered already has to be answered first.
            peer::Event::Stuck => {
                if (!self.offered || self.restarting) && !self.apart {
                    (self.offered, self.restarting) = (true, true);
                    self.peer.send(Input::Restart);
                }
            }
            peer::Event::Ended(why) => self.emit(Event::Ended(Some(why))),
        }
    }
}
