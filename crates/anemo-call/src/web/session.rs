//! A call between two, in the browser.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use async_channel::Sender;
use tokio::sync::mpsc;

use super::media::{Own, Problem, Voice};
use super::peer::{self, Input, Peer};
use super::view::View;
use super::{Devices, describe};
use crate::{CallDescription, Event, IceCandidate, Kind, SdpKind, Setup};

enum Do {
    Describe(CallDescription),
    Candidates(Vec<IceCandidate>),
    Sound(bool),
    Camera(bool),
}

struct Shared {
    /// What the other side sends, by its line.
    voices: RefCell<HashMap<String, Voice>>,
    theirs: Arc<View>,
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

    /// The other side's picture.
    pub fn theirs(&self) -> &Arc<View> {
        &self.shared.theirs
    }

    /// What the user's camera sees.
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
    /// An offer waits for its answer.
    offered: bool,
    /// It is to start over, and may be lost with the network. Another one is
    /// as good.
    restarting: bool,
    /// The other side takes each track over a connection of its own, as those
    /// do that know nothing of starting over.
    apart: bool,
    connected: bool,
    /// This side can send pictures without another offer.
    sends_pictures: bool,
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
                if let Some((Kind::Video, camera)) = own.hear(news) {
                    let _ = events.try_send(Event::Camera(camera.map(|()| true)));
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
        offered: false,
        restarting: false,
        apart: false,
        connected: false,
        sends_pictures: false,
    };
    session.supply(Kind::Audio);
    session.supply(Kind::Video);
    if setup.offers {
        session.offer(match session.own.is_filming() {
            true => &[Kind::Audio, Kind::Video],
            false => &[Kind::Audio],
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
    session.shared.own.show(None);
}

impl Session {
    fn emit(&self, event: Event) {
        // The UI is gone if this fails, and the call ends with it.
        let _ = self.events.try_send(event);
    }

    fn supply(&self, kind: Kind) {
        self.peer.send(Input::Send(kind, self.own.track(kind)));
    }

    fn offer(&mut self, kinds: &'static [Kind]) {
        self.offered = true;
        self.peer.send(Input::Offer(kinds));
    }

    /// Offers to send the camera's pictures where that is not agreed on yet.
    fn offer_pictures(&mut self) {
        if self.own.is_filming() && self.connected && !self.offered && !self.sends_pictures {
            self.offer(&[Kind::Video]);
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
                self.own.set_pictures(on);
                if !on {
                    self.supply(Kind::Video);
                    self.emit(Event::Camera(Ok(false)));
                }
            }
        }
    }

    fn hear(&mut self, news: super::media::News) {
        let Some((kind, there)) = self.own.hear(news) else {
            return;
        };
        self.supply(kind);
        if kind == Kind::Video {
            self.emit(Event::Camera(there.map(|()| true)));
            self.offer_pictures();
        }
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
            } => {
                self.sends_pictures = sends_pictures;
                // What was offered lost to the other side's offer. Where
                // there is a line, the other side does not want them.
                if !pictures {
                    self.offer_pictures();
                }
            }
            peer::Event::Arrives {
                line,
                kind: Kind::Audio,
                receiver,
            } => match Voice::play(&receiver.track(), &self.shared.problem) {
                Ok(voice) => {
                    self.shared.voices.borrow_mut().insert(line, voice);
                }
                Err(e) => log::error!("call: no sound: {}", describe(&e)),
            },
            peer::Event::Arrives {
                kind: Kind::Video,
                receiver,
                ..
            } => {
                self.shared.theirs.show(Some(&receiver.track()));
                self.emit(Event::Pictures);
            }
            peer::Event::Connected => {
                self.connected = true;
                self.offer_pictures();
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
