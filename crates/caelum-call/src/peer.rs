// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! One WebRTC connection: str0m with sockets, the addresses others reach
//! this device at, and time. It carries encoded sound and pictures, and
//! knows nothing of what they hold.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::config::DtlsCert;
use str0m::format::Codec;
use str0m::media::{
    Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid, Rid, Simulcast,
    SimulcastLayer,
};
use str0m::net::{Protocol, Receive};
use str0m::rtp::VideoOrientation;
use str0m::{
    Candidate, CandidateKind, Event as RtcEvent, IceConnectionState, IceCreds, Input as RtcInput,
    Output, Rtc,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::stun::{self, Builder, Class, Message, Transaction};
use crate::turn::{self, Splitter, Turn};
use crate::{IceCandidate, IceServer, Kind, Layer, SCREEN_STREAM, SdpKind, Source, tls};

/// Longer than any packet of a call.
const DATAGRAM: usize = 2048;
/// How long the two sides may look for a way to each other, and how long a
/// lost one may take to come back.
const CONNECT_WITHIN: Duration = Duration::from_secs(30);
const RETURN_WITHIN: Duration = Duration::from_secs(40);
/// How long a lost way may come back by itself before the two sides are to
/// start over looking for one, and how long that may take before they are to
/// do so again.
const STUCK_AFTER: Duration = Duration::from_secs(3);
const STUCK_AGAIN: Duration = Duration::from_secs(8);
/// How often this device's addresses are looked at. No system tells of
/// changes in the same way.
const LOOK_AROUND: Duration = Duration::from_secs(1);
/// What a video starts at, until it is known how much gets through.
const FIRST_BITRATE: u64 = 600_000;
/// Sound louder than this, in decibels below the loudest there can be,
/// counts as speech.
const SPEECH: i8 = -50;
const STUN_AGAIN: Duration = Duration::from_millis(500);
const STUN_TRIES: u32 = 5;

/// A track to offer.
#[derive(Clone, Debug)]
pub struct NewTrack {
    pub kind: Kind,
    /// The other side sends one back in its place.
    pub both_ways: bool,
    /// The names of the stream and the track, which the other side sees.
    pub stream: String,
    pub track: String,
    /// Its pictures go out in several sizes at once.
    pub layered: bool,
}

impl NewTrack {
    /// What the user sends in a call between two. The sound and the camera's
    /// pictures are of one stream, as some clients show only one. A screen
    /// has its own, in which the other side sends nothing back.
    pub fn own(source: Source) -> Self {
        let screen = source == Source::Screen;
        Self {
            kind: source.kind(),
            both_ways: !screen,
            stream: if screen { SCREEN_STREAM } else { "caelum" }.into(),
            track: source.track_name().into(),
            layered: false,
        }
    }
}

/// What to do with a connection.
#[derive(Debug)]
pub enum Input {
    /// Offer these tracks, besides the ones there are; answered by
    /// [`Event::Description`].
    Offer(Vec<NewTrack>),
    /// Offer to start over looking for a way to each other (an ICE restart),
    /// with all else as it is.
    Restart,
    /// What the other side offers, answered by [`Event::Description`], or
    /// its answer.
    Remote {
        kind: SdpKind,
        sdp: String,
    },
    /// Where the other side can be reached, too.
    Candidate(String),
    /// Send an encoded frame. `time` counts 48000ths of a second for sound,
    /// and 90000ths for pictures. `loudness` is the sound's, `layer` that of
    /// pictures that go out in several.
    Write {
        track: Mid,
        layer: Option<Layer>,
        time: u64,
        loudness: Option<i8>,
        data: Vec<u8>,
    },
    /// Ask for a picture that needs none before it.
    WantKeyframe(Mid),
    /// The bitrate the pictures would use if they could, and the one to find
    /// out about even where they use less: that much goes out, as far as it
    /// gets through.
    Desire {
        bitrate: u64,
        least: u64,
    },
    Close,
}

/// How a picture is turned from upright.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Turned {
    #[default]
    Upright,
    Quarter,
    Half,
    ThreeQuarters,
}

/// An encoded frame that arrived.
#[derive(Debug)]
pub struct Frame {
    pub track: Mid,
    pub kind: Kind,
    pub time: u64,
    pub data: Arc<[u8]>,
    /// Nothing is missing between it and the one before.
    pub follows: bool,
    pub turned: Turned,
}

#[derive(Debug)]
pub enum Event {
    /// What to tell the other side of this one.
    Description {
        kind: SdpKind,
        sdp: String,
    },
    /// Another address of this device to tell the other side.
    Candidate(IceCandidate),
    /// There are no more addresses.
    AllCandidates,
    /// Tracks both sides know now, with whether this side may send in them.
    Track {
        id: Mid,
        kind: Kind,
        sends: bool,
        /// The other side's name for the stream and the track.
        stream: String,
        name: String,
        /// What this side called the track, if it offered it.
        own: Option<String>,
    },
    Connected,
    /// Nothing arrives; it may come back.
    Interrupted,
    /// It did not come back by itself. Said again for as long as that is so.
    Stuck,
    Frame(Frame),
    /// The other side wants a picture that needs none before it, of one
    /// layer or of all.
    KeyframeWanted(Mid, Option<Layer>),
    /// About how many bits a second get through.
    Bitrate(u64),
    /// It is over, with why unless one side closed it.
    Ended(Option<String>),
}

/// Where this device can be reached.
#[derive(Clone, Default)]
pub enum Network {
    /// At the addresses it has.
    #[default]
    Whole,
    /// At these, which are its own: for tests.
    Within(Arc<Mutex<Vec<IpAddr>>>),
}

impl Network {
    pub fn loopback() -> Self {
        Self::Within(Arc::new(Mutex::new(vec![Ipv4Addr::LOCALHOST.into()])))
    }

    /// The addresses now, unless they cannot be told.
    fn addresses(&self) -> Option<Vec<IpAddr>> {
        match self {
            Self::Whole => caelum_core::net::addresses(),
            Self::Within(these) => {
                Some(these.lock().unwrap_or_else(PoisonError::into_inner).clone())
            }
        }
    }
}

