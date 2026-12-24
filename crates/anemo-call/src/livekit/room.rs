//! What this device and a LiveKit server tell each other, without the
//! connections it goes through: a socket for these messages, one connection
//! for what this device sends, and one for what the others send.

use std::collections::{BTreeMap, HashMap};

use prost::Message as _;
use serde_json::{Value, json};
use web_time::{Duration, Instant};

use super::proto::{self, Request, Response};
use crate::{IceCandidate, IceServer, Kind, Layer, SdpKind, Source};

/// Which of the two connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// This device sends in it, and offers.
    Publisher,
    /// The others' sound and pictures come in it, and the server offers.
    Subscriber,
}

/// What is to be done for the room, in order.
#[derive(Debug, PartialEq)]
pub enum Do {
    /// Tell the server.
    Say(Vec<u8>),
    /// The server let this device in: both connections can start.
    Open(Vec<IceServer>),
    /// Have the publisher offer another track, of this name.
    Offer {
        source: Source,
        name: String,
    },
    /// Someone looks at these sizes of the camera's pictures only.
    Wanted(Vec<Layer>),
    Describe {
        side: Side,
        kind: SdpKind,
        sdp: String,
    },
    Candidate {
        side: Side,
        candidate: IceCandidate,
    },
    /// Who is there, or what they send, changed.
    Changed,
    /// Lets this device in from now on.
    Token(String),
    /// It is over, and may be tried again.
    Lost(String),
    /// It is over, with why unless that is as it should be.
    Over(Option<String>),
}

/// A track of someone else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub identity: String,
    pub sid: String,
    pub kind: Kind,
    /// It shows their screen instead of them.
    pub screen: bool,
    pub muted: bool,
    pub encrypted: bool,
}

/// A track of this device.
struct Own {
    source: Source,
    name: String,
    /// The server's name, once it knows the track.
    sid: Option<String>,
    muted: bool,
    /// What the server was told.
    said_muted: bool,
}

pub struct Room {
    encrypted: bool,
    todo: Vec<Do>,
    joined: bool,
    /// The user's own id for this stay in the room.
    me: String,
    /// Others by their id for this stay in the room.
    others: BTreeMap<String, proto::Participant>,
    own: Vec<Own>,
    /// Tracks the server knows but the publisher did not offer yet.
    to_offer: Vec<(Source, String)>,
    offering: bool,
    offers: u32,
    /// The id of the server's offer, for its answer.
    answering: u32,
    /// Which track is in which line of the server's offer.
    lines: HashMap<String, String>,
    /// Ends the frames that the server puts in by itself.
    pub injected: Vec<u8>,
    ping_every: Duration,
    ping_within: Duration,
    next_ping: Option<Instant>,
    heard: Instant,
    /// The size the server was asked for each picture in.
    sizes: HashMap<String, u32>,
}

impl Room {
    pub fn new(encrypted: bool, now: Instant) -> Self {
        Self {
            encrypted,
            todo: Vec::new(),
            joined: false,
            me: String::new(),
            others: BTreeMap::new(),
            own: Vec::new(),
            to_offer: Vec::new(),
            offering: false,
            offers: 0,
            answering: 0,
            lines: HashMap::new(),
            injected: Vec::new(),
            ping_every: Duration::from_secs(5),
            ping_within: Duration::from_secs(20),
            next_ping: None,
            heard: now,
            sizes: HashMap::new(),
        }
    }

    pub fn take(&mut self) -> Vec<Do> {
        std::mem::take(&mut self.todo)
    }

    fn say(&mut self, message: Request) {
        let message = proto::SignalRequest {
            message: Some(message),
        };
        self.todo.push(Do::Say(message.encode_to_vec()));
    }

    /// Sends sound or pictures from now on, if it does not yet.
    pub fn publish(&mut self, source: Source, muted: bool) {
        if self.own.iter().any(|own| own.source == source) {
            self.set_muted(source, muted);
            return;
        }
        self.own.push(Own {
            source,
            name: track_name(source).to_owned(),
            sid: None,
            muted,
            said_muted: muted,
        });
        if self.joined {
            self.add(self.own.len() - 1);
        }
    }

