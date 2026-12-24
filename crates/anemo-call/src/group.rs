//! A group call: this device's sound and pictures go to one LiveKit server,
//! and everyone else's come from the servers they send to.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_channel::Sender;
use str0m::media::Mid;
use tokio::sync::mpsc;

use crate::livekit::crypt::Keys;
use crate::livekit::room::{self, Room, Side};
use crate::livekit::socket;
use crate::peer::{self, Input, NewTrack, Peer};
use crate::picture::{Arrived, Film, MOST_BITRATE, Screen};
use crate::sound::{Sound, Voice};
use crate::{CallKey, Devices, Event, GroupSetup, Kind, MediaRoom, Participant, SdpKind, View};

/// What the sound needs, of the bits a second that get through.
const SOUND_BITRATE: u64 = 60_000;
/// How often to look for a server that cannot be reached, before the call
/// started and after.
const FIRST_TRIES: u32 = 3;
const TRIES: u32 = 8;

enum Do {
    Join(MediaRoom),
    Key(CallKey),
    Sound(bool),
    Camera(bool),
}

/// What a connection to a server brings.
enum Came {
    Said(Vec<u8>),
    Closed(String),
    Peer(Side, peer::Event),
}

/// Where this device's sound or pictures go, once they can.
#[derive(Default)]
struct Outlet {
    to: Mutex<Option<(Peer, Mid)>>,
    off: AtomicBool,
}

/// What encoders send through, on threads of their own.
struct Outlets {
    encrypted: AtomicBool,
    keys: Mutex<Keys>,
    sound: Outlet,
    pictures: Outlet,
}

impl Outlets {
    fn send(&self, kind: Kind, time: u64, loudness: Option<i8>, data: Vec<u8>) {
        let outlet = match kind {
            Kind::Audio => &self.sound,
            Kind::Video => &self.pictures,
        };
        if outlet.off.load(Ordering::Relaxed) {
            return;
        }
        let Some((peer, track)) = lock(&outlet.to).clone() else {
            return;
        };
        // Nothing goes out in the clear while the key is still to come.
        let data = match self.encrypted.load(Ordering::Relaxed) {
            true => lock(&self.keys).lock(kind, &data),
            false => Some(data),
        };
        if let Some(data) = data {
            peer.send(Input::Write {
                track,
                time,
                loudness,
                data,
            });
        }
    }
}

struct Person {
    voices: Vec<Voice>,
    muted: bool,
    /// Their pictures, and whether they are of their screen.
    pictures: Option<(Arc<View>, bool)>,
}

struct Shared {
    sound: Mutex<Option<Sound>>,
    own: Arc<View>,
    people: Mutex<BTreeMap<String, Person>>,
}

/// A group call, which this device leaves when this is dropped.
pub struct Group {
    tasks: mpsc::UnboundedSender<Do>,
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Group {
    /// The call, and what runs it: on tokio, or in the browser.
    pub fn new(
        devices: Devices,
        setup: GroupSetup,
        events: Sender<Event>,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let (tasks, todo) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            sound: Mutex::default(),
            own: View::new(),
            people: Mutex::default(),
        });
        let running = run(devices, setup, events, shared.clone(), todo);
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

    /// What the user's camera sees.
    pub fn own(&self) -> &Arc<View> {
        &self.shared.own
    }

    /// The others whom the servers know.
    pub fn people(&self) -> Vec<Participant> {
        let sound = lock(&self.shared.sound);
        let level = |voice: &Voice| sound.as_ref().map_or(0., |s| s.level(*voice));
        lock(&self.shared.people)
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
        lock(&self.shared.sound).as_ref()?.problem()
    }

    fn send(&self, task: Do) {
        // Once it has ended nothing is to do.
        let _ = self.tasks.send(task);
    }
}

/// A track of someone else's that arrives.
struct Incoming {
    track: room::Track,
    voice: Voice,
    view: Arc<View>,
    screen: Option<Screen>,
    /// A frame could not be read, so the next does not follow the last.
    gap: bool,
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
    incoming: HashMap<Mid, Incoming>,
    /// It worked before.
    worked: bool,
    tries: u32,
    again: Option<Instant>,
}

