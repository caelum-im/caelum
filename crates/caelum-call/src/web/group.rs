// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A group call, in the browser: this device's sound and pictures go to one
//! LiveKit server, and everyone else's come from the servers they send to.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use async_channel::Sender;
use caelum_core::rt;
use tokio::sync::mpsc;
use web_sys::RtcRtpReceiver;
use web_time::{Duration, Instant};

use super::frames::Frames;
use super::media::{Asked, News, Own, Problem, Voice, ask_for_screen};
use super::peer::{self, Input, Peer, prefix};
use super::view::View;
use super::{Devices, describe, socket};
use crate::livekit::room::{self, Room, Side, Track};
use crate::{CallKey, Event, GroupSetup, Kind, MediaRoom, Participant, SdpKind, Source};

/// How often to look for a server that cannot be reached, before the call
/// started and after.
const FIRST_TRIES: u32 = 3;
const TRIES: u32 = 8;

enum Do {
    Join(MediaRoom),
    Key(CallKey),
    Sound(bool),
    Camera(bool),
    /// The question which, or none to share no longer.
    Screen(Option<Asked>),
}

/// What a connection to a server brings.
enum Came {
    Said(Vec<u8>),
    Closed(String),
    Peer(Side, peer::Event),
}

/// What someone sends in one line. The browser keeps the line for the next
/// who does.
enum Playing {
    Sound(Voice),
    Pictures(Arc<View>),
}

struct Person {
    voices: Vec<Rc<Playing>>,
    muted: bool,
    /// Their pictures, and whether they are of their screen.
    pictures: Option<(Arc<View>, bool)>,
}

struct Shared {
    own: Arc<View>,
    people: RefCell<BTreeMap<String, Person>>,
    problem: Problem,
}

/// A group call, which this device leaves when this is dropped.
pub struct Group {
    tasks: mpsc::UnboundedSender<Do>,
    shared: Rc<Shared>,
}

impl Group {
    /// The call, and what runs it: on tokio, or in the browser.
    pub fn new(
        _: Devices,
        setup: GroupSetup,
        events: Sender<Event>,
    ) -> (Self, impl Future<Output = ()> + 'static) {
        let (tasks, todo) = mpsc::unbounded_channel();
        let shared = Rc::new(Shared {
            own: View::new(),
            people: RefCell::default(),
            problem: Problem::default(),
        });
        let running = run(setup, events, shared.clone(), todo);
        (Self { tasks, shared }, running)
    }

    /// A server someone sends to, or a new way into one.
    pub fn join(&self, room: MediaRoom) {
        self.send(Do::Join(room));
    }

    pub fn set_key(&self, key: CallKey) {
        self.send(Do::Key(key));
    }

    pub fn set_sound(&self, on: bool) {
        self.send(Do::Sound(on));
    }

    /// Turns the camera on or off, answered by [`Event::Camera`].
    pub fn set_camera(&self, on: bool) {
        self.send(Do::Camera(on));
    }

    /// Shares a screen the user chooses, besides the camera's pictures, or
    /// no longer, answered by [`Event::Screen`].
    pub fn set_screen(&self, on: bool) {
        self.send(Do::Screen(on.then(ask_for_screen)));
    }

    /// What the user shows: their screen, or what the camera sees.
    pub fn own(&self) -> &Arc<View> {
        &self.shared.own
    }