/// How to connect.
#[derive(Clone, Default)]
pub struct Config {
    pub servers: Vec<IceServer>,
    pub network: Network,
    /// Only through a TURN server.
    pub relayed: bool,
    /// Its own if there is none.
    pub identity: Option<Identity>,
    /// It chooses the way between the two, as who offers first does, even
    /// if it answers.
    pub controls: bool,
}

/// What the other side knows this one by. Connections that share it can
/// each stand for the others in what the other side was told.
#[derive(Clone)]
pub struct Identity {
    credentials: IceCreds,
    certificate: DtlsCert,
}

impl Identity {
    pub fn new() -> Option<Self> {
        let provider = str0m::crypto::from_feature_flags().dtls_provider;
        Some(Self {
            credentials: IceCreds::new(),
            certificate: provider.generate_certificate()?,
        })
    }
}

/// A connection, which ends when this is dropped.
#[derive(Clone)]
pub struct Peer(mpsc::UnboundedSender<Input>);

impl Peer {
    /// Starts one on the tokio runtime this is called in.
    pub fn start(config: Config) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (input, inputs) = mpsc::unbounded_channel();
        let (events, output) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let ended = match Task::new(config, events.clone()).await {
                Ok(task) => task.run(inputs).await,
                Err(e) => Err(e),
            };
            let why = ended.err().map(|e| format!("{e:#}"));
            let _ = events.send(Event::Ended(why));
        });
        (Self(input), output)
    }

    pub fn send(&self, input: Input) {
        // The task says itself when it ends.
        let _ = self.0.send(input);
    }
}

/// What the sockets and the look-ups of names bring.
enum Arrived {
    Packet {
        socket: usize,
        from: SocketAddr,
        data: Vec<u8>,
    },
    /// A message from the TURN server `relay`.
    Relayed {
        relay: usize,
        data: Vec<u8>,
    },
    RelayLost {
        relay: usize,
        why: String,
    },
    /// The name of this URL's STUN server was looked up.
    StunServer(usize, SocketAddr),
    /// A TURN server is reached this way.
    TurnServer {
        username: String,
        password: String,
        route: Route,
        relay: usize,
        url: usize,
    },
    /// A look-up of this URL came to nothing.
    NoServer(usize, String),
}

/// How a TURN server is reached.
enum Route {
    /// From one of the sockets there are.
    Udp { socket: usize, server: SocketAddr },
    /// Over a stream of its own, by this device's address.
    Stream {
        local: SocketAddr,
        messages: mpsc::UnboundedSender<Vec<u8>>,
    },
}

struct Relay {
    turn: Turn,
    route: Route,
    /// Which of the URLs it is reached by.
    url: usize,
    since: Instant,
}

struct Socket {
    socket: Arc<UdpSocket>,
    address: SocketAddr,
    reader: tokio::task::AbortHandle,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A question to a STUN server for the address it sees.
struct Asked {
    socket: usize,
    server: SocketAddr,
    again: Instant,
    tries: u32,
    bytes: Vec<u8>,
}

struct Task {
    rtc: Rtc,
    events: mpsc::UnboundedSender<Event>,
    network: Network,
    servers: Vec<(ServerUrl, IceServer)>,
    sockets: BTreeMap<usize, Socket>,
    /// This device's addresses that are in use, each with the one of its own
    /// that it goes by.
    own: Vec<(IpAddr, Candidate)>,
    arrived: mpsc::UnboundedReceiver<Arrived>,
    arrive: mpsc::UnboundedSender<Arrived>,
    asked: HashMap<Transaction, Asked>,
    relays: HashMap<usize, Relay>,
    /// What the next socket or relay goes by.
    next: usize,
    /// The URLs whose look-ups are on their way.
    looking: HashSet<usize>,
    gathered: bool,
    relayed: bool,
    controls: bool,
    pending: Option<SdpPendingOffer>,
    /// What this side offered, which str0m does not announce.
    offered: Vec<Mid>,
    /// The stream and the name of each track this side offered.
    names: HashMap<Mid, String>,
    /// The other side was told of this one, so that further addresses go by
    /// themselves.
    described: bool,
    waiting: Vec<IceCandidate>,
    tracks: HashMap<Mid, bool>,
    /// The other side is known, so the two look for each other.
    looking_since: Option<Instant>,
    lost_since: Option<Instant>,
    /// Whoever listens knows that it is lost.
    told_lost: bool,
    /// When to say that it does not come back by itself.
    stuck_at: Option<Instant>,
    /// The two sides agreed on how to look for each other, and are to have
    /// the time for it until then.
    patient_until: Option<Instant>,
    connected: bool,
}

impl Task {
    async fn new(config: Config, events: mpsc::UnboundedSender<Event>) -> Result<Self> {
        let mut builder = Rtc::builder()
            .clear_codecs()
            .enable_opus(true, false)
            .enable_vp8(true)
            .enable_bwe(Some(Bitrate::bps(FIRST_BITRATE)))
            // A lost packet of sound is not worth waiting long for.
            .set_reordering_size_audio(5);
        if let Some(identity) = config.identity.clone() {
            builder = builder
                .set_local_ice_credentials(identity.credentials)
                .set_dtls_cert(identity.certificate);
        }
        let (arrive, arrived) = mpsc::unbounded_channel();
        let mut servers = Vec::new();
        for server in config.servers {
            for url in &server.urls {
                match ServerUrl::parse(url) {
                    Some(url) => servers.push((url, server.clone())),
                    None => log::debug!("call: a server address Caelum does not know"),
                }
            }
        }
        let mut task = Self {
            rtc: builder.build(Instant::now()),
            events,
            network: config.network,
            servers,
            sockets: BTreeMap::new(),
            own: Vec::new(),
            arrived,
            arrive,
            asked: HashMap::new(),
            relays: HashMap::new(),
            next: 0,
            looking: HashSet::new(),
            gathered: false,
            relayed: config.relayed,
            controls: config.controls,
            pending: None,
            offered: Vec::new(),
            names: HashMap::new(),
            described: false,
            waiting: Vec::new(),
            tracks: HashMap::new(),
            looking_since: None,
            lost_since: None,
            told_lost: false,
            stuck_at: None,
            patient_until: None,
            connected: false,
        };
        task.look_around().await;
        if task.sockets.is_empty() {
            bail!("this device is not connected to a network");
        }
        Ok(task)
    }

