//! A call between two: the connections with the sound and the pictures that
//! go through them.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_channel::Sender;
use tokio::sync::mpsc;

use crate::links::{Links, MAIN, Track};
use crate::peer::{self, Input, Network, Peer};
use crate::picture::{
    Arrived, Film, Filmed, MOST_BITRATE, OpenCamera, OpenScreen, Screen, Subject,
};
use crate::sound::{self, Sound};
use crate::{CallDescription, Event, IceCandidate, Kind, SdpKind, Setup, View};

/// The other side's voice, of which there is one.
const THEIRS: sound::Voice = 0;
/// What the sound needs, of the bits a second that get through.
const SOUND_BITRATE: u64 = 60_000;

/// What a call uses of this device.
#[derive(Clone)]
pub struct Devices {
    pub sound: Arc<dyn sound::Devices>,
    /// None where there is no camera to use.
    pub camera: Option<OpenCamera>,
    /// None where no screen can be shared.
    pub screen: Option<OpenScreen>,
    pub network: Network,
    /// Only through a TURN server.
    pub relayed: bool,
}

impl Devices {
    /// Whether the user can share a screen here.
    pub fn can_share_screen(&self) -> bool {
        self.screen.is_some()
    }
}

enum Do {
    Describe(CallDescription),
    Candidates(Vec<IceCandidate>),
    Sound(bool),
    Camera(bool),
    Screen(bool),
}

/// Where the pictures go, once they can.
#[derive(Default)]
struct Outlet {
    track: Mutex<Option<(Peer, Track)>>,
    connected: AtomicBool,
    /// Those of the screen instead of the camera's.
    screen: AtomicBool,
}

struct Shared {
    sound: Mutex<Option<Sound>>,
    theirs: Arc<View>,
    own: Arc<View>,
}

/// A call between two, which ends when this is dropped.
pub struct Call {
    tasks: mpsc::UnboundedSender<Do>,
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Call {
    /// The call, and what runs it: on tokio, or in the browser.
    pub fn new(
        devices: Devices,
        setup: Setup,
        events: Sender<Event>,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let (tasks, todo) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            sound: Mutex::default(),
            theirs: View::new(),
            own: View::new(),
        });
        let running = run(devices, setup, events, shared.clone(), todo);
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

    /// Shares a screen the user chooses, in place of the camera's pictures,
    /// or no longer, answered by [`Event::Screen`].
    pub fn set_screen(&self, on: bool) {
        self.send(Do::Screen(on));
    }

    /// The other side's picture.
    pub fn theirs(&self) -> &Arc<View> {
        &self.shared.theirs
    }

    /// What the user shows: what the camera sees, or their screen.
    pub fn own(&self) -> &Arc<View> {
        &self.shared.own
    }