struct Session {
    devices: Devices,
    events: Sender<Event>,
    shared: Arc<Shared>,
    outlets: Arc<Outlets>,
    started: Instant,
    /// The microphone and the camera are to be on.
    sound: bool,
    camera: bool,
    film: Option<Film>,
    /// The camera's failures.
    failed: mpsc::UnboundedSender<String>,
    links: Vec<Link>,
    came: mpsc::UnboundedSender<(usize, u64, Came)>,
    voices: Voice,
    over: bool,
}

async fn run(
    devices: Devices,
    setup: GroupSetup,
    events: Sender<Event>,
    shared: Arc<Shared>,
    mut todo: mpsc::UnboundedReceiver<Do>,
) {
    let (failed, mut failures) = mpsc::unbounded_channel();
    let (came, mut comes) = mpsc::unbounded_channel();
    let mut session = Session {
        devices,
        events,
        shared,
        outlets: Arc::new(Outlets {
            encrypted: true.into(),
            keys: Mutex::default(),
            sound: Outlet::default(),
            pictures: Outlet::default(),
        }),
        started: Instant::now(),
        sound: setup.sound,
        camera: false,
        film: None,
        failed,
        links: Vec::new(),
        came,
        voices: 0,
        over: false,
    };
    session
        .outlets
        .sound
        .off
        .store(!setup.sound, Ordering::Relaxed);
    if setup.pictures {
        session.set_camera(true);
    }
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
            Some(why) = failures.recv() => {
                session.film = None;
                session.set_camera(false);
                session.emit(Event::Camera(Err(why)));
            }
            () = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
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
    session.film = None;
    lock(&session.shared.sound).take();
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
                let mut keys = lock(&self.outlets.keys);
                if key.own {
                    keys.set_own(key.index, &key.key);
                    drop(keys);
                    // Those who had no key yet see nothing before that.
                    if let Some(film) = &self.film {
                        film.want_keyframe();
                    }
                } else {
                    keys.set(&key.identity, key.index, &key.key);
                }
            }
            Do::Sound(on) => {
                self.sound = on;
                self.outlets.sound.off.store(!on, Ordering::Relaxed);
                if let Some(sound) = &*lock(&self.shared.sound) {
                    sound.set_muted(!on);
                }
                self.publish(Kind::Audio, !on);
            }
            Do::Camera(on) => {
                self.set_camera(on);
                self.emit(Event::Camera(Ok(self.camera)));
            }
        }
    }

    /// Tells the server this device sends to what it sends.
    fn publish(&mut self, kind: Kind, muted: bool) {
        for link in 0..self.links.len() {
            if self.links[link].media.sends {
                self.links[link].room.publish(kind, muted);
                self.do_all(link);
            }
        }
    }

    fn set_camera(&mut self, on: bool) {
        self.outlets.pictures.off.store(!on, Ordering::Relaxed);
        if !on {
            let was_on = std::mem::take(&mut self.camera);
            self.film = None;
            self.desire(0);
            if was_on {
                self.publish(Kind::Video, true);
            }
            return;
        }
        if self.film.is_some() {
            return;
        }
        let Some(open) = self.devices.camera.clone() else {
            self.emit(Event::Camera(Err("There is no camera to use.".into())));
            return;
        };
        let (outlets, failed) = (self.outlets.clone(), self.failed.clone());
        let film = Film::start(
            open,
            self.started,
            self.shared.own.clone(),
            move |encoded| outlets.send(Kind::Video, encoded.time, None, encoded.data),
            move |why| {
                let _ = failed.send(why);
            },
        );
        match film {
            Ok(film) => {
                self.film = Some(film);
                self.camera = true;
                self.desire(MOST_BITRATE);
                self.publish(Kind::Video, false);
            }
            Err(e) => self.emit(Event::Camera(Err(format!("{e:#}")))),
        }
    }

    fn desire(&self, bitrate: u64) {
        for link in &self.links {
            if let Some(publisher) = &link.publisher {
                publisher.send(Input::Desire(bitrate));
            }
        }
    }

    fn join(&mut self, media: MediaRoom) {
        if media.sends {
            self.outlets
                .encrypted
                .store(media.encrypted, Ordering::Relaxed);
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
            incoming: HashMap::new(),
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
            link.room.publish(Kind::Audio, !self.sound);
            if self.camera {
                link.room.publish(Kind::Video, false);
            }
        }
        let (to_say, saying) = mpsc::unbounded_channel();
        link.to_say = Some(to_say);
        let (url, token) = (link.media.url.clone(), link.media.token.clone());
        let (came, attempt) = (self.came.clone(), link.attempt);
        tokio::spawn(async move {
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
        for peer in [link.publisher.take(), link.subscriber.take()]
            .into_iter()
            .flatten()
        {
            peer.send(Input::Close);
        }
        if link.media.sends {
            *lock(&self.outlets.sound.to) = None;
            *lock(&self.outlets.pictures.to) = None;
        }
        let voices: Vec<Voice> = link.incoming.drain().map(|(_, i)| i.voice).collect();
        self.forget(&voices);
    }

    fn forget(&self, voices: &[Voice]) {
        if let Some(sound) = &*lock(&self.shared.sound) {
            for voice in voices {
                sound.forget(*voice);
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
            self.links[ix].room.on_time(now, anemo_core::now_ms());
            self.do_all(ix);
        }
    }

    fn came(&mut self, ix: usize, came: Came) {
        match came {
            Came::Said(message) => {
                self.links[ix].room.hear(&message, Instant::now());
            }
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
                    let start = |side| {
                        let (peer, mut events) = Peer::start(peer::Config {
                            servers: servers.clone(),
                            network: self.devices.network.clone(),
                            relayed: self.devices.relayed,
                            ..peer::Config::default()
                        });
                        let (came, attempt) = (self.came.clone(), link.attempt);
                        tokio::spawn(async move {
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
                        if self.camera {
                            publisher.send(Input::Desire(MOST_BITRATE));
                        }
                        link.publisher = Some(publisher);
                    }
                }
                room::Do::Offer { kind, name } => {
                    if let Some(publisher) = &link.publisher {
                        publisher.send(Input::Offer(vec![NewTrack {
                            kind,
                            both_ways: false,
                            stream: "anemo".into(),
                            track: name,
                        }]));
                    }
                }
                room::Do::Describe { side, kind, sdp } => {
                    if let Some(peer) = peer(side) {
                        peer.send(Input::Remote { kind, sdp });
                    }
                }
                room::Do::Candidate { side, candidate } => {
                    if let Some(peer) = peer(side) {
                        peer.send(Input::Candidate(candidate.candidate));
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

    /// Finds out whose track arrives in which line.
    fn sort_out(&mut self, ix: usize) {
        let link = &mut self.links[ix];
        let mut before: HashMap<Mid, Incoming> = std::mem::take(&mut link.incoming);
        for (line, track) in link.room.lines() {
            let line = Mid::from(line.as_str());
            let known = before
                .remove(&line)
                .filter(|known| known.track.sid == track.sid);
            let incoming = match known {
                Some(known) => Incoming { track, ..known },
                None => {
                    self.voices += 1;
                    Incoming {
                        track,
                        voice: self.voices,
                        view: View::new(),
                        screen: None,
                        gap: true,
                    }
                }
            };
            link.incoming.insert(line, incoming);
        }
        let gone: Vec<Voice> = before.into_values().map(|i| i.voice).collect();
        self.forget(&gone);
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
                let theirs = |i: &&Incoming| i.track.identity == identity && !i.track.muted;
                for incoming in link.incoming.values().filter(theirs) {
                    match incoming.track.kind {
                        Kind::Audio => {
                            person.voices.push(incoming.voice);
                            // What their screen plays is not their voice.
                            person.muted &= incoming.track.screen;
                        }
                        // Who shows their screen wants it seen.
                        Kind::Video => {
                            let screen = incoming.track.screen;
                            if screen || person.pictures.is_none() {
                                person.pictures = Some((incoming.view.clone(), screen));
                            }
                        }
                    }
                }
            }
        }
        *lock(&self.shared.people) = people;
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
            peer::Event::Track {
                id,
                kind,
                sends: true,
                ..
            } if side == Side::Publisher => {
                let outlet = match kind {
                    Kind::Audio => &self.outlets.sound,
                    Kind::Video => &self.outlets.pictures,
                };
                *lock(&outlet.to) = link.publisher.clone().map(|peer| (peer, id));
            }
            peer::Event::Connected => {
                match side {
                    Side::Subscriber => {
                        link.worked = true;
                        link.tries = 0;
                        let sends = link.media.sends;
                        self.start_sound();
                        if sends {
                            self.emit(Event::Connected);
                        }
                    }
                    Side::Publisher => {
                        if let Some(film) = &self.film {
                            film.want_keyframe();
                        }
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
            peer::Event::Frame(frame) => return self.frame(ix, frame),
            peer::Event::KeyframeWanted(_) => {
                if let Some(film) = &self.film {
                    film.want_keyframe();
                }
            }
            peer::Event::Bitrate(rate) => {
                if side == Side::Publisher
                    && let Some(film) = &self.film
                {
                    film.set_bitrate(rate.saturating_sub(SOUND_BITRATE));
                }
            }
            // Media servers may not take up a connection from elsewhere.
            peer::Event::Stuck => return self.lost(ix, "the connection was lost".into()),
            peer::Event::Ended(why) => {
                let why = why.unwrap_or_else(|| "the media server closed a connection".into());
                return self.lost(ix, why);
            }
            peer::Event::Track { .. } | peer::Event::AllCandidates => {}
        }
        self.do_all(ix);
    }

    /// Turns the microphone and the speakers on, once there is a call.
    fn start_sound(&mut self) {
        let mut sound = lock(&self.shared.sound);
        if sound.is_some() {
            return;
        }
        let outlets = self.outlets.clone();
        let started = Sound::start(self.devices.sound.clone(), !self.sound, move |packet| {
            outlets.send(Kind::Audio, packet.time, Some(packet.loudness), packet.data);
        });
        match started {
            Ok(started) => *sound = Some(started),
            Err(e) => log::error!("call: no sound: {e:#}"),
        }
    }

    fn frame(&mut self, ix: usize, frame: peer::Frame) {
        let link = &mut self.links[ix];
        let Some(incoming) = link.incoming.get_mut(&frame.track) else {
            return;
        };
        let injected = &link.room.injected;
        if !injected.is_empty() && frame.data.ends_with(injected) {
            return;
        }
        let track = &incoming.track;
        // In an encrypted call, what is not was not sent by who it says.
        let data = match (link.media.encrypted, track.encrypted) {
            (_, true) => lock(&self.outlets.keys)
                .unlock(&track.identity, frame.kind, &frame.data)
                .map(Arc::from),
            (true, false) => None,
            (false, false) => Some(frame.data),
        };
        let Some(data) = data else {
            incoming.gap = true;
            return;
        };
        if frame.kind == Kind::Audio {
            if let Some(sound) = &*lock(&self.shared.sound) {
                sound.receive(incoming.voice, frame.time, data);
            }
            return;
        }
        let follows = frame.follows && !std::mem::take(&mut incoming.gap);
        let screen = match &incoming.screen {
            Some(screen) => screen,
            None => {
                let Some(peer) = link.subscriber.clone() else {
                    return;
                };
                let id = frame.track;
                let ask = move || peer.send(Input::WantKeyframe(id));
                match Screen::start(incoming.view.clone(), ask) {
                    Ok(screen) => incoming.screen.insert(screen),
                    Err(e) => {
                        log::error!("call: cannot show pictures: {e}");
                        return;
                    }
                }
            }
        };
        screen.receive(Arrived {
            data,
            follows,
            turned: frame.turned,
        });
    }
}