    /// Finds out which addresses this device has now: with those that are
    /// new it can be reached at once, and what went by those that are gone
    /// is of no use any more.
    async fn look_around(&mut self) {
        let Some(there) = self.network.addresses() else {
            return;
        };
        let gone: Vec<IpAddr> = self
            .sockets
            .values()
            .map(|socket| socket.address.ip())
            .filter(|ip| !there.contains(ip))
            .collect();
        if !gone.is_empty() {
            log::debug!("call: the device lost {} of its addresses", gone.len());
            self.leave(&gone);
        }
        let mut found = false;
        for address in there {
            if self.sockets.values().any(|s| s.address.ip() == address) {
                continue;
            }
            let bound = async {
                let socket = Arc::new(UdpSocket::bind(SocketAddr::new(address, 0)).await?);
                let address = socket.local_addr()?;
                io::Result::Ok((socket, address))
            };
            let (socket, address) = match bound.await {
                Ok(bound) => bound,
                Err(e) => {
                    log::debug!("call: cannot use one of the device's addresses: {e}");
                    continue;
                }
            };
            self.next += 1;
            let reader = tokio::spawn(read(socket.clone(), self.next, self.arrive.clone()));
            let socket = Socket {
                socket,
                address,
                reader: reader.abort_handle(),
            };
            self.sockets.insert(self.next, socket);
            if let Ok(candidate) = Candidate::host(address, "udp") {
                self.found(address, candidate);
            }
            found = true;
        }
        if found {
            self.gather();
        }
    }

    /// Stops using what went by these addresses of the device.
    fn leave(&mut self, gone: &[IpAddr]) {
        self.sockets
            .retain(|_, socket| !gone.contains(&socket.address.ip()));
        let sockets = &self.sockets;
        self.asked
            .retain(|_, asked| sockets.contains_key(&asked.socket));
        self.relays.retain(|_, relay| match &relay.route {
            Route::Udp { socket, .. } => sockets.contains_key(socket),
            Route::Stream { local, .. } => !gone.contains(&local.ip()),
        });
        self.forget(|local, _| gone.contains(&local));
    }

    fn drop_relay(&mut self, ix: usize) {
        self.relays.remove(&ix);
        let there: Vec<_> = self.relays.values().map(|r| r.turn.relayed()).collect();
        self.forget(|_, candidate| {
            candidate.kind() == CandidateKind::Relayed && !there.contains(&Some(candidate.addr()))
        });
    }

    /// Has no more packets go by some of this device's addresses.
    fn forget(&mut self, which: impl Fn(IpAddr, &Candidate) -> bool) {
        for (_, candidate) in self.own.extract_if(.., |(local, c)| which(*local, c)) {
            self.rtc.direct_api().invalidate_candidate(&candidate);
        }
    }

    /// Looks the servers up, each on its own, as one may be slow. A relay
    /// there already is enough, but every new address may be seen as
    /// another one from outside.
    fn gather(&mut self) {
        let local: Vec<(usize, SocketAddr)> = self
            .sockets
            .iter()
            .map(|(ix, s)| (*ix, s.address))
            .collect();
        for (ix, (url, server)) in self.servers.iter().enumerate() {
            let relayed = self.relays.values().any(|relay| relay.url == ix);
            if relayed || !self.looking.insert(ix) {
                continue;
            }
            self.next += 1;
            let (relay, arrive, local) = (self.next, self.arrive.clone(), local.clone());
            let (url, server) = (url.clone(), server.clone());
            tokio::spawn(async move {
                let found = find(url, server, &local, (ix, relay), &arrive).await;
                let _ =
                    arrive.send(found.unwrap_or_else(|e| Arrived::NoServer(ix, format!("{e:#}"))));
            });
        }
    }