    /// The others whom the servers know.
    pub fn people(&self) -> Vec<Participant> {
        let level = |playing: &Rc<Playing>| match &**playing {
            Playing::Sound(voice) => voice.level(),
            Playing::Pictures(_) => 0.,
        };
        self.shared
            .people
            .borrow()
            .iter()
            .map(|(identity, person)| Participant {
                identity: identity.clone(),
                muted: person.muted,
                pictures: person.pictures.is_some(),
                screen: person.pictures.as_ref().is_some_and(|(_, screen)| *screen),
                level: person.voices.iter().map(level).fold(0., f32::max),
                view: person.pictures.as_ref().map(|(view, _)| view.clone()),
            })
            .collect()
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

/// A line in which others send.
#[derive(Default)]
struct Line {
    /// What the server says is in it.
    track: Option<Track>,
    receiver: Option<RtcRtpReceiver>,
    /// It plays what is there, if it is whom it should be from.
    playing: Option<Rc<Playing>>,
}

/// A connection to one server.
struct Link {
    media: MediaRoom,
    /// Counts the attempts, as what an earlier one brings is of no use.
    attempt: u64,
    room: Room,
    /// Dropping it closes the socket.
    to_say: Option<mpsc::UnboundedSender<Vec<u8>>>,
    publisher: Option<Peer>,
    subscriber: Option<Peer>,
    /// Tells the encryption the subscriber's lines from others.
    prefix: String,
    lines: HashMap<String, Line>,
    /// It worked before.
    worked: bool,
    tries: u32,
    again: Option<Instant>,
}

struct Session {
    events: Sender<Event>,
    shared: Rc<Shared>,
    own: Own,
    /// The microphone is to be on.
    sound: bool,
    /// What the shared screen plays goes out.
    sounds: bool,
    /// None if nothing is encrypted, or this browser cannot.
    frames: Option<Rc<Frames>>,
    keys: Vec<CallKey>,
    links: Vec<Link>,
    came: mpsc::UnboundedSender<(usize, u64, Came)>,
    over: bool,
}

async fn run(
    setup: GroupSetup,
    events: Sender<Event>,
    shared: Rc<Shared>,
    mut todo: mpsc::UnboundedReceiver<Do>,
) {
    let (came, mut comes) = mpsc::unbounded_channel();
    let (mut own, mut news) = Own::new(setup.sound, shared.own.clone(), shared.problem.clone());
    own.start(setup.pictures);
    let mut session = Session {
        events,
        shared,
        own,
        sound: setup.sound,
        sounds: false,
        frames: None,
        keys: Vec::new(),
        links: Vec::new(),
        came,
        over: false,
    };
    while !session.over {
        let deadline = session.deadline();
        tokio::select! {
            task = todo.recv() => match task {
                Some(task) => session.carry_out(task),
                None => break,
            },
            Some((link, attempt, came)) = comes.recv() => {
                if session.links[link].attempt == attempt {
                    session.came(link, came);
                }
            }
            Some(news) = news.recv() => session.hear(news),
            () = async {
                match deadline {
                    Some(at) => {
                        let left = at.saturating_duration_since(Instant::now());
                        rt::time::sleep(left).await;
                    }
                    None => std::future::pending().await,
                }
            } => session.on_time(),
        }
    }
    for link in 0..session.links.len() {
        session.links[link].room.leave();
        session.do_all(link);
        session.close(link);
    }
    session.shared.people.borrow_mut().clear();
    session.shared.own.show(None);
}

impl Session {
    fn emit(&self, event: Event) {
        // The UI is gone if this fails, and the call ends with it.
        let _ = self.events.try_send(event);
    }

    fn carry_out(&mut self, task: Do) {
        match task {
            Do::Join(media) => self.join(media),
            Do::Key(key) => {
                if let Some(frames) = &self.frames {
                    frames.set_key(&key);
                }
                // For the encryption, which starts with the first server.
                self.keys
                    .retain(|old| (&old.identity, old.index) != (&key.identity, key.index));
                self.keys.push(key);
            }
            Do::Sound(on) => {
                self.sound = on;
                self.own.set_sound(on);
                self.publish(Source::Microphone, !on);
            }
            Do::Camera(on) => {
                let was_on = self.own.is_filming();
                self.own.set_pictures(on);
                if !on {
                    self.supply(Source::Camera);
                    if was_on {
                        self.publish(Source::Camera, true);
                    }
                    self.emit(Event::Camera(Ok(false)));
                }
            }
            Do::Screen(Some(asked)) => self.own.set_screen(Some(asked)),
            Do::Screen(None) => {
                let shared = self.own.is_sharing();
                self.own.set_screen(None);
                self.supply(Source::Screen);
                if shared {
                    self.publish(Source::Screen, true);
                }
                self.share_sound();
                self.emit(Event::Screen(Ok(false)));
            }
        }
    }

    fn hear(&mut self, news: News) {
        let shared = self.own.is_sharing();
        let Some((source, there)) = self.own.hear(news) else {
            return;
        };
        self.supply(source);
        match source {
            Source::Microphone => {}
            Source::ScreenSound => self.share_sound(),
            Source::Camera => {
                self.publish(source, there.is_err());
                self.emit(Event::Camera(there));
            }
            Source::Screen => {
                let shares = self.own.is_sharing();
                if shares || shared {
                    self.publish(source, !shares);
                }
                self.emit(Event::Screen(there));
                self.share_sound();
            }
        }
    }

    /// Has what the screen plays go out, or no longer.
    fn share_sound(&mut self) {
        let sounds = self.own.track(Source::ScreenSound).is_some();
        self.supply(Source::ScreenSound);
        if std::mem::replace(&mut self.sounds, sounds) != sounds {
            self.publish(Source::ScreenSound, !sounds);
            if sounds {
                self.emit(Event::ScreenSound);
            }
        }
    }

    fn supply(&self, source: Source) {
        for publisher in self.links.iter().filter_map(|link| link.publisher.as_ref()) {
            publisher.send(Input::Send(source, self.own.track(source)));
        }
    }

    /// Tells the server this device sends to what it sends.
    fn publish(&mut self, source: Source, muted: bool) {
        for link in 0..self.links.len() {
            if self.links[link].media.sends {
                self.links[link].room.publish(source, muted);
                self.do_all(link);
            }
        }
    }

    fn join(&mut self, media: MediaRoom) {
        if media.encrypted && self.frames.is_none() {
            match Frames::start() {
                Ok(Some(frames)) => {
                    for key in &self.keys {
                        frames.set_key(key);
                    }
                    self.frames = Some(Rc::new(frames));
                }
                Ok(None) => {
                    let why = "This browser cannot encrypt group calls. A newer one can.";
                    return self.end(Some(why.into()));
                }
                Err(e) => {
                    log::error!("call: the encryption: {}", describe(&e));
                    return self.end(Some("The encryption of the call does not start.".into()));
                }
            }
        }
        // A new token for a server is for the next attempt.
        if let Some(link) = self.links.iter_mut().find(|l| l.media.id == media.id) {
            link.media.token = media.token;
            return;
        }
        self.links.push(Link {
            room: Room::new(media.encrypted, Instant::now()),
            media,
            attempt: 0,
            to_say: None,
            publisher: None,
            subscriber: None,
            prefix: String::new(),
            lines: HashMap::new(),
            worked: false,
            tries: 0,
            again: None,
        });
        self.connect(self.links.len() - 1);
    }

    fn connect(&mut self, ix: usize) {
        let link = &mut self.links[ix];
        link.attempt += 1;
        link.again = None;
        link.room = Room::new(link.media.encrypted, Instant::now());
        if link.media.sends {
            link.room.publish(Source::Microphone, !self.sound);
            if self.own.is_filming() {
                link.room.publish(Source::Camera, false);
            }
            if self.own.is_sharing() {
                link.room.publish(Source::Screen, false);
            }
            if self.sounds {
                link.room.publish(Source::ScreenSound, false);
            }
        }
        let (to_say, saying) = mpsc::unbounded_channel();
        link.to_say = Some(to_say);
        let (url, token) = (link.media.url.clone(), link.media.token.clone());
        let (came, attempt) = (self.came.clone(), link.attempt);
        wasm_bindgen_futures::spawn_local(async move {
            let heard = |message| {
                let _ = came.send((ix, attempt, Came::Said(message)));
            };
            let closed = socket::run(&url, &token, saying, heard).await;
            let why = closed.err().map_or_else(String::new, |e| format!("{e:#}"));
            let _ = came.send((ix, attempt, Came::Closed(why)));
        });
    }

    fn close(&mut self, ix: usize) {
        let link = &mut self.links[ix];
        // What still comes from it is not looked at.
        link.attempt += 1;
        link.room = Room::new(link.media.encrypted, Instant::now());
        link.to_say = None;
        link.publisher = None;
        link.subscriber = None;
        for (name, line) in link.lines.drain() {
            if let Some(frames) = &self.frames
                && line.track.is_some()
            {
                frames.set_sender(&format!("{}{name}", link.prefix), None, &[]);
            }
        }
    }

    /// The connection to a server is gone.
    fn lost(&mut self, ix: usize, why: String) {
        log::warn!("call: {why}");
        self.close(ix);
        self.show_people();
        let link = &mut self.links[ix];
        link.tries += 1;
        let most = if link.worked { TRIES } else { FIRST_TRIES };
        if link.tries < most {
            let wait = Duration::from_millis(500 << link.tries.min(4));
            link.again = Some(Instant::now() + wait);
            if link.media.sends && link.worked {
                self.emit(Event::Interrupted);
            }
        } else if link.media.sends {
            self.end(Some(format!("Cannot connect to the call: {why}")));
        }
    }

    fn end(&mut self, why: Option<String>) {
        self.over = true;
        self.emit(Event::Ended(why));
    }

    fn deadline(&self) -> Option<Instant> {
        self.links
            .iter()
            .flat_map(|link| [link.again, link.room.deadline()])
            .flatten()
            .min()
    }

    fn on_time(&mut self) {
        let now = Instant::now();
        for ix in 0..self.links.len() {
            if self.links[ix].again.is_some_and(|at| at <= now) {
                self.connect(ix);
            }
            self.links[ix].room.on_time(now, caelum_core::now_ms());
            self.do_all(ix);
        }
    }

    fn came(&mut self, ix: usize, came: Came) {
        match came {
            Came::Said(message) => self.links[ix].room.hear(&message, Instant::now()),
            Came::Closed(why) => return self.lost(ix, why),
            Came::Peer(side, event) => return self.peer_event(ix, side, event),
        }
        self.do_all(ix);
    }

    /// Does what a room asks for.
    fn do_all(&mut self, ix: usize) {
        for one in self.links[ix].room.take() {
            let link = &mut self.links[ix];
            let peer = |side| match side {
                Side::Publisher => link.publisher.as_ref(),
                Side::Subscriber => link.subscriber.as_ref(),
            };
            match one {
                room::Do::Say(message) => {
                    if let Some(to_say) = &link.to_say {
                        let _ = to_say.send(message);
                    }
                }
                room::Do::Open(servers) => {
                    link.prefix = prefix();
                    let frames = self.frames.clone().filter(|_| link.media.encrypted);
                    let frames = frames.map(|frames| (frames, link.prefix.clone()));
                    let start = |side| {
                        let (peer, mut events) = Peer::start(peer::Config {
                            servers: servers.clone(),
                            both_ways: false,
                            frames: frames.clone(),
                        });
                        let (came, attempt) = (self.came.clone(), link.attempt);
                        wasm_bindgen_futures::spawn_local(async move {
                            while let Some(event) = events.recv().await {
                                if came.send((ix, attempt, Came::Peer(side, event))).is_err() {
                                    break;
                                }
                            }
                        });
                        peer
                    };
                    link.subscriber = Some(start(Side::Subscriber));
                    if link.media.sends {
                        let publisher = start(Side::Publisher);
                        for source in Source::ALL {
                            publisher.send(Input::Send(source, self.own.track(source)));
                        }
                        link.publisher = Some(publisher);
                    }
                }
                room::Do::Offer { source, name } => {
                    if let Some(publisher) = &link.publisher {
                        publisher.send(Input::Name(source, name));
                        publisher.send(Input::Offer(match source {
                            Source::Microphone => &[Source::Microphone],
                            Source::Camera => &[Source::Camera],
                            Source::Screen => &[Source::Screen],
                            Source::ScreenSound => &[Source::ScreenSound],
                        }));
                    }
                }
                room::Do::Wanted(layers) => {
                    if let Some(publisher) = &link.publisher {
                        publisher.send(Input::Wanted(layers));
                    }
                }
                room::Do::Describe { side, kind, sdp } => {
                    if let Some(peer) = peer(side) {
                        peer.send(Input::Remote { kind, sdp });
                    }
                }
                room::Do::Candidate { side, candidate } => {
                    if let Some(peer) = peer(side) {
                        peer.send(Input::Candidate(candidate));
                    }
                }
                room::Do::Changed => {
                    self.sort_out(ix);
                    self.show_people();
                }
                room::Do::Token(token) => link.media.token = token,
                room::Do::Lost(why) => return self.lost(ix, why),
                room::Do::Over(why) => {
                    if link.media.sends {
                        self.end(why);
                    } else {
                        self.close(ix);
                        self.show_people();
                    }
                    return;
                }
            }
        }
    }

    /// Finds out whose track arrives in which line, and plays it.
    fn sort_out(&mut self, ix: usize) {
        let link = &mut self.links[ix];
        let now: HashMap<String, Track> = link.room.lines().collect();
        for name in now.keys() {
            link.lines.entry(name.clone()).or_default();
        }
        for (name, line) in &mut link.lines {
            let track = now.get(name).cloned();
            let whose = |track: &Option<Track>| {
                let of = track.as_ref();
                of.map(|t| (t.sid.clone(), t.identity.clone(), t.encrypted))
            };
            let same = whose(&line.track) == whose(&track);
            line.track = track;
            if same && line.playing.is_some() == (line.track.is_some() && line.receiver.is_some()) {
                continue;
            }
            // In an encrypted call, what is not was not sent by who it
            // says: there the encryption lets nothing through.
            if !same && let Some(frames) = &self.frames {
                let track = line.track.as_ref().filter(|track| track.encrypted);
                let identity = track.map(|track| track.identity.as_str());
                let id = format!("{}{name}", link.prefix);
                frames.set_sender(&id, identity, &link.room.injected);
            }
            line.playing = None;
            let (Some(track), Some(receiver)) = (&line.track, &line.receiver) else {
                continue;
            };
            line.playing = match track.kind {
                Kind::Audio => match Voice::play(&receiver.track(), &self.shared.problem) {
                    Ok(voice) => Some(Rc::new(Playing::Sound(voice))),
                    Err(e) => {
                        log::error!("call: no sound: {}", describe(&e));
                        None
                    }
                },
                Kind::Video => {
                    let view = View::new();
                    view.show(Some(&receiver.track()));
                    Some(Rc::new(Playing::Pictures(view)))
                }
            };
        }
    }

    fn show_people(&mut self) {
        let mut people: BTreeMap<String, Person> = BTreeMap::new();
        for link in &self.links {
            for identity in link.room.others().filter(|_| link.to_say.is_some()) {
                let person = people.entry(identity.to_owned()).or_insert(Person {
                    voices: Vec::new(),
                    muted: true,
                    pictures: None,
                });
                for line in link.lines.values() {
                    let theirs = |t: &&Track| t.identity == identity && !t.muted;
                    let (Some(track), Some(playing)) =
                        (line.track.as_ref().filter(theirs), &line.playing)
                    else {
                        continue;
                    };
                    match &**playing {
                        Playing::Sound(_) => {
                            person.voices.push(playing.clone());
                            // What their screen plays is not their voice.
                            person.muted &= track.screen;
                        }
                        // Who shows their screen wants it seen.
                        Playing::Pictures(view) => {
                            if track.screen || person.pictures.is_none() {
                                person.pictures = Some((view.clone(), track.screen));
                            }
                        }
                    }
                }
            }
        }
        self.shared.people.replace(people);
        self.emit(Event::People);
    }

    fn peer_event(&mut self, ix: usize, side: Side, event: peer::Event) {
        let link = &mut self.links[ix];
        match event {
            peer::Event::Description { kind, sdp } => {
                // Only one of the two ever comes from each.
                let ours = match side {
                    Side::Publisher => SdpKind::Offer,
                    Side::Subscriber => SdpKind::Answer,
                };
                if kind == ours {
                    link.room.described(side, sdp);
                }
            }
            peer::Event::Candidate(candidate) => link.room.found(side, &candidate),
            peer::Event::Arrives { line, receiver, .. } => {
                if side == Side::Subscriber {
                    let line = link.lines.entry(line).or_default();
                    line.receiver = Some(receiver);
                    self.sort_out(ix);
                    self.show_people();
                }
                return;
            }
            peer::Event::Connected => {
                if side == Side::Subscriber {
                    link.worked = true;
                    link.tries = 0;
                    if link.media.sends {
                        self.emit(Event::Connected);
                    }
                }
                return;
            }
            peer::Event::Interrupted => {
                if link.media.sends {
                    self.emit(Event::Interrupted);
                }
                return;
            }
            // Media servers may not take up a connection from elsewhere.
            peer::Event::Stuck => return self.lost(ix, "the connection was lost".into()),
            peer::Event::Ended(why) => return self.lost(ix, why),
            peer::Event::AllCandidates | peer::Event::Agreed { .. } => {}
        }
        self.do_all(ix);
    }
}