    fn add(&mut self, at: usize) {
        let own = &mut self.own[at];
        own.said_muted = own.muted;
        let video = own.source.kind() == Kind::Video;
        let layers = sizes(own.source);
        let (width, height) = layers.last().map_or((0, 0), |l| (l.width, l.height));
        let track = proto::AddTrack {
            cid: own.name.clone(),
            name: own.name.clone(),
            kind: if video { proto::VIDEO } else { proto::AUDIO },
            width,
            height,
            muted: own.muted,
            source: match own.source {
                Source::Microphone => proto::MICROPHONE,
                Source::Camera => proto::CAMERA,
                Source::Screen => proto::SCREEN,
            },
            layers,
            // Each packet stands for itself, which it has to when encrypted.
            disable_red: true,
            encryption: if self.encrypted { proto::GCM } else { 0 },
        };
        self.say(Request::AddTrack(track));
    }

    pub fn set_muted(&mut self, source: Source, muted: bool) {
        if let Some(own) = self.own.iter_mut().find(|own| own.source == source) {
            own.muted = muted;
        }
        self.tell_muted();
    }

    fn tell_muted(&mut self) {
        let mut changed = Vec::new();
        for own in &mut self.own {
            if let Some(sid) = &own.sid
                && own.said_muted != own.muted
            {
                own.said_muted = own.muted;
                changed.push(proto::MuteTrack {
                    sid: sid.clone(),
                    muted: own.muted,
                });
            }
        }
        for mute in changed {
            self.say(Request::Mute(mute));
        }
    }

    /// Everyone else in the room.
    pub fn others(&self) -> impl Iterator<Item = &str> {
        self.others.values().map(|p| p.identity.as_str())
    }

    /// What the others send.
    pub fn tracks(&self) -> impl Iterator<Item = Track> {
        self.others.values().flat_map(|person| {
            person.tracks.iter().filter_map(|track| {
                Some(Track {
                    identity: person.identity.clone(),
                    sid: track.sid.clone(),
                    kind: match track.kind {
                        proto::AUDIO => Kind::Audio,
                        proto::VIDEO => Kind::Video,
                        _ => return None,
                    },
                    screen: track.source == proto::SCREEN,
                    muted: track.muted,
                    encrypted: track.encryption != 0,
                })
            })
        })
    }

    /// Which track is in which line of the server's offer.
    pub fn lines(&self) -> impl Iterator<Item = (String, Track)> {
        self.tracks().filter_map(|track| {
            let (line, _) = self.lines.iter().find(|(_, sid)| **sid == track.sid)?;
            Some((line.clone(), track))
        })
    }

    /// The publisher's offer, or the subscriber's answer.
    pub fn described(&mut self, side: Side, sdp: String) {
        match side {
            Side::Publisher => {
                self.offers += 1;
                self.say(Request::Offer(proto::SessionDescription {
                    kind: "offer".into(),
                    sdp,
                    id: self.offers,
                }));
            }
            Side::Subscriber => self.say(Request::Answer(proto::SessionDescription {
                kind: "answer".into(),
                sdp,
                id: self.answering,
            })),
        }
    }

    /// An address of this device.
    pub fn found(&mut self, side: Side, candidate: &IceCandidate) {
        let candidate = json!({
            "candidate": candidate.candidate,
            "sdpMid": candidate.mid,
            "sdpMLineIndex": candidate.line,
        });
        self.say(Request::Trickle(proto::Trickle {
            candidate: candidate.to_string(),
            target: match side {
                Side::Publisher => proto::PUBLISHER,
                Side::Subscriber => proto::SUBSCRIBER,
            },
            last: false,
        }));
    }