    async fn run(mut self, mut inputs: mpsc::UnboundedReceiver<Input>) -> Result<()> {
        let mut look = tokio::time::interval(LOOK_AROUND);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let deadline = self.drain()?;
            self.flush_relays();
            // The other side closed it, which str0m tells no other way.
            if !self.rtc.is_alive() {
                self.close();
                return Ok(());
            }
            self.check_gathered();
            let now = Instant::now();
            let deadline = self.deadlines().fold(deadline, Instant::min);
            tokio::select! {
                // Closing and signalling come before the media.
                biased;
                input = inputs.recv() => match input {
                    None | Some(Input::Close) => {
                        self.close();
                        return Ok(());
                    }
                    Some(input) => self.input(input)?,
                },
                Some(arrived) = self.arrived.recv() => self.arrived(arrived)?,
                _ = look.tick() => self.look_around().await,
                () = tokio::time::sleep_until(deadline.max(now).into()) => self.on_time()?,
            }
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Lets str0m do all it has to do, and says when it wants to go on.
    fn drain(&mut self) -> Result<Instant> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(at) => return Ok(at),
                Output::Transmit(packet) => {
                    self.transmit(packet.source, packet.destination, &packet.contents);
                }
                Output::Event(event) => self.event(event),
            }
        }
    }

    fn transmit(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) {
        if let Some(socket) = self.sockets.values().find(|s| s.address == from) {
            send_to(&socket.socket, data, to);
        } else if let Some(relay) = self
            .relays
            .values_mut()
            .find(|r| r.turn.relayed() == Some(from))
        {
            relay.turn.send(to, data, Instant::now());
        }
    }

    fn flush_relays(&mut self) {
        for relay in self.relays.values_mut() {
            while let Some(message) = relay.turn.transmit() {
                match &relay.route {
                    Route::Udp { socket, server } => {
                        if let Some(socket) = self.sockets.get(socket) {
                            send_to(&socket.socket, &message, *server);
                        }
                    }
                    Route::Stream { messages, .. } => {
                        let _ = messages.send(message);
                    }
                }
            }
        }
    }

    fn event(&mut self, event: RtcEvent) {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.found_again();
                self.emit(Event::Connected);
            }
            RtcEvent::IceConnectionStateChange(state) if self.connected => match state {
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    let told = self.told_lost;
                    self.found_again();
                    if told {
                        self.emit(Event::Connected);
                    }
                }
                // There may be another way, or a new one is looked for while
                // the old one still works for the other side: worth telling
                // only if it takes a while.
                IceConnectionState::Checking => self.lost(),
                IceConnectionState::Disconnected => {
                    self.lost();
                    self.tell_lost();
                }
                IceConnectionState::New => {}
            },
            RtcEvent::IceConnectionStateChange(_) => {}
            RtcEvent::MediaAdded(added) => self.note_track(added.mid),
            RtcEvent::MediaChanged(changed) => {
                self.tracks.remove(&changed.mid);
                self.note_track(changed.mid);
            }
            RtcEvent::MediaData(data) => {
                let kind = match data.params.spec().codec {
                    Codec::Opus => Kind::Audio,
                    Codec::Vp8 => Kind::Video,
                    _ => return,
                };
                self.emit(Event::Frame(Frame {
                    track: data.mid,
                    kind,
                    time: data.time.numer(),
                    follows: data.contiguous,
                    turned: match data.ext_vals.video_orientation {
                        Some(VideoOrientation::Deg90) => Turned::Quarter,
                        Some(VideoOrientation::Deg180) => Turned::Half,
                        Some(VideoOrientation::Deg270) => Turned::ThreeQuarters,
                        _ => Turned::Upright,
                    },
                    data: data.data,
                }));
            }
            RtcEvent::KeyframeRequest(request) => {
                let of = |layer: &Layer| request.rid == Some(Rid::from(layer.id()));
                let layer = Layer::ALL.into_iter().find(of);
                self.emit(Event::KeyframeWanted(request.mid, layer));
            }
            RtcEvent::EgressBitrateEstimate(
                BweKind::Twcc { estimate: rate, .. } | BweKind::Remb { estimate: rate, .. },
            ) => {
                self.emit(Event::Bitrate(rate.as_u64()));
            }
            _ => {}
        }
    }

    fn lost(&mut self) {
        if self.lost_since.is_none() {
            let now = Instant::now();
            self.lost_since = Some(now);
            self.stuck_at = Some(now + STUCK_AFTER).max(self.patient_until);
        }
    }

    /// Gives a new start the time it needs.
    fn start_over(&mut self) {
        self.patient_until = Some(Instant::now() + STUCK_AGAIN);
        self.stuck_at = self
            .stuck_at
            .max(self.patient_until.filter(|_| self.stuck_at.is_some()));
    }

    fn tell_lost(&mut self) {
        if !std::mem::replace(&mut self.told_lost, true) {
            self.emit(Event::Interrupted);
        }
    }

    fn found_again(&mut self) {
        self.lost_since = None;
        self.stuck_at = None;
        self.told_lost = false;
    }

    /// Tells of a track once per direction.
    fn note_track(&mut self, id: Mid) {
        let Some(media) = self.rtc.media(id) else {
            return;
        };
        let sends = media.direction().is_sending();
        if self.tracks.insert(id, sends) == Some(sends) {
            return;
        }
        let kind = match media.kind() {
            MediaKind::Audio => Kind::Audio,
            MediaKind::Video => Kind::Video,
        };
        let event = Event::Track {
            id,
            kind,
            sends,
            stream: media.stream_id().to_owned(),
            name: media.track_id().to_owned(),
            own: self.names.get(&id).and_then(|name| {
                let (_, track) = name.split_once(' ')?;
                Some(track.to_owned())
            }),
        };
        self.emit(event);
    }

    fn input(&mut self, input: Input) -> Result<()> {
        match input {
            Input::Offer(tracks) => {
                let mut change = self.rtc.sdp_api();
                for track in tracks {
                    let name = format!("{} {}", track.stream, track.track);
                    let id = change.add_media(
                        match track.kind {
                            Kind::Audio => MediaKind::Audio,
                            Kind::Video => MediaKind::Video,
                        },
                        if track.both_ways {
                            Direction::SendRecv
                        } else {
                            Direction::SendOnly
                        },
                        Some(track.stream),
                        Some(track.track),
                        track.layered.then(|| {
                            let layers = Layer::ALL.iter().rev();
                            Simulcast {
                                send: layers
                                    .map(|l| SimulcastLayer {
                                        rid: Rid::from(l.id()),
                                        attributes: None,
                                    })
                                    .collect(),
                                recv: Vec::new(),
                            }
                        }),
                    );
                    self.offered.push(id);
                    self.names.insert(id, name);
                }
                let Some((offer, pending)) = change.apply() else {
                    return Ok(());
                };
                self.pending = Some(pending);
                self.describe(SdpKind::Offer, offer.to_sdp_string());
            }
            Input::Restart => {
                // Relays from before it was lost did not help.
                let old: Vec<usize> = self
                    .relays
                    .iter()
                    .filter(|(_, relay)| self.lost_since.is_some_and(|at| relay.since < at))
                    .map(|(ix, _)| *ix)
                    .collect();
                for ix in old {
                    self.drop_relay(ix);
                }
                let mut change = self.rtc.sdp_api();
                change.ice_restart(true);
                let Some((offer, pending)) = change.apply() else {
                    return Ok(());
                };
                self.pending = Some(pending);
                self.describe(SdpKind::Offer, offer.to_sdp_string());
                self.gathered = false;
                self.gather();
            }
            Input::Remote {
                kind: SdpKind::Offer,
                sdp,
            } => {
                let offer = SdpOffer::from_sdp_string(&sdp)
                    .map_err(|e| anyhow!("the other side's offer makes no sense: {e}"))?;
                // Theirs stands where both offer at once.
                self.pending = None;
                let answer = self.rtc.sdp_api().accept_offer(offer)?;
                self.start_over();
                if self.controls {
                    self.rtc.direct_api().set_ice_controlling(true);
                }
                self.looking_since.get_or_insert_with(Instant::now);
                let answer = answer.to_sdp_string();
                // str0m tells of them one by one, and only after it is
                // connected. Who listens would offer a track that is
                // there already.
                for id in answer.lines().filter_map(|l| l.strip_prefix("a=mid:")) {
                    self.note_track(id.into());
                }
                self.describe(SdpKind::Answer, answer);
            }
            Input::Remote {
                kind: SdpKind::Answer,
                sdp,
            } => {
                let Some(pending) = self.pending.take() else {
                    log::debug!("call: an answer to nothing");
                    return Ok(());
                };
                let answer = SdpAnswer::from_sdp_string(&sdp)
                    .map_err(|e| anyhow!("the other side's answer makes no sense: {e}"))?;
                self.rtc.sdp_api().accept_answer(pending, answer)?;
                self.start_over();
                self.looking_since.get_or_insert_with(Instant::now);
                for id in std::mem::take(&mut self.offered) {
                    self.note_track(id);
                }
            }
            // Browsers hide some addresses behind names of the local
            // network, and TCP is not used: neither parses or helps.
            Input::Candidate(line) => {
                let line = line.trim().trim_start_matches("a=");
                match Candidate::from_sdp_string(line) {
                    Ok(candidate) if candidate.proto() == Protocol::Udp => {
                        self.rtc.add_remote_candidate(candidate);
                    }
                    Ok(_) => {}
                    Err(e) => log::debug!("call: an address of no use: {e}"),
                }
            }
            Input::Write {
                track,
                layer,
                time,
                loudness,
                data,
            } => {
                let Some(kind) = self.rtc.media(track).map(|m| m.kind()) else {
                    return Ok(());
                };
                let (codec, time) = match kind {
                    MediaKind::Audio => (
                        Codec::Opus,
                        MediaTime::new(time, Frequency::FORTY_EIGHT_KHZ),
                    ),
                    MediaKind::Video => (Codec::Vp8, MediaTime::from_90khz(time)),
                };
                let Some(writer) = self.rtc.writer(track) else {
                    return Ok(());
                };
                let payload = writer
                    .payload_params()
                    .find(|p| p.spec().codec == codec)
                    .map(|p| p.pt());
                let Some(payload) = payload else {
                    return Ok(());
                };
                // Browsers and media servers find out by this who speaks.
                let writer = match loudness {
                    Some(loudness) => writer.audio_level(loudness, loudness > SPEECH),
                    None => writer,
                };
                let writer = match layer {
                    Some(layer) => writer.rid(Rid::from(layer.id())),
                    None => writer,
                };
                if let Err(e) = writer.write(payload, Instant::now(), time, data) {
                    log::debug!("call: a frame did not go: {e}");
                }
            }
            Input::WantKeyframe(track) => {
                if let Some(mut writer) = self.rtc.writer(track) {
                    for kind in [KeyframeRequestKind::Pli, KeyframeRequestKind::Fir] {
                        if writer.is_request_keyframe_possible(kind) {
                            if let Err(e) = writer.request_keyframe(None, kind) {
                                log::debug!("call: cannot ask for a picture: {e}");
                            }
                            break;
                        }
                    }
                }
            }
            Input::Desire { bitrate, least } => {
                self.rtc
                    .bwe()
                    .set_bitrate(Bitrate::bps(least), Bitrate::bps(bitrate));
            }
            Input::Close => {}
        }
        Ok(())
    }

    fn describe(&mut self, kind: SdpKind, sdp: String) {
        let sdp = named(&sdp, &self.names);
        self.emit(Event::Description { kind, sdp });
        self.described = true;
        // What was found before is in the description.
        self.waiting.clear();
    }

    /// Adds an address of this device, which goes by its `local` one, and
    /// tells the other side.
    fn found(&mut self, local: SocketAddr, candidate: Candidate) {
        if self.relayed && candidate.kind() != CandidateKind::Relayed {
            return;
        }
        let line = candidate.to_sdp_string();
        if self.rtc.add_local_candidate(candidate.clone()).is_none() {
            return;
        }
        self.own.push((local.ip(), candidate));
        if self.described {
            self.emit(Event::Candidate(IceCandidate {
                candidate: line,
                // All tracks share the first one's connection.
                mid: self.first_track(),
                line: Some(0),
            }));
        }
    }

    fn first_track(&self) -> Option<String> {
        // str0m bundles everything; peers take any line of the bundle.
        self.tracks.keys().map(ToString::to_string).min()
    }

    fn arrived(&mut self, arrived: Arrived) -> Result<()> {
        match arrived {
            Arrived::Packet { socket, from, data } => self.packet(socket, from, &data)?,
            Arrived::Relayed { relay, data } => self.relayed(relay, &data)?,
            Arrived::RelayLost { relay, why } => {
                log::debug!("call: the connection to a TURN server is gone: {why}");
                self.drop_relay(relay);
            }
            Arrived::StunServer(url, server) => {
                self.looking.remove(&url);
                for (ix, socket) in &self.sockets {
                    if socket.address.is_ipv4() != server.is_ipv4() {
                        continue;
                    }
                    let id = stun::transaction();
                    let bytes = Builder::new(stun::BINDING, Class::Request, &id).build(None);
                    send_to(&socket.socket, &bytes, server);
                    self.asked.insert(
                        id,
                        Asked {
                            socket: *ix,
                            server,
                            again: Instant::now() + STUN_AGAIN,
                            tries: 1,
                            bytes,
                        },
                    );
                }
            }
            Arrived::TurnServer {
                username,
                password,
                route,
                relay,
                url,
            } => {
                self.looking.remove(&url);
                // The address it was to be reached from may be gone since.
                if let Route::Udp { socket, .. } = &route
                    && !self.sockets.contains_key(socket)
                {
                    self.gather();
                    return Ok(());
                }
                let since = Instant::now();
                let relay_there = Relay {
                    turn: Turn::new(username, password, since),
                    route,
                    url,
                    since,
                };
                self.relays.insert(relay, relay_there);
            }
            Arrived::NoServer(url, why) => {
                self.looking.remove(&url);
                log::debug!("call: a server cannot be used: {why}");
            }
        }
        Ok(())
    }

    fn packet(&mut self, socket: usize, from: SocketAddr, data: &[u8]) -> Result<()> {
        let Some(to) = self.sockets.get(&socket).map(|s| s.address) else {
            return Ok(());
        };
        let relay = self.relays.iter().find_map(|(ix, r)| match &r.route {
            Route::Udp { socket: s, server } if *s == socket && *server == from => Some(*ix),
            _ => None,
        });
        if let Some(relay) = relay {
            let is_binding = Message::parse(data).is_some_and(|m| m.method == stun::BINDING);
            if !is_binding {
                return self.relayed(relay, data);
            }
        }
        if stun::is_stun(data)
            && let Some(message) = Message::parse(data)
            && let Some(asked) = self.asked.remove(&message.transaction)
        {
            let Some(base) = self.sockets.get(&asked.socket).map(|s| s.address) else {
                return Ok(());
            };
            let seen = message
                .address(stun::XOR_MAPPED_ADDRESS)
                .or_else(|| message.address(stun::MAPPED_ADDRESS));
            // Without a router in between it is the address there is.
            if let Some(seen) = seen.filter(|seen| *seen != base)
                && let Ok(candidate) = Candidate::server_reflexive(seen, base, "udp")
            {
                self.found(base, candidate);
            }
            return Ok(());
        }
        self.feed(from, to, data)
    }

    /// Hands str0m a packet, if it is one of the call's.
    fn feed(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> Result<()> {
        // Anyone may send anything to the port.
        let Ok(contents) = data.try_into() else {
            return Ok(());
        };
        let input = RtcInput::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source: from,
                destination: to,
                contents,
            },
        );
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input)?;
        }
        Ok(())
    }

    fn relayed(&mut self, ix: usize, data: &[u8]) -> Result<()> {
        let Some(relay) = self.relays.get_mut(&ix) else {
            return Ok(());
        };
        let local = match &relay.route {
            Route::Udp { socket, .. } => match self.sockets.get(socket) {
                Some(socket) => socket.address,
                None => return Ok(()),
            },
            Route::Stream { local, .. } => *local,
        };
        let relayed = relay.turn.relayed();
        match relay.turn.receive(data, Instant::now()) {
            Ok(Some(turn::Event::Ready { relayed, mapped })) => {
                if let Ok(candidate) = Candidate::relayed(relayed, local, "udp") {
                    self.found(local, candidate);
                }
                if matches!(self.relays[&ix].route, Route::Udp { .. })
                    && let Some(mapped) = mapped.filter(|m| *m != local)
                    && let Ok(candidate) = Candidate::server_reflexive(mapped, local, "udp")
                {
                    self.found(local, candidate);
                }
            }
            Ok(Some(turn::Event::Data { from, data })) => {
                if let Some(relayed) = relayed {
                    self.feed(from, relayed, &data)?;
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("call: {e:#}");
                self.drop_relay(ix);
            }
        }
        Ok(())
    }

    fn check_gathered(&mut self) {
        let relays_ready = self.relays.values().all(|r| r.turn.relayed().is_some());
        if !self.gathered
            && self.described
            && self.looking.is_empty()
            && self.asked.is_empty()
            && relays_ready
        {
            self.gathered = true;
            self.emit(Event::AllCandidates);
        }
    }

    fn deadlines(&self) -> impl Iterator<Item = Instant> {
        let connect = self
            .looking_since
            .filter(|_| !self.connected)
            .map(|at| at + CONNECT_WITHIN);
        let lost = self.lost_since.map(|at| at + RETURN_WITHIN);
        self.asked
            .values()
            .map(|a| a.again)
            .chain(self.relays.values().filter_map(|r| r.turn.deadline()))
            .chain(connect)
            .chain(lost)
            .chain(self.stuck_at)
    }

    fn on_time(&mut self) -> Result<()> {
        let now = Instant::now();
        let late = |since: Option<Instant>, within| since.is_some_and(|at| now >= at + within);
        if !self.connected && late(self.looking_since, CONNECT_WITHIN) {
            bail!("no way to reach the other side was found");
        }
        if late(self.lost_since, RETURN_WITHIN) {
            bail!("the connection was lost");
        }
        if self.stuck_at.is_some_and(|at| at <= now) {
            self.tell_lost();
            // Without an address there is nothing to start over with.
            self.stuck_at = Some(match self.sockets.is_empty() {
                true => now + LOOK_AROUND,
                false => now + STUCK_AGAIN,
            });
            if !self.sockets.is_empty() {
                self.emit(Event::Stuck);
            }
        }
        self.asked.retain(|_, asked| {
            if asked.again > now {
                return true;
            }
            asked.tries += 1;
            asked.again = now + STUN_AGAIN;
            if asked.tries > STUN_TRIES {
                return false;
            }
            if let Some(socket) = self.sockets.get(&asked.socket) {
                send_to(&socket.socket, &asked.bytes, asked.server);
            }
            true
        });
        let mut over = Vec::new();
        for (ix, relay) in &mut self.relays {
            if let Err(e) = relay.turn.on_time(now) {
                log::warn!("call: {e:#}");
                over.push(*ix);
            }
        }
        for ix in over {
            self.drop_relay(ix);
        }
        self.rtc.handle_input(RtcInput::Timeout(now))?;
        Ok(())
    }

    /// Tells the other side and the servers goodbye.
    fn close(&mut self) {
        if self.rtc.close().is_ok() {
            // What it says last; whether it arrives does not matter.
            let _ = self.drain();
        }
        for relay in self.relays.values_mut() {
            relay.turn.close();
        }
        self.flush_relays();
    }
}