    /// How loud the other side speaks, from 0 to 1.
    pub fn level(&self) -> f32 {
        lock(&self.shared.sound)
            .as_ref()
            .map_or(0., |s| s.level(THEIRS))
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

struct Session {
    devices: Devices,
    links: Links,
    events: Sender<Event>,
    shared: Arc<Shared>,
    started: Instant,
    /// This side offered first. Where both offer at once later, its offer
    /// stands.
    first: bool,
    /// The microphone and the camera are to be on.
    sound: bool,
    camera: bool,
    film: Option<Film>,
    /// The user's screen from when they are asked which, and whether they
    /// chose one.
    screen: Option<Film>,
    sharing: bool,
    /// The camera is to come back on once they stop sharing.
    camera_after: bool,
    /// What becomes of the camera or, if so, the screen, by the number of the
    /// film.
    filmed: mpsc::UnboundedSender<(bool, u64, Filmed)>,
    /// The numbers of the latest films.
    film_number: u64,
    screen_number: u64,
    outlet: Arc<Outlet>,
    /// An offer waits for its answer.
    offered: bool,
    /// It is to start over, and may be lost with the network. Another one is
    /// as good.
    restarting: bool,
    /// The connections that are.
    connected: HashSet<usize>,
    /// Where the sound goes, and where it is going already.
    voice: Option<Track>,
    speaking: Option<Track>,
    screens: HashMap<Track, Screen>,
}

async fn run(
    devices: Devices,
    setup: Setup,
    events: Sender<Event>,
    shared: Arc<Shared>,
    mut todo: mpsc::UnboundedReceiver<Do>,
) {
    let links = Links::start(peer::Config {
        servers: setup.servers,
        network: devices.network.clone(),
        relayed: devices.relayed,
        ..peer::Config::default()
    });
    let (filmed, mut films) = mpsc::unbounded_channel();
    let mut session = Session {
        devices,
        links,
        events,
        shared,
        started: Instant::now(),
        first: setup.offers,
        sound: setup.sound,
        camera: false,
        film: None,
        screen: None,
        sharing: false,
        camera_after: false,
        filmed,
        film_number: 0,
        screen_number: 0,
        outlet: Arc::default(),
        offered: false,
        restarting: false,
        connected: HashSet::new(),
        voice: None,
        speaking: None,
        screens: HashMap::new(),
    };
    if setup.pictures {
        session.set_camera(true);
    }
    if setup.offers {
        let kinds: &[Kind] = if setup.pictures {
            &[Kind::Audio, Kind::Video]
        } else {
            &[Kind::Audio]
        };
        session.offer(kinds);
    }
    loop {
        tokio::select! {
            task = todo.recv() => match task {
                Some(task) => session.carry_out(task),
                None => break,
            },
            event = session.links.next() => {
                let Some((link, event)) = event else { break };
                let over = link == MAIN && matches!(event, peer::Event::Ended(_));
                session.event(link, event);
                if over { break }
            }
            Some((screen, number, filmed)) = films.recv() => {
                session.filmed(screen, number, filmed);
            }
        }
    }
    session.links.close_all();
    session.film = None;
    session.screen = None;
    lock(&session.shared.sound).take();
}

impl Session {
    fn emit(&self, event: Event) {
        // The UI is gone if this fails, and the call ends with it.
        let _ = self.events.try_send(event);
    }

    fn offer(&mut self, kinds: &[Kind]) {
        self.offered = true;
        self.links.offer(kinds);
    }

    /// Offers a track for the user's pictures where there is none yet.
    fn offer_pictures(&mut self) {
        let has_track = lock(&self.outlet.track).is_some();
        let agreeing = self.offered || self.links.is_agreeing();
        let shows = self.camera || self.sharing;
        if shows && self.connected.contains(&MAIN) && !agreeing && !has_track {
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
                self.links.describe(description);
            }
            Do::Candidates(candidates) => {
                for one in candidates {
                    self.links.add_candidate(one);
                }
            }
            Do::Sound(on) => {
                self.sound = on;
                if let Some(sound) = &*lock(&self.shared.sound) {
                    sound.set_muted(!on);
                }
            }
            Do::Camera(on) => {
                if on && self.sharing {
                    self.camera_after = false;
                    self.end_screen();
                    self.emit(Event::Screen(Ok(false)));
                }
                self.set_camera(on);
                self.offer_pictures();
            }
            Do::Screen(true) => self.start_screen(),
            Do::Screen(false) => {
                self.end_screen();
                self.emit(Event::Screen(Ok(false)));
                self.camera_again();
            }
        }
    }

    /// What goes out: the screen, or what the camera sees.
    fn showing(&self) -> Option<&Film> {
        match self.sharing {
            true => self.screen.as_ref(),
            false => self.film.as_ref(),
        }
    }

    /// Has the pictures' connection find out how much gets through.
    fn desire(&self) {
        let shows = self.showing().is_some();
        let rate = if shows { MOST_BITRATE } else { 0 };
        if let Some((peer, _)) = &*lock(&self.outlet.track) {
            peer.send(Input::Desire {
                bitrate: rate,
                least: 0,
            });
        }
    }

    /// Whether the pictures go over this connection.
    fn films_over(&self, link: usize) -> bool {
        let track = lock(&self.outlet.track);
        track.as_ref().is_some_and(|(_, (of, _))| *of == link)
    }

    /// Has the pictures go to this track from now on, if to any.
    fn film_to(&mut self, track: Option<Track>) {
        let to = track.and_then(|track| Some((self.links.peer(track.0)?.clone(), track)));
        *lock(&self.outlet.track) = to;
        self.film_on();
    }

    /// Goes on with the pictures after what they go to changed.
    fn film_on(&self) {
        let connected = self.connected.iter().any(|link| self.films_over(*link));
        self.outlet.connected.store(connected, Ordering::Relaxed);
        self.desire();
        if let Some(film) = self.showing() {
            film.want_keyframe(None);
        }
    }

    /// Has pictures go out from now on, or once the user chose a screen.
    fn start_film(&self, subject: Subject, number: u64) -> Result<Film, String> {
        let screen = matches!(subject, Subject::Screen(_));
        let (outlet, tell) = (self.outlet.clone(), self.filmed.clone());
        let film = Film::start(
            subject,
            self.started,
            self.shared.own.clone(),
            move |encoded| {
                if outlet.connected.load(Ordering::Relaxed)
                    && outlet.screen.load(Ordering::Relaxed) == screen
                    && let Some((peer, (_, track))) = &*lock(&outlet.track)
                {
                    peer.send(Input::Write {
                        track: *track,
                        layer: encoded.layer,
                        time: encoded.time,
                        loudness: None,
                        data: encoded.data,
                    });
                }
            },
            move |filmed| {
                let _ = tell.send((screen, number, filmed));
            },
        );
        film.map_err(|e| format!("{e:#}"))
    }

    fn start_screen(&mut self) {
        if self.screen.is_some() {
            return;
        }
        self.screen_number += 1;
        let film = match self.devices.screen.clone() {
            Some(open) => self.start_film(Subject::Screen(open), self.screen_number),
            None => Err("Anemo cannot share a screen here.".into()),
        };
        match film {
            Ok(film) => self.screen = Some(film),
            Err(why) => self.emit(Event::Screen(Err(why))),
        }
    }

    fn end_screen(&mut self) {
        self.screen = None;
        self.sharing = false;
        self.outlet.screen.store(false, Ordering::Relaxed);
        self.desire();
    }

    /// Turns the camera back on that went off for the screen.
    fn camera_again(&mut self) {
        if std::mem::take(&mut self.camera_after) {
            self.set_camera(true);
            self.offer_pictures();
        }
    }

    fn filmed(&mut self, screen: bool, number: u64, filmed: Filmed) {
        let latest = match screen {
            true => self.screen_number,
            false => self.film_number,
        };
        if number != latest {
            return;
        }
        match (screen, filmed) {
            (true, Filmed::Began) if self.screen.is_some() => {
                self.camera_after = self.camera;
                if self.camera {
                    self.set_camera(false);
                }
                self.sharing = true;
                self.outlet.screen.store(true, Ordering::Relaxed);
                self.film_on();
                self.emit(Event::Screen(Ok(true)));
                self.offer_pictures();
            }
            (true, Filmed::Over(why)) if self.screen.is_some() => {
                self.end_screen();
                self.emit(Event::Screen(why.map_or(Ok(false), Err)));
                self.camera_again();
            }
            (false, Filmed::Over(why)) if self.film.is_some() => {
                self.film = None;
                self.camera = false;
                self.desire();
                self.emit(Event::Camera(why.map_or(Ok(false), Err)));
            }
            // It is over already, or was on from the start.
            _ => {}
        }
    }

    fn set_camera(&mut self, on: bool) {
        self.camera = on;
        if !on {
            self.film = None;
            self.desire();
            self.emit(Event::Camera(Ok(false)));
            return;
        }
        if self.film.is_some() {
            return;
        }
        let Some(open) = self.devices.camera.clone() else {
            self.camera = false;
            self.emit(Event::Camera(Err("There is no camera to use.".into())));
            return;
        };
        self.film_number += 1;
        let film = self.start_film(Subject::Camera(open), self.film_number);
        match film {
            Ok(film) => {
                self.film = Some(film);
                self.desire();
                self.emit(Event::Camera(Ok(true)));
            }
            Err(e) => {
                self.camera = false;
                self.emit(Event::Camera(Err(e)));
            }
        }
    }

    /// Turns the microphone and the speakers on once there is someone to
    /// talk to.
    fn start_sound(&mut self) {
        let connected = |voice: &Track| self.connected.contains(&voice.0);
        let Some(track) = self.voice.filter(connected) else {
            return;
        };
        if self.speaking == Some(track) {
            return;
        }
        let Some(peer) = self.links.peer(track.0).cloned() else {
            return;
        };
        self.speaking = Some(track);
        let (_, track) = track;
        let sound = Sound::start(self.devices.sound.clone(), !self.sound, move |packet| {
            peer.send(Input::Write {
                track,
                layer: None,
                time: packet.time,
                loudness: Some(packet.loudness),
                data: packet.data,
            });
        });
        match sound {
            Ok(sound) => *lock(&self.shared.sound) = Some(sound),
            Err(e) => log::error!("call: no sound: {e:#}"),
        }
    }

    fn event(&mut self, link: usize, event: peer::Event) {
        match event {
            peer::Event::Description { kind, sdp } => {
                self.emit(Event::Description(CallDescription { kind, sdp }));
                // The camera's may have given way to what this answers.
                if kind == SdpKind::Answer {
                    self.offer_pictures();
                }
            }
            peer::Event::Candidate(candidate) => self.emit(Event::Candidates {
                candidates: vec![candidate],
                last: false,
            }),
            peer::Event::AllCandidates => self.emit(Event::Candidates {
                candidates: Vec::new(),
                last: true,
            }),
            peer::Event::Track {
                id, kind, sends, ..
            } => {
                match kind {
                    Kind::Audio => {
                        if sends {
                            self.voice = Some((link, id));
                        }
                        self.start_sound();
                    }
                    Kind::Video => {
                        let track = (link, id);
                        let old = lock(&self.outlet.track).as_ref().map(|(_, old)| *old);
                        if sends {
                            self.film_to(Some(track));
                        } else if old == Some(track) {
                            self.film_to(None);
                        }
                    }
                }
                // What was offered lost to the other side's offer.
                self.offer_pictures();
            }
            peer::Event::Connected => {
                self.connected.insert(link);
                self.film_on();
                self.start_sound();
                self.offer_pictures();
                if link == MAIN {
                    self.emit(Event::Connected);
                }
            }
            peer::Event::Interrupted if link == MAIN => self.emit(Event::Interrupted),
            peer::Event::Interrupted => {}
            peer::Event::Stuck => {
                // What was offered already has to be answered first.
                if link == MAIN && (!self.offered || self.restarting) {
                    self.restarting = self.links.restart();
                    self.offered |= self.restarting;
                }
            }
            peer::Event::Frame(frame) => match frame.kind {
                Kind::Audio => {
                    if let Some(sound) = &*lock(&self.shared.sound) {
                        sound.receive(THEIRS, frame.time, frame.data);
                    }
                }
                Kind::Video => self.show(link, frame),
            },
            peer::Event::KeyframeWanted(_, layer) => {
                if let Some(film) = self.showing() {
                    film.want_keyframe(layer);
                }
            }
            peer::Event::Bitrate(rate) => {
                if let Some(film) = self.showing().filter(|_| self.films_over(link)) {
                    film.set_bitrate(rate.saturating_sub(SOUND_BITRATE));
                }
            }
            peer::Event::Ended(why) if link == MAIN => self.emit(Event::Ended(why)),
            // The sound goes on.
            peer::Event::Ended(_) => {
                self.connected.remove(&link);
                if self.films_over(link) {
                    self.film_to(None);
                }
                self.screens.retain(|(of, _), _| *of != link);
            }
        }
    }

    fn show(&mut self, link: usize, frame: peer::Frame) {
        let id = (link, frame.track);
        if !self.screens.contains_key(&id) {
            let Some(peer) = self.links.peer(link).cloned() else {
                return;
            };
            let ask = move || peer.send(Input::WantKeyframe(frame.track));
            match Screen::start(self.shared.theirs.clone(), ask) {
                Ok(screen) => {
                    self.screens.insert(id, screen);
                    self.emit(Event::Pictures);
                }
                Err(e) => {
                    log::error!("call: cannot show pictures: {e}");
                    return;
                }
            }
        }
        self.screens[&id].receive(Arrived {
            data: frame.data,
            follows: frame.follows,
            turned: frame.turned,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::devices;

    /// Has each track go over a connection of its own, as Dino does.
    fn apart(mut description: CallDescription) -> CallDescription {
        let group = |line: &&str| !line.starts_with("a=group:");
        let lines = description.sdp.split_inclusive('\n').filter(group);
        description.sdp = lines.collect();
        description
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_voice_call_becomes_a_video_call() {
        for unbundled in [false, true] {
            for films in [0, 1] {
                voice_to_video(unbundled, films).await;
            }
        }
    }

    /// Two people talk, then one turns the camera on, and the other sees
    /// it. Then one hangs up.
    async fn voice_to_video(unbundled: bool, films: usize) {
        let _ = env_logger::builder().is_test(true).try_init();
        let ears: [Arc<Mutex<f32>>; 2] = Default::default();
        let (events, happened): (Vec<_>, Vec<_>) = (0..2)
            .map(|_| async_channel::unbounded())
            .collect::<Vec<(Sender<Event>, async_channel::Receiver<Event>)>>()
            .into_iter()
            .unzip();
        let call = |side: usize| {
            let setup = Setup {
                servers: Vec::new(),
                offers: side == 0,
                sound: true,
                pictures: false,
            };
            let (call, running) =
                Call::new(devices(ears[side].clone()), setup, events[side].clone());
            tokio::spawn(running);
            call
        };
        let calls = [call(0), call(1)];
        let mut asked = false;
        let mut seen = None;
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let talk = async {
            while seen.is_none() {
                let (from, event) = tokio::select! {
                    Ok(event) = happened[0].recv() => (0, event),
                    Ok(event) = happened[1].recv() => (1, event),
                    _ = tick.tick() => {
                        if !asked && ears.iter().all(|e| *lock(e) > 0.1) {
                            asked = true;
                            calls[films].set_camera(true);
                        }
                        seen = calls[1 - films].theirs().take();
                        continue;
                    }
                };
                let other = &calls[1 - from];
                match event {
                    Event::Description(description) if unbundled => {
                        other.describe(apart(description));
                    }
                    Event::Description(description) => other.describe(description),
                    Event::Candidates { candidates, .. } => other.add_candidates(candidates),
                    Event::Camera(on) => assert_eq!((from, on), (films, Ok(true))),
                    Event::Ended(why) => panic!("{from} ended: {why:?}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), talk)
            .await
            .expect("a picture within 30 seconds");
        let picture = seen.unwrap();
        assert_eq!((picture.width, picture.height), (640, 360));
        assert!(picture.bgra[2] > 190 && picture.bgra[0] < 60);
        assert!(calls[films].own().take().is_some());
        assert_eq!(calls[0].problem(), None);

        let [caller, _callee] = calls;
        drop(caller);
        // The other side notices without being told.
        let ended = async { while !matches!(happened[1].recv().await, Ok(Event::Ended(None))) {} };
        tokio::time::timeout(Duration::from_secs(3), ended)
            .await
            .expect("the end noticed");
    }

    /// In a voice call one turns the camera on, then shares a screen, which
    /// the other sees instead, and then no longer, and the camera is back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_takes_the_place_of_the_camera() {
        for camera in [true, false] {
            screen_for_camera(camera).await;
        }
    }

    async fn screen_for_camera(camera: bool) {
        let _ = env_logger::builder().is_test(true).try_init();
        let (events, happened): (Vec<_>, Vec<_>) =
            [async_channel::unbounded(), async_channel::unbounded()]
                .into_iter()
                .unzip();
        let calls = [true, false].map(|offers| {
            let setup = Setup {
                servers: Vec::new(),
                offers,
                sound: true,
                pictures: false,
            };
            let events = events[usize::from(!offers)].clone();
            let (call, running) = Call::new(devices(Default::default()), setup, events);
            tokio::spawn(running);
            call
        });
        let red = |p: &crate::Picture| p.bgra[2] > 190 && p.bgra[0] < 60;
        let blue = |p: &crate::Picture| p.bgra[0] > 190 && p.bgra[2] < 60;
        let mut told = Vec::new();
        let mut step = if camera { 0 } else { 1 };
        let mut connected = false;
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let talk = async {
            while step < 4 {
                let (from, event) = tokio::select! {
                    Ok(event) = happened[0].recv() => (0, event),
                    Ok(event) = happened[1].recv() => (1, event),
                    _ = tick.tick() => {
                        let seen = calls[0].theirs().take();
                        match step {
                            1 if !camera && connected => {
                                calls[1].set_screen(true);
                                step = 2;
                            }
                            1 if camera && seen.as_ref().is_some_and(red) => {
                                calls[1].set_screen(true);
                                step = 2;
                            }
                            2 if seen.as_ref().is_some_and(blue) => {
                                calls[1].set_screen(false);
                                step = if camera { 3 } else { 4 };
                            }
                            3 if seen.as_ref().is_some_and(red) => step = 4,
                            _ => {}
                        }
                        continue;
                    }
                };
                match event {
                    Event::Description(description) => calls[1 - from].describe(description),
                    Event::Candidates { candidates, .. } => {
                        calls[1 - from].add_candidates(candidates);
                    }
                    Event::Connected if from == 1 => {
                        connected = true;
                        if step == 0 {
                            calls[1].set_camera(true);
                            step = 1;
                        }
                    }
                    Event::Camera(on) => told.push(("camera", on)),
                    Event::Screen(on) => told.push(("screen", on)),
                    Event::Ended(why) => panic!("{from} ended: {why:?}"),
                    _ => {}
                }
            }
        };
        let talked = tokio::time::timeout(Duration::from_secs(40), talk).await;
        assert!(talked.is_ok(), "stuck at step {step}, told {told:?}");
        if camera {
            let expected = [
                ("camera", Ok(true)),
                ("camera", Ok(false)),
                ("screen", Ok(true)),
                ("screen", Ok(false)),
                ("camera", Ok(true)),
            ];
            assert_eq!(told, expected);
        } else {
            assert_eq!(told[0], ("screen", Ok(true)));
        }
    }

    /// A video call answered with video needs no second offer: the line for
    /// pictures carries both ways.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_video_call_is_agreed_on_at_once() {
        for unbundled in [false, true] {
            video_at_once(unbundled).await;
        }
    }

    async fn video_at_once(unbundled: bool) {
        let _ = env_logger::builder().is_test(true).try_init();
        let (events, happened): (Vec<_>, Vec<_>) =
            [async_channel::unbounded(), async_channel::unbounded()]
                .into_iter()
                .unzip();
        let calls = [true, false].map(|offers| {
            let setup = Setup {
                servers: Vec::new(),
                offers,
                sound: true,
                pictures: true,
            };
            let events = events[usize::from(!offers)].clone();
            let (call, running) = Call::new(devices(Default::default()), setup, events);
            tokio::spawn(running);
            call
        });
        let mut descriptions = Vec::new();
        let mut seen = [false; 2];
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let talk = async {
            while seen != [true; 2] {
                let (from, event) = tokio::select! {
                    Ok(event) = happened[0].recv() => (0, event),
                    Ok(event) = happened[1].recv() => (1, event),
                    _ = tick.tick() => {
                        for (seen, call) in seen.iter_mut().zip(&calls) {
                            *seen |= call.theirs().take().is_some();
                        }
                        continue;
                    }
                };
                match event {
                    Event::Description(description) => {
                        descriptions.push((from, description.kind));
                        let description = match unbundled {
                            true => apart(description),
                            false => description,
                        };
                        calls[1 - from].describe(description);
                    }
                    Event::Candidates { candidates, .. } => {
                        calls[1 - from].add_candidates(candidates);
                    }
                    Event::Ended(why) => panic!("{from} ended: {why:?}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), talk)
            .await
            .expect("pictures both ways within 30 seconds");
        assert_eq!(descriptions, [(0, SdpKind::Offer), (1, SdpKind::Answer)]);
    }

    /// Someone goes from one network to another, and the talk goes on: at
    /// once where the other side can be told of the new address, with
    /// connections of their own too, and by starting over where both moved
    /// and no address gets through.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_goes_on_in_another_network() {
        for (unbundled, both) in [(false, false), (true, false), (false, true)] {
            moves(unbundled, both).await;
        }
    }

    async fn moves(unbundled: bool, both: bool) {
        let _ = env_logger::builder().is_test(true).try_init();
        let ears: [Arc<Mutex<f32>>; 2] = Default::default();
        let (events, happened): (Vec<_>, Vec<_>) =
            [async_channel::unbounded(), async_channel::unbounded()]
                .into_iter()
                .unzip();
        let places = [1, 2].map(|host| Arc::new(Mutex::new(vec![[127, 0, 0, host].into()])));
        let calls = [0, 1].map(|side: usize| {
            let setup = Setup {
                servers: Vec::new(),
                offers: side == 0,
                sound: true,
                pictures: false,
            };
            let devices = Devices {
                network: Network::Within(places[side].clone()),
                ..devices(ears[side].clone())
            };
            let (call, running) = Call::new(devices, setup, events[side].clone());
            tokio::spawn(running);
            call
        });
        let mut moved = false;
        let mut lost = [false; 2];
        let mut offers = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let talk = async {
            loop {
                let (from, event) = tokio::select! {
                    Ok(event) = happened[0].recv() => (0, event),
                    Ok(event) = happened[1].recv() => (1, event),
                    _ = tick.tick() => {
                        let heard = ears.iter().all(|e| *lock(e) > 0.1);
                        if heard && moved && lost == [false; 2] {
                            return;
                        }
                        if heard && !moved {
                            moved = true;
                            // For a moment there is no network at all.
                            for side in 0..=usize::from(both) {
                                lost[side] = true;
                                lock(&places[side]).clear();
                                let place = places[side].clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(1500)).await;
                                    let host = 3 + side as u8;
                                    lock(&place).push([127, 0, 0, host].into());
                                });
                            }
                        }
                        continue;
                    }
                };
                let other = &calls[1 - from];
                match event {
                    Event::Description(description) => {
                        offers += usize::from(description.kind == SdpKind::Offer);
                        other.describe(match unbundled {
                            true => apart(description),
                            false => description,
                        });
                    }
                    Event::Candidates { .. } if moved && both => {}
                    Event::Candidates { candidates, .. } => other.add_candidates(candidates),
                    Event::Connected if moved => {
                        lost[from] = false;
                        *lock(&ears[from]) = 0.;
                    }
                    Event::Ended(why) => panic!("{from} ended: {why:?}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), talk)
            .await
            .expect("they talk again within 30 seconds");
        assert_eq!(offers > 1, both, "{offers} offers");
    }
}