    pub fn leave(&mut self) {
        if self.joined {
            self.say(Request::Leave(proto::Leave {
                can_reconnect: false,
                reason: proto::CLIENT_INITIATED,
                action: proto::DISCONNECT,
            }));
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next_ping
    }

    pub fn on_time(&mut self, now: Instant, unix_ms: i64) {
        if self.next_ping.is_none_or(|at| now < at) {
            return;
        }
        if now.saturating_duration_since(self.heard) > self.ping_within {
            self.next_ping = None;
            let why = "the media server does not answer".into();
            self.todo.push(Do::Lost(why));
            return;
        }
        self.next_ping = Some(now + self.ping_every);
        // Servers know one or both.
        self.say(Request::OldPing(unix_ms));
        self.say(Request::Ping(proto::Ping {
            timestamp: unix_ms,
            rtt: 0,
        }));
    }

    /// The server said something.
    pub fn hear(&mut self, message: &[u8], now: Instant) {
        self.heard = now;
        let message = match proto::SignalResponse::decode(message) {
            Ok(message) => message.message,
            Err(e) => {
                log::warn!("call: the media server makes no sense: {e}");
                return;
            }
        };
        match message {
            Some(Response::Join(join)) => self.join(join, now),
            Some(Response::Answer(answer)) => {
                self.offering = false;
                self.todo.push(Do::Describe {
                    side: Side::Publisher,
                    kind: SdpKind::Answer,
                    sdp: answer.sdp,
                });
                self.offer_next();
            }
            Some(Response::Offer(offer)) => {
                self.answering = offer.id;
                self.lines = lines(&offer.sdp);
                self.todo.push(Do::Describe {
                    side: Side::Subscriber,
                    kind: SdpKind::Offer,
                    sdp: offer.sdp,
                });
                self.todo.push(Do::Changed);
            }
            Some(Response::Trickle(trickle)) => {
                let side = match trickle.target {
                    proto::PUBLISHER => Side::Publisher,
                    _ => Side::Subscriber,
                };
                if let Some(candidate) = read_candidate(&trickle.candidate) {
                    self.todo.push(Do::Candidate { side, candidate });
                }
            }
            Some(Response::Update(update)) => {
                for person in update.participants {
                    if person.state == proto::GONE {
                        self.others.remove(&person.sid);
                    } else if self.joined && person.sid != self.me {
                        self.others.insert(person.sid.clone(), person);
                    }
                }
                self.ask_for_sizes();
                self.todo.push(Do::Changed);
            }
            Some(Response::TrackPublished(published)) => {
                let sid = published.track.map(|track| track.sid);
                if let Some(own) = self.own.iter_mut().find(|own| own.name == published.cid)
                    && own.sid.is_none()
                {
                    own.sid = sid;
                    self.to_offer.push((own.source, own.name.clone()));
                    self.offer_next();
                    self.tell_muted();
                }
            }
            Some(Response::Wanted(wanted)) => {
                let camera = |own: &Own| {
                    own.source == Source::Camera && own.sid.as_ref() == Some(&wanted.sid)
                };
                if self.own.iter().any(camera) {
                    self.todo.push(Do::Wanted(looked_at(&wanted)));
                }
            }
            Some(Response::Leave(leave)) => self.told_to_leave(&leave),
            Some(Response::RefreshToken(token)) => self.todo.push(Do::Token(token)),
            Some(Response::Refused(refused)) if refused.reason != 0 => {
                log::warn!("call: the media server refuses: {}", refused.message);
            }
            // Only the microphone's own button turns it on again.
            Some(Response::Mute(_))
            | Some(Response::TrackUnpublished(_))
            | Some(Response::Refused(_))
            | Some(Response::OldPong(_))
            | Some(Response::Pong(_))
            | None => {}
        }
    }

    fn join(&mut self, join: proto::Join, now: Instant) {
        self.joined = true;
        self.injected = join.sif_trailer;
        self.me = join.participant.map(|p| p.sid).unwrap_or_default();
        self.others = join
            .others
            .into_iter()
            .filter(|p| p.sid != self.me && p.state != proto::GONE)
            .map(|p| (p.sid.clone(), p))
            .collect();
        if join.ping_interval > 0 {
            self.ping_every = Duration::from_secs(join.ping_interval as u64);
        }
        if join.ping_timeout > 0 {
            self.ping_within = Duration::from_secs(join.ping_timeout as u64) + self.ping_every;
        }
        self.next_ping = Some(now + self.ping_every);
        self.todo.push(Do::Open(
            join.ice_servers
                .into_iter()
                .map(|server| IceServer {
                    urls: server.urls,
                    username: server.username,
                    credential: server.credential,
                })
                .collect(),
        ));
        for at in 0..self.own.len() {
            self.add(at);
        }
        self.ask_for_sizes();
        self.todo.push(Do::Changed);
    }

    fn offer_next(&mut self) {
        if !self.offering && !self.to_offer.is_empty() {
            self.offering = true;
            let (source, name) = self.to_offer.remove(0);
            self.todo.push(Do::Offer { source, name });
        }
    }

    fn told_to_leave(&mut self, leave: &proto::Leave) {
        self.next_ping = None;
        let done = match leave.reason {
            proto::CLIENT_INITIATED | proto::ROOM_DELETED | proto::ROOM_CLOSED => Do::Over(None),
            proto::DUPLICATE_IDENTITY => {
                Do::Over(Some("This device is in the call a second time.".into()))
            }
            _ if leave.action != proto::DISCONNECT || leave.can_reconnect => {
                Do::Lost("the media server asks to connect again".into())
            }
            _ => Do::Over(Some("The media server ended the call.".into())),
        };
        self.todo.push(done);
    }

    /// Many pictures at once are small ones, which the server picks where
    /// the sender offers several sizes.
    fn ask_for_sizes(&mut self) {
        let tracks: Vec<Track> = self
            .tracks()
            .filter(|track| track.kind == Kind::Video)
            .collect();
        let on = tracks.iter().filter(|track| !track.muted).count();
        let height = match on {
            0..=1 => 720,
            2..=4 => 360,
            _ => 180,
        };
        self.sizes
            .retain(|sid, _| tracks.iter().any(|track| track.sid == *sid));
        for track in tracks {
            // Text has to stay readable.
            let height = if track.screen { 1080 } else { height };
            if self.sizes.insert(track.sid.clone(), height) != Some(height) {
                self.say(Request::TrackSettings(proto::TrackSettings {
                    sids: vec![track.sid],
                    width: height * 16 / 9,
                    height,
                }));
            }
        }
    }
}

/// What the server and the publisher call a track of this device.
pub fn track_name(source: Source) -> &'static str {
    match source {
        Source::Microphone => "anemo-sound",
        Source::Camera => "anemo-pictures",
        Source::Screen => "anemo-screen",
    }
}