/// The description with this side's own names for what it sends. str0m sends
/// what the other side offered a line for by the other side's name, and that
/// side may then take it for its own: Element plays nothing of it. No two
/// lines go by the same name, which browsers refuse.
fn named(sdp: &str, names: &HashMap<Mid, String>) -> String {
    let mut name = String::new();
    let mut taken = HashSet::new();
    let mut streams: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    let mut semantic = None;
    for line in sdp.lines() {
        if let Some(media) = line.strip_prefix("m=") {
            let source = if media.starts_with("video") {
                Source::Camera
            } else {
                Source::Microphone
            };
            let own = NewTrack::own(source);
            name = format!("{} {}", own.stream, own.track);
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            if let Some(offered) = names.get(&Mid::from(mid)) {
                name.clone_from(offered);
            }
            if !taken.insert(name.clone()) {
                name = format!("{name}-{mid}");
            }
        }
        if line.starts_with("a=msid-semantic:") {
            semantic = Some(lines.len());
        }
        let id = line
            .strip_prefix("a=ssrc:")
            .and_then(|rest| rest.split_once(" msid:"));
        lines.push(if line.starts_with("a=msid:") {
            let stream = name.split(' ').next().unwrap_or_default();
            if !streams.iter().any(|s| s == stream) {
                streams.push(stream.to_owned());
            }
            format!("a=msid:{name}")
        } else if let Some((id, _)) = id {
            format!("a=ssrc:{id} msid:{name}")
        } else {
            line.to_owned()
        });
    }
    if let Some(at) = semantic {
        lines[at] = format!("a=msid-semantic: WMS {}", streams.join(" "));
    }
    lines.push(String::new());
    lines.join("\r\n")
}

/// Sends a packet, or loses it as the network might: waiting would only make
/// it late.
fn send_to(socket: &UdpSocket, data: &[u8], to: SocketAddr) {
    match socket.try_send_to(data, to) {
        Ok(_) => {}
        // Not known to be ready yet, which only waiting on it would tell.
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
        Err(e) => log::trace!("call: a packet did not go: {e}"),
    }
}

async fn read(socket: Arc<UdpSocket>, ix: usize, arrive: mpsc::UnboundedSender<Arrived>) {
    let mut buffer = [0; DATAGRAM];
    loop {
        match socket.recv_from(&mut buffer).await {
            Ok((length, from)) => {
                let packet = Arrived::Packet {
                    socket: ix,
                    from,
                    data: buffer[..length].to_vec(),
                };
                if arrive.send(packet).is_err() {
                    break;
                }
            }
            // Windows reports that an earlier packet reached nobody here.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            Err(e) => {
                log::debug!("call: a socket broke: {e}");
                break;
            }
        }
    }
}

/// A server's address as `stun:`, `turn:` and `turns:` give it (RFC 7064,
/// RFC 7065).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ServerUrl {
    relays: bool,
    tls: bool,
    tcp: bool,
    host: String,
    port: u16,
}

impl ServerUrl {
    fn parse(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once(':')?;
        let (relays, tls) = match scheme.to_ascii_lowercase().as_str() {
            "stun" => (false, false),
            "turn" => (true, false),
            "turns" => (true, true),
            _ => return None,
        };
        let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
        let tcp = match query.strip_prefix("transport=") {
            Some("tcp") => true,
            Some("udp") | None => tls,
            Some(_) => return None,
        };
        let default = if tls { 5349 } else { 3478 };
        let (host, port) = match address.strip_prefix('[') {
            Some(rest) => {
                let (host, port) = rest.split_once(']')?;
                (host, port.strip_prefix(':'))
            }
            None => match address.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (address, None),
            },
        };
        let port = port.map_or(Some(default), |p| p.parse().ok())?;
        (!host.is_empty()).then(|| Self {
            relays,
            tls,
            tcp,
            host: host.to_owned(),
            port,
        })
    }
}