/// The sizes that pictures go out in at once, the smallest first. A screen
/// goes out in one, as few would have use for a smaller one.
fn sizes(source: Source) -> Vec<proto::VideoLayer> {
    let camera = |quality, layer: Layer| proto::VideoLayer {
        quality,
        width: 1280 / layer.smaller(),
        height: 720 / layer.smaller(),
        bitrate: layer.bitrate(),
        rid: layer.id().to_owned(),
    };
    match source {
        Source::Microphone => Vec::new(),
        Source::Camera => vec![
            camera(proto::LOW, Layer::Low),
            camera(proto::MEDIUM, Layer::Middle),
            camera(proto::HIGH, Layer::High),
        ],
        Source::Screen => vec![proto::VideoLayer {
            quality: proto::HIGH,
            width: 1920,
            height: 1080,
            bitrate: 2_500_000,
            rid: String::new(),
        }],
    }
}

/// Which layers anyone looks at.
fn looked_at(wanted: &proto::SubscribedQualities) -> Vec<Layer> {
    let codecs = wanted.codecs.iter().flat_map(|codec| &codec.qualities);
    let qualities: Vec<_> = match wanted.codecs.is_empty() {
        true => wanted.qualities.iter().collect(),
        false => codecs.collect(),
    };
    let on = |layer: &Layer| {
        let quality = match layer {
            Layer::Low => proto::LOW,
            Layer::Middle => proto::MEDIUM,
            Layer::High => proto::HIGH,
        };
        qualities.iter().any(|q| q.quality == quality && q.enabled)
    };
    Layer::ALL.into_iter().filter(on).collect()
}

/// Which track the lines of an offer carry, by the lines' names. A line
/// names its track in `a=msid`, after the stream or within it.
fn lines(sdp: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for section in sdp.split("\nm=").skip(1) {
        let value = |name: &str| {
            section
                .lines()
                .find_map(|line| line.trim_end().strip_prefix(name))
        };
        let (Some(mid), Some(msid)) = (value("a=mid:"), value("a=msid:")) else {
            continue;
        };
        let track = msid.split([' ', '|']).rfind(|part| part.starts_with("TR_"));
        if let Some(track) = track
            && value("a=inactive").is_none()
        {
            found.insert(mid.to_owned(), track.to_owned());
        }
    }
    found
}

fn read_candidate(json: &str) -> Option<IceCandidate> {
    let init: Value = serde_json::from_str(json).ok()?;
    let candidate = init["candidate"].as_str().filter(|c| !c.is_empty())?;
    Some(IceCandidate {
        candidate: candidate.to_owned(),
        mid: init["sdpMid"].as_str().map(ToOwned::to_owned),
        line: init["sdpMLineIndex"].as_u64().map(|line| line as u32),
    })
}