/// Looks up the server of the URL `at` and, where it takes one, opens a stream
/// to it.
async fn find(
    url: ServerUrl,
    server: IceServer,
    local: &[(usize, SocketAddr)],
    (at, relay): (usize, usize),
    arrive: &mpsc::UnboundedSender<Arrived>,
) -> Result<Arrived> {
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((url.host.as_str(), url.port))
        .await
        .context("its name is not known")?
        .collect();
    let (username, password) = (server.username, server.credential);
    if !url.tcp {
        // From a socket that speaks the same kind of address.
        let (socket, server) = addresses
            .iter()
            .find_map(|to| {
                let same = |(_, l): &&(usize, SocketAddr)| l.is_ipv4() == to.is_ipv4();
                Some((local.iter().find(same)?.0, *to))
            })
            .context("this device does not reach its address")?;
        return Ok(if url.relays {
            Arrived::TurnServer {
                username,
                password,
                route: Route::Udp { socket, server },
                relay,
                url: at,
            }
        } else {
            Arrived::StunServer(at, server)
        });
    }
    if !url.relays {
        bail!("STUN over TCP says nothing of use");
    }
    let stream = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::TcpStream::connect(&addresses[..]),
    )
    .await
    .context("it does not answer")??;
    stream.set_nodelay(true)?;
    let local = stream.local_addr()?;
    let (messages, outgoing) = mpsc::unbounded_channel();
    if url.tls {
        let stream = tls::connect(&url.host, stream).await?;
        tokio::spawn(carry(stream, outgoing, relay, arrive.clone()));
    } else {
        tokio::spawn(carry(stream, outgoing, relay, arrive.clone()));
    }
    Ok(Arrived::TurnServer {
        username,
        password,
        route: Route::Stream { local, messages },
        relay,
        url: at,
    })
}

/// Carries messages to and from a TURN server over a stream.
async fn carry(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>,
    relay: usize,
    arrive: mpsc::UnboundedSender<Arrived>,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut splitter = Splitter::default();
    let mut buffer = [0; 8192];
    let why = loop {
        tokio::select! {
            message = outgoing.recv() => match message {
                Some(message) => {
                    if let Err(e) = writer.write_all(&turn::pad(message)).await {
                        break e.to_string();
                    }
                    if outgoing.is_empty() && let Err(e) = writer.flush().await {
                        break e.to_string();
                    }
                }
                None => {
                    let _ = writer.shutdown().await;
                    return;
                }
            },
            read = reader.read(&mut buffer) => match read {
                Ok(0) => break "the server closed it".into(),
                Ok(length) => {
                    splitter.push(&buffer[..length]);
                    while let Some(data) = splitter.next_message() {
                        if arrive.send(Arrived::Relayed { relay, data }).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => break e.to_string(),
            },
        }
    };
    let _ = arrive.send(Arrived::RelayLost { relay, why });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses_read_as_the_rfcs_write_them() {
        let read = |url| ServerUrl::parse(url).map(|u| (u.relays, u.tls, u.tcp, u.host, u.port));
        let expect =
            |relays, tls, tcp, host: &str, port| Some((relays, tls, tcp, host.to_owned(), port));
        assert_eq!(
            read("stun:stun.example.org"),
            expect(false, false, false, "stun.example.org", 3478)
        );
        assert_eq!(
            read("turn:turn.example.org:3479?transport=udp"),
            expect(true, false, false, "turn.example.org", 3479)
        );
        assert_eq!(
            read("turns:turn.example.org?transport=tcp"),
            expect(true, true, true, "turn.example.org", 5349)
        );
        assert_eq!(
            read("turn:[2001:db8::1]:80?transport=tcp"),
            expect(true, false, true, "2001:db8::1", 80)
        );
        for wrong in [
            "https://example.org",
            "turn:",
            "turn:a:b",
            "stun:a?transport=x",
        ] {
            assert_eq!(read(wrong), None, "{wrong}");
        }
    }

    fn track(kind: Kind) -> NewTrack {
        NewTrack {
            kind,
            both_ways: true,
            stream: "stream".into(),
            track: format!("{kind:?}"),
            layered: false,
        }
    }

    #[test]
    fn what_this_side_sends_goes_by_its_own_name() {
        let sdp = "v=0\r\na=msid-semantic: WMS theirs mine\r\n\
            m=audio 9 X 1\r\na=mid:0\r\na=msid:theirs t\r\na=ssrc:5 msid:theirs t\r\n\
            m=video 9 X 2\r\na=mid:1\r\na=msid:mine v\r\na=ssrc:6 cname:c\r\n";
        let names = HashMap::from([(Mid::from("1"), "mine v".to_owned())]);
        assert_eq!(
            named(sdp, &names),
            "v=0\r\na=msid-semantic: WMS caelum mine\r\n\
            m=audio 9 X 1\r\na=mid:0\r\na=msid:caelum caelum-sound\r\n\
            a=ssrc:5 msid:caelum caelum-sound\r\n\
            m=video 9 X 2\r\na=mid:1\r\na=msid:mine v\r\na=ssrc:6 cname:c\r\n"
        );
    }

    #[test]
    fn no_two_lines_go_by_the_same_name() {
        let sdp = "m=video 9 X 1\r\na=mid:0\r\na=msid:theirs v\r\n\
            m=video 9 X 1\r\na=mid:1\r\na=msid:screen v\r\na=ssrc:5 msid:screen v\r\n";
        assert_eq!(
            named(sdp, &HashMap::new()),
            "m=video 9 X 1\r\na=mid:0\r\na=msid:caelum caelum-pictures\r\n\
            m=video 9 X 1\r\na=mid:1\r\na=msid:caelum caelum-pictures-1\r\n\
            a=ssrc:5 msid:caelum caelum-pictures-1\r\n"
        );
    }

    /// Two connections of this device find each other, and frames of both
    /// kinds go both ways whole.
    #[tokio::test]
    async fn two_sides_connect_and_carry_frames() {
        let config = Config {
            network: Network::loopback(),
            ..Config::default()
        };
        let (caller, mut from_caller) = Peer::start(config.clone());
        let (callee, mut from_callee) = Peer::start(config);
        caller.send(Input::Offer(vec![track(Kind::Audio), track(Kind::Video)]));

        let mut tracks: [HashMap<Kind, Mid>; 2] = Default::default();
        let mut got: [HashMap<Kind, Vec<u8>>; 2] = Default::default();
        let mut connected = [false; 2];
        // A picture larger than a packet.
        let mut picture = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a, 64, 0, 64, 0];
        picture.extend((0..5000u32).map(|i| i as u8));
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        let mut time = 0;
        let test = async {
            while got.iter().any(|g| g.len() < 2) {
                let (from, event) = tokio::select! {
                    Some(event) = from_caller.recv() => (0, event),
                    Some(event) = from_callee.recv() => (1, event),
                    _ = tick.tick() => {
                        time += 1;
                        for (side, peer) in [&caller, &callee].into_iter().enumerate() {
                            if !connected[side] { continue }
                            for (kind, id) in &tracks[side] {
                                let (time, data) = match kind {
                                    Kind::Audio => (time * 960, vec![0xf8, 0xff, 0xfe, side as u8]),
                                    Kind::Video => (time * 1800, picture.clone()),
                                };
                                peer.send(Input::Write { track: *id, layer: None, time, loudness: None, data });
                            }
                        }
                        continue;
                    }
                };
                let other = [&callee, &caller][from];
                match event {
                    Event::Description { kind, sdp } => other.send(Input::Remote { kind, sdp }),
                    Event::Candidate(c) => other.send(Input::Candidate(c.candidate)),
                    Event::Track {
                        id, kind, sends, ..
                    } => {
                        assert!(sends);
                        tracks[from].insert(kind, id);
                    }
                    Event::Connected => connected[from] = true,
                    Event::Frame(frame) => {
                        got[from].insert(frame.kind, frame.data.to_vec());
                    }
                    Event::Ended(why) => panic!("side {from} ended: {why:?}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), test)
            .await
            .expect("frames within 20 seconds");
        assert_eq!(got[0][&Kind::Audio], [0xf8, 0xff, 0xfe, 1]);
        assert_eq!(got[1][&Kind::Audio], [0xf8, 0xff, 0xfe, 0]);
        assert_eq!(got[0][&Kind::Video], picture);
        assert_eq!(got[1][&Kind::Video], picture);

        caller.send(Input::Close);
        let ended = async {
            loop {
                if let Some(Event::Ended(why)) = from_caller.recv().await {
                    return why;
                }
            }
        };
        let why = tokio::time::timeout(Duration::from_secs(2), ended).await;
        assert_eq!(why, Ok(None));
    }
}