/// Where the server takes the messages: `url` is what the JWT service or
/// the homeserver named.
pub fn address(url: &str) -> Option<url::Url> {
    let mut address = url::Url::parse(url).ok()?;
    let scheme = match address.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        _ => return None,
    };
    // Between these schemes it is always allowed.
    address.set_scheme(scheme).ok()?;
    address.path_segments_mut().ok()?.pop_if_empty().push("rtc");
    address
        .query_pairs_mut()
        .append_pair("auto_subscribe", "1")
        .append_pair("protocol", "15")
        // It asks for a known one, and that is what Anemo behaves like.
        .append_pair("sdk", "rust")
        .append_pair("version", "0.7");
    Some(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hear(room: &mut Room, message: Response) -> Vec<Do> {
        let message = proto::SignalResponse {
            message: Some(message),
        };
        room.hear(&message.encode_to_vec(), Instant::now());
        room.take()
    }

    fn said(todo: &[Do]) -> Vec<Request> {
        todo.iter()
            .filter_map(|one| match one {
                Do::Say(message) => proto::SignalRequest::decode(&message[..]).unwrap().message,
                _ => None,
            })
            .collect()
    }

    fn person(sid: &str, tracks: Vec<proto::Track>) -> proto::Participant {
        proto::Participant {
            sid: sid.into(),
            identity: format!("@{sid}:example.org:DEV"),
            state: 2,
            tracks,
        }
    }

    fn track(sid: &str, kind: i32, source: i32) -> proto::Track {
        proto::Track {
            sid: sid.into(),
            kind,
            muted: false,
            source,
            encryption: proto::GCM,
        }
    }

    #[test]
    fn it_joins_publishes_one_after_the_other_and_mutes() {
        let mut room = Room::new(true, Instant::now());
        room.publish(Source::Microphone, false);
        room.publish(Source::Camera, true);
        assert_eq!(room.take(), []);

        let todo = hear(
            &mut room,
            Response::Join(proto::Join {
                participant: Some(person("me", Vec::new())),
                others: vec![person("ann", Vec::new())],
                ice_servers: vec![proto::IceServer {
                    urls: vec!["stun:example.org".into()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        assert!(matches!(&todo[0], Do::Open(servers) if servers.len() == 1));
        let asked = said(&todo);
        let [Request::AddTrack(sound), Request::AddTrack(pictures)] = &asked[..] else {
            panic!("{asked:?}");
        };
        assert_eq!((sound.kind, sound.muted), (proto::AUDIO, false));
        assert!(sound.disable_red);
        assert_eq!(sound.encryption, proto::GCM);
        assert_eq!((pictures.kind, pictures.muted), (proto::VIDEO, true));
        assert_eq!(room.others().collect::<Vec<_>>(), ["@ann:example.org:DEV"]);

        let published = |cid: &str, sid: &str| {
            Response::TrackPublished(proto::TrackPublished {
                cid: cid.into(),
                track: Some(track(sid, 0, 0)),
            })
        };
        let first = hear(&mut room, published("anemo-sound", "TR_1"));
        let offered = |source, name: &str| Do::Offer {
            source,
            name: name.into(),
        };
        assert_eq!(first, [offered(Source::Microphone, "anemo-sound")]);
        // The second waits for the first one's answer.
        assert_eq!(hear(&mut room, published("anemo-pictures", "TR_2")), []);
        room.described(Side::Publisher, "sdp".into());
        assert!(matches!(&said(&room.take())[..], [Request::Offer(o)] if o.id == 1));
        let answer = proto::SessionDescription {
            kind: "answer".into(),
            sdp: "theirs".into(),
            id: 1,
        };
        let todo = hear(&mut room, Response::Answer(answer));
        assert!(matches!(
            &todo[0],
            Do::Describe {
                side: Side::Publisher,
                ..
            }
        ));
        assert_eq!(todo[1], offered(Source::Camera, "anemo-pictures"));

        room.set_muted(Source::Camera, false);
        room.set_muted(Source::Camera, false);
        let told = said(&room.take());
        assert!(matches!(&told[..], [Request::Mute(m)] if m.sid == "TR_2" && !m.muted));
        assert_eq!(
            pictures
                .layers
                .iter()
                .map(|l| (l.quality, l.height))
                .collect::<Vec<_>>(),
            [(proto::LOW, 180), (proto::MEDIUM, 360), (proto::HIGH, 720)]
        );

        // Nobody looks at the largest.
        let quality = |quality, enabled| proto::SubscribedQuality { quality, enabled };
        let qualities = vec![quality(0, true), quality(1, true), quality(2, false)];
        let wanted = |sid: &str| {
            Response::Wanted(proto::SubscribedQualities {
                sid: sid.into(),
                qualities: Vec::new(),
                codecs: vec![proto::SubscribedCodec {
                    codec: "video/vp8".into(),
                    qualities: qualities.clone(),
                }],
            })
        };
        assert_eq!(
            hear(&mut room, wanted("TR_2")),
            [Do::Wanted(vec![Layer::Low, Layer::Middle])]
        );
        assert_eq!(hear(&mut room, wanted("TR_1")), []);

        // A screen comes besides the camera, in one size.
        room.publish(Source::Screen, false);
        let asked = said(&room.take());
        assert!(matches!(
            &asked[..],
            [Request::AddTrack(t)] if t.source == proto::SCREEN && t.layers.len() == 1
        ));
    }

    #[test]
    fn it_knows_whose_track_a_line_carries() {
        let mut room = Room::new(true, Instant::now());
        hear(
            &mut room,
            Response::Join(proto::Join {
                participant: Some(person("me", Vec::new())),
                ..Default::default()
            }),
        );
        let tracks = vec![
            track("TR_a", proto::AUDIO, proto::MICROPHONE),
            track("TR_s", proto::VIDEO, proto::SCREEN),
        ];
        let update = proto::ParticipantUpdate {
            // The server tells the user of themselves too.
            participants: vec![person("PA_1", tracks), person("me", Vec::new())],
        };
        let todo = hear(&mut room, Response::Update(update));
        assert!(
            matches!(&said(&todo)[..], [Request::TrackSettings(s)] if s.sids == ["TR_s"] && s.height == 1080)
        );
        let sdp = "v=0\r\nm=application 9 X\r\na=mid:0\r\nm=audio 9 X\r\na=mid:1\r\n\
                   a=msid:PA_1|TR_a TR_a\r\na=sendonly\r\nm=video 9 X\r\na=mid:2\r\n\
                   a=msid:PA_1|camera TR_s\r\nm=audio 9 X\r\na=mid:3\r\n\
                   a=msid:PA_2 TR_x\r\na=inactive\r\n";
        let offer = proto::SessionDescription {
            kind: "offer".into(),
            sdp: sdp.into(),
            id: 7,
        };
        assert_eq!(room.others().count(), 1);
        hear(&mut room, Response::Offer(offer));
        let mut lines: HashMap<String, Track> = room.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines["1"].kind, Kind::Audio);
        let screen = lines.remove("2").unwrap();
        assert!(screen.screen && screen.encrypted);
        assert_eq!(screen.identity, "@PA_1:example.org:DEV");
        room.described(Side::Subscriber, "answer".into());
        assert!(matches!(&said(&room.take())[..], [Request::Answer(a)] if a.id == 7));

        let mut gone = person("PA_1", Vec::new());
        gone.state = proto::GONE;
        let update = proto::ParticipantUpdate {
            participants: vec![gone],
        };
        hear(&mut room, Response::Update(update));
        assert_eq!(room.lines().count(), 0);
    }

    #[test]
    fn a_silent_server_is_lost_and_a_leave_says_why() {
        let start = Instant::now();
        let mut room = Room::new(false, start);
        hear(
            &mut room,
            Response::Join(proto::Join {
                ping_interval: 5,
                ping_timeout: 15,
                ..Default::default()
            }),
        );
        let at = room.deadline().unwrap();
        room.on_time(at, 1);
        assert_eq!(said(&room.take()).len(), 2);
        room.on_time(at + Duration::from_secs(30), 2);
        assert!(matches!(&room.take()[..], [Do::Lost(_)]));

        let leave = |reason, action| {
            Response::Leave(proto::Leave {
                can_reconnect: false,
                reason,
                action,
            })
        };
        assert!(matches!(&hear(&mut room, leave(3, 2))[..], [Do::Lost(_)]));
        assert_eq!(hear(&mut room, leave(5, 0)), [Do::Over(None)]);
        assert!(matches!(
            &hear(&mut room, leave(2, 0))[..],
            [Do::Over(Some(_))]
        ));
    }

    #[test]
    fn the_address_keeps_what_the_url_has() {
        let read = |url| address(url).map(String::from);
        let query = "auto_subscribe=1&protocol=15&sdk=rust&version=0.7";
        assert_eq!(
            read("wss://rtc.example.org"),
            Some(format!("wss://rtc.example.org/rtc?{query}"))
        );
        assert_eq!(
            read("https://example.org/livekit/sfu/"),
            Some(format!("wss://example.org/livekit/sfu/rtc?{query}"))
        );
        assert_eq!(read("mailto:a@example.org"), None);
    }
}
