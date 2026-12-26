// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! One WebRTC connection of the browser's.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use js_sys::{Array, Reflect};
use tokio::sync::mpsc;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    MediaStream, MediaStreamTrack, RtcBundlePolicy, RtcConfiguration, RtcIceCandidateInit,
    RtcIceServer, RtcOfferOptions, RtcPeerConnection, RtcPeerConnectionIceEvent,
    RtcPeerConnectionState, RtcRtpReceiver, RtcRtpSender, RtcRtpTransceiver,
    RtcRtpTransceiverDirection, RtcRtpTransceiverInit, RtcSdpType, RtcSessionDescriptionInit,
    RtcSignalingState, RtcTrackEvent,
};
use web_time::{Duration, Instant};

use super::frames::{self, Frames};
use super::media::kind_of;
use super::{describe, error};
use crate::{IceCandidate, IceServer, Kind, Layer, SCREEN_STREAM, SdpKind, Source, screen_lines};

/// How long the two sides may look for a way to each other, and how long a
/// lost one may take to come back.
const CONNECT_WITHIN: Duration = Duration::from_secs(30);
const RETURN_WITHIN: Duration = Duration::from_secs(40);
/// How long a lost way may come back by itself before the two sides are to
/// start over looking for one, and how long that may take before they are to
/// do so again.
const STUCK_AFTER: Duration = Duration::from_secs(2);
const STUCK_AGAIN: Duration = Duration::from_secs(8);

/// What to do with a connection.
pub enum Input {
    /// Offers to send these, and to receive them if it is a call between
    /// two, unless that is a screen.
    Offer(&'static [Source]),
    /// Offers to start over looking for a way to each other (an ICE
    /// restart), with all else as it is.
    Restart,
    /// How the other side is to know the track that is offered next.
    Name(Source, String),
    Remote {
        kind: SdpKind,
        sdp: String,
    },
    Candidate(IceCandidate),
    /// Sends this from now on where the two sides agreed to send, or
    /// nothing.
    Send(Source, Option<MediaStreamTrack>),
    /// Someone looks at these sizes of the camera's pictures only.
    Wanted(Vec<Layer>),
}

/// What a connection tells.
pub enum Event {
    /// For the other side.
    Description {
        kind: SdpKind,
        sdp: String,
    },
    Candidate(IceCandidate),
    AllCandidates,
    /// Both sides agreed.
    Agreed {
        /// There is a line for pictures, and this side may send in it.
        pictures: bool,
        sends_pictures: bool,
        /// The same of the line for a screen beside them.
        screen: bool,
        sends_screen: bool,
    },
    /// Something is received in this line from now on.
    Arrives {
        line: String,
        kind: Kind,
        /// It is of a screen beside the camera, in a call between two.
        screen: bool,
        receiver: RtcRtpReceiver,
    },
    Connected,
    /// Nothing arrives; it may come back.
    Interrupted,
    /// It did not come back by itself. Said again for as long as that is so.
    Stuck,
    /// It is over, with why.
    Ended(String),
}

/// How to connect.
#[derive(Clone, Default)]
pub struct Config {
    pub servers: Vec<IceServer>,
    /// Sends in the lines the other side offers too: a call between two.
    pub both_ways: bool,
    /// Encrypts the frames. What comes in a line goes by the prefix and the
    /// line's name there.
    pub frames: Option<(Rc<Frames>, String)>,
}

/// A connection, which closes when this is dropped.
pub struct Peer(mpsc::UnboundedSender<Input>);

impl Peer {
    pub fn start(config: Config) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (input, todo) = mpsc::unbounded_channel();
        let (events, output) = mpsc::unbounded_channel();
        spawn_local(async move {
            if let Err(e) = run(config, todo, &events).await {
                let _ = events.send(Event::Ended(format!("{e:#}")));
            }
        });
        (Self(input), output)
    }

    pub fn send(&self, input: Input) {
        // The task says itself when it ends.
        let _ = self.0.send(input);
    }
}

/// What the browser's connection has to say.
enum Happened {
    Candidate(Option<IceCandidate>),
    State,
    Arrives(Kind, RtcTrackEvent),
}

struct Connection {
    browser: RtcPeerConnection,
    config: Config,
    events: mpsc::UnboundedSender<Event>,
    /// What says that this side's tracks belong together.
    stream: MediaStream,
    /// The same for a screen beside them.
    screen: MediaStream,
    /// The lines the other side has for its screen.
    their_screens: HashSet<String>,
    /// What this side sends in, once it does.
    lines: HashMap<Source, RtcRtpTransceiver>,
    wanted: HashMap<Source, MediaStreamTrack>,
    /// How the other side is to know the tracks this side offers.
    names: HashMap<Source, String>,
    /// The other side's addresses, until it is known what it wants.
    early: Vec<IceCandidate>,
    known: bool,
    /// Until when it has to connect, or to come back.
    until: Option<Instant>,
    /// When to say that it does not come back by itself.
    stuck_at: Option<Instant>,
    connected: bool,
    /// The browser calls them for as long as there is the connection.
    _on_candidate: Closure<dyn FnMut(RtcPeerConnectionIceEvent)>,
    _on_state: Closure<dyn FnMut()>,
    _on_track: Closure<dyn FnMut(RtcTrackEvent)>,
}

async fn run(
    config: Config,
    mut todo: mpsc::UnboundedReceiver<Input>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<()> {
    let (sender, mut happens) = mpsc::unbounded_channel();
    let mut connection = Connection::new(config, events.clone(), sender).map_err(error)?;
    loop {
        let until = [connection.until, connection.stuck_at];
        let until = until.into_iter().flatten().min();
        tokio::select! {
            input = todo.recv() => match input {
                Some(input) => connection.carry_out(input).await?,
                None => return Ok(()),
            },
            Some(happened) = happens.recv() => connection.happened(happened)?,
            () = async {
                match until {
                    Some(at) => {
                        let left = at.saturating_duration_since(Instant::now());
                        caelum_core::rt::time::sleep(left).await;
                    }
                    None => std::future::pending().await,
                }
            } => connection.on_time()?,
        }
    }
}

/// What the browser takes. One address it does not know would have it refuse
/// them all.
fn servers(servers: &[IceServer]) -> Array {
    let taken = Array::new();
    for server in servers {
        let urls = Array::new();
        for url in &server.urls {
            // Only TURN addresses say how to get there.
            let stun = url.starts_with("stun:") || url.starts_with("stuns:");
            let turn = url.starts_with("turn:") || url.starts_with("turns:");
            if stun {
                urls.push(&url.split('?').next().unwrap_or_default().into());
            } else if turn && !server.username.is_empty() {
                urls.push(&url.as_str().into());
            }
        }
        if urls.length() == 0 {
            continue;
        }
        let one = RtcIceServer::new();
        one.set_urls(&urls);
        if !server.username.is_empty() {
            one.set_username(&server.username);
            one.set_credential(&server.credential);
        }
        taken.push(&one);
    }
    taken
}

fn sends(transceiver: &RtcRtpTransceiver) -> bool {
    use RtcRtpTransceiverDirection as Direction;
    matches!(
        transceiver.current_direction(),
        Some(Direction::Sendrecv | Direction::Sendonly)
    )
}

impl Connection {
    fn new(
        config: Config,
        events: mpsc::UnboundedSender<Event>,
        happens: mpsc::UnboundedSender<Happened>,
    ) -> Result<Self, JsValue> {
        let configuration = RtcConfiguration::new();
        // Some, like Dino, take each line over a connection of its own.
        configuration.set_bundle_policy(match config.both_ways {
            true => RtcBundlePolicy::Balanced,
            false => RtcBundlePolicy::MaxBundle,
        });
        if config.frames.is_some() {
            frames::prepare(&configuration);
        }
        configuration.set_ice_servers(&servers(&config.servers));
        let browser = RtcPeerConnection::new_with_configuration(&configuration).or_else(|e| {
            log::warn!(
                "call: the browser takes none of the servers: {}",
                describe(&e)
            );
            configuration.set_ice_servers(&Array::new());
            RtcPeerConnection::new_with_configuration(&configuration)
        })?;
        let on_candidate = {
            let happens = happens.clone();
            Closure::<dyn FnMut(_)>::new(move |event: RtcPeerConnectionIceEvent| {
                let candidate = event.candidate().map(|candidate| IceCandidate {
                    candidate: candidate.candidate(),
                    mid: candidate.sdp_mid(),
                    line: candidate.sdp_m_line_index().map(u32::from),
                });
                // An empty one ends those for one line.
                if candidate.as_ref().is_none_or(|c| !c.candidate.is_empty()) {
                    let _ = happens.send(Happened::Candidate(candidate));
                }
            })
        };
        browser.set_onicecandidate(Some(on_candidate.as_ref().unchecked_ref()));
        let on_state = {
            let happens = happens.clone();
            Closure::<dyn FnMut()>::new(move || {
                let _ = happens.send(Happened::State);
            })
        };
        browser.set_onconnectionstatechange(Some(on_state.as_ref().unchecked_ref()));
        let on_track = {
            let frames = config.frames.clone();
            let mut locked = HashSet::new();
            Closure::<dyn FnMut(_)>::new(move |event: RtcTrackEvent| {
                let kind = kind_of(&event.track());
                // Before its first frame, which is now for some browsers.
                if let Some((frames, prefix)) = &frames
                    && let Some(line) = event.transceiver().mid()
                    && locked.insert(line.clone())
                {
                    let id = format!("{prefix}{line}");
                    if let Err(e) = frames.unlock(&event.receiver(), kind, &id) {
                        log::error!("call: cannot decrypt: {}", describe(&e));
                    }
                }
                let _ = happens.send(Happened::Arrives(kind, event));
            })
        };
        browser.set_ontrack(Some(on_track.as_ref().unchecked_ref()));
        Ok(Self {
            browser,
            config,
            events,
            stream: MediaStream::new()?,
            screen: MediaStream::new()?,
            their_screens: HashSet::new(),
            lines: HashMap::new(),
            wanted: HashMap::new(),
            names: HashMap::new(),
            early: Vec::new(),
            known: false,
            until: None,
            stuck_at: None,
            connected: false,
            _on_candidate: on_candidate,
            _on_state: on_state,
            _on_track: on_track,
        })
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    async fn carry_out(&mut self, input: Input) -> Result<()> {
        match input {
            Input::Offer(sources) => self.offer(sources).await.map_err(error),
            Input::Restart => self.restart().await.map_err(error),
            Input::Name(source, name) => {
                self.names.insert(source, name);
                Ok(())
            }
            Input::Remote { kind, sdp } => self.remote(kind, &sdp).await,
            Input::Candidate(candidate) => {
                if self.known {
                    self.add(candidate).await;
                } else {
                    self.early.push(candidate);
                }
                Ok(())
            }
            Input::Send(source, track) => {
                match track {
                    Some(track) => self.wanted.insert(source, track),
                    None => self.wanted.remove(&source),
                };
                self.supply(source).await;
                Ok(())
            }
            Input::Wanted(layers) => {
                if let Some(line) = self.lines.get(&Source::Camera)
                    && let Err(e) = send_only(&line.sender(), &layers).await
                {
                    log::debug!("call: sends every size: {}", describe(&e));
                }
                Ok(())
            }
        }
    }

    /// Sends what is to be sent of this, if there is where.
    async fn supply(&mut self, source: Source) {
        let Some(line) = self.lines.get(&source) else {
            return;
        };
        let replaced = line.sender().replace_track(self.wanted.get(&source));
        if let Err(e) = JsFuture::from(replaced).await {
            log::warn!("call: cannot send {source:?}: {}", describe(&e));
        }
    }

    async fn offer(&mut self, sources: &[Source]) -> Result<(), JsValue> {
        for source in sources {
            self.open(*source).await?;
        }
        let offer = JsFuture::from(self.browser.create_offer()).await?;
        self.describe(SdpKind::Offer, &offer).await
    }

    async fn restart(&mut self) -> Result<(), JsValue> {
        let options = RtcOfferOptions::new();
        options.set_ice_restart(true);
        let offer = self.browser.create_offer_with_rtc_offer_options(&options);
        let offer = JsFuture::from(offer).await?;
        self.describe(SdpKind::Offer, &offer).await
    }

    /// Has a line to send this in.
    async fn open(&mut self, source: Source) -> Result<(), JsValue> {
        use RtcRtpTransceiverDirection as Direction;
        let screen = source == Source::Screen;
        let direction = match self.config.both_ways && !screen {
            true => Direction::Sendrecv,
            false => Direction::Sendonly,
        };
        if let Some(line) = self.lines.get(&source) {
            line.set_direction(direction);
            return Ok(());
        }
        let init = RtcRtpTransceiverInit::new();
        init.set_direction(direction);
        let apart = self.config.both_ways && screen;
        let stream = if apart { &self.screen } else { &self.stream };
        init.set_streams(&Array::of1(stream));
        // A media server passes the size on that each viewer has use for.
        if !self.config.both_ways && source.kind() == Kind::Video {
            init.set_send_encodings(&encodings(source));
        }
        let kind = source.kind();
        let name = match kind {
            Kind::Audio => "audio",
            Kind::Video => "video",
        };
        let line = self.browser.add_transceiver_with_str_and_init(name, &init);
        if let Some((frames, _)) = &self.config.frames {
            frames.lock(&line.sender(), kind)?;
            // The one of which the encryption knows what a frame starts
            // with.
            if kind == Kind::Video
                && let Err(e) = only_vp8(&line)
            {
                log::warn!("call: cannot choose a codec: {}", describe(&e));
            }
        }
        self.lines.insert(source, line);
        self.supply(source).await;
        Ok(())
    }

    /// Makes this the browser's own side, and tells the other.
    async fn describe(&mut self, kind: SdpKind, description: &JsValue) -> Result<(), JsValue> {
        let sdp = Reflect::get(description, &"sdp".into())?
            .as_string()
            .unwrap_or_default();
        JsFuture::from(
            self.browser
                .set_local_description(description.unchecked_ref::<RtcSessionDescriptionInit>()),
        )
        .await?;
        let mut told = sdp;
        for (source, name) in &self.names {
            if let Some(line) = self.lines.get(source).and_then(|line| line.mid()) {
                told = renamed(&told, &line, name);
            }
        }
        if self.config.both_ways {
            told = told.replace(&self.screen.id(), SCREEN_STREAM);
        }
        self.emit(Event::Description { kind, sdp: told });
        Ok(())
    }

    async fn remote(&mut self, kind: SdpKind, sdp: &str) -> Result<()> {
        let description = RtcSessionDescriptionInit::new(match kind {
            SdpKind::Offer => RtcSdpType::Offer,
            SdpKind::Answer => RtcSdpType::Answer,
        });
        description.set_sdp(sdp);
        self.their_screens = screen_lines(sdp);
        // Both offered: this side's gives way, which the browser does.
        let gives_way = kind == SdpKind::Offer
            && self.browser.signaling_state() == RtcSignalingState::HaveLocalOffer;
        if let Err(e) = JsFuture::from(self.browser.set_remote_description(&description)).await {
            let what = match kind {
                SdpKind::Offer => "offer",
                SdpKind::Answer => "answer",
            };
            bail!("the other side's {what} makes no sense: {}", describe(&e));
        }
        if gives_way {
            self.lines.retain(|_, line| {
                let stays = line.mid().is_some();
                if !stays {
                    line.stop();
                }
                stays
            });
        }
        if kind == SdpKind::Offer {
            if self.config.both_ways {
                self.adopt().await;
            }
            let answer = JsFuture::from(self.browser.create_answer())
                .await
                .map_err(error)?;
            self.describe(SdpKind::Answer, &answer)
                .await
                .map_err(error)?;
        }
        // A new start is to have the time it needs.
        if self.stuck_at.is_some() {
            self.stuck_at = Some(Instant::now() + STUCK_AGAIN);
        }
        if !self.known {
            self.known = true;
            self.until = Some(Instant::now() + CONNECT_WITHIN);
        }
        for candidate in std::mem::take(&mut self.early) {
            self.add(candidate).await;
        }
        self.emit(Event::Agreed {
            pictures: self.lines.contains_key(&Source::Camera),
            sends_pictures: self.lines.get(&Source::Camera).is_some_and(sends),
            screen: self.lines.contains_key(&Source::Screen),
            sends_screen: self.lines.get(&Source::Screen).is_some_and(sends),
        });
        Ok(())
    }

    /// Sends in the lines the other side offered, the first of each kind.
    async fn adopt(&mut self) {
        for line in self.browser.get_transceivers().iter() {
            let line: RtcRtpTransceiver = line.unchecked_into();
            let source = match kind_of(&line.receiver().track()) {
                Kind::Audio => Source::Microphone,
                Kind::Video => Source::Camera,
            };
            let Some(name) = line.mid() else { continue };
            // Nothing goes back in the line of their screen.
            let screen = self.their_screens.contains(&name);
            let own = |own: &RtcRtpTransceiver| own.mid().as_ref() == Some(&name);
            let own = self.lines.values().any(own);
            if screen || own || line.stopped() || self.lines.contains_key(&source) {
                continue;
            }
            line.set_direction(RtcRtpTransceiverDirection::Sendrecv);
            belongs(&line.sender(), &self.stream);
            self.lines.insert(source, line);
            self.supply(source).await;
        }
    }

    async fn add(&self, candidate: IceCandidate) {
        let init = RtcIceCandidateInit::new(&candidate.candidate);
        init.set_sdp_mid(candidate.mid.as_deref());
        let line = candidate.line.and_then(|line| u16::try_from(line).ok());
        // One that names no line is for all, whose connection is the first's.
        let line = line.or(candidate.mid.is_none().then_some(0));
        init.set_sdp_m_line_index(line);
        let added = self
            .browser
            .add_ice_candidate_with_opt_rtc_ice_candidate_init(Some(&init));
        if let Err(e) = JsFuture::from(added).await {
            log::debug!("call: an address of no use: {}", describe(&e));
        }
    }

    fn happened(&mut self, happened: Happened) -> Result<()> {
        match happened {
            Happened::Candidate(Some(candidate)) => self.emit(Event::Candidate(candidate)),
            Happened::Candidate(None) => self.emit(Event::AllCandidates),
            Happened::Arrives(kind, event) => {
                if let Some(line) = event.transceiver().mid() {
                    self.emit(Event::Arrives {
                        screen: self.config.both_ways && self.their_screens.contains(&line),
                        line,
                        kind,
                        receiver: event.receiver(),
                    });
                }
            }
            Happened::State => match self.browser.connection_state() {
                RtcPeerConnectionState::Connected => {
                    self.connected = true;
                    self.until = None;
                    self.stuck_at = None;
                    self.emit(Event::Connected);
                }
                // The browser may skip the first, and give up on what a new
                // start can still find.
                RtcPeerConnectionState::Disconnected | RtcPeerConnectionState::Failed
                    if self.connected =>
                {
                    if self.until.is_none() {
                        let now = Instant::now();
                        self.until = Some(now + RETURN_WITHIN);
                        self.stuck_at = Some(now + STUCK_AFTER);
                        self.emit(Event::Interrupted);
                    }
                }
                RtcPeerConnectionState::Failed => return self.give_up(),
                _ => {}
            },
        }
        Ok(())
    }

    fn on_time(&mut self) -> Result<()> {
        let now = Instant::now();
        if self.until.is_some_and(|at| at <= now) {
            return self.give_up();
        }
        if self.stuck_at.is_some_and(|at| at <= now) {
            self.stuck_at = Some(now + STUCK_AGAIN);
            self.emit(Event::Stuck);
        }
        Ok(())
    }

    fn give_up(&self) -> Result<()> {
        Err(match self.connected {
            true => anyhow!("the connection was lost"),
            false => anyhow!("no way to reach the other side was found"),
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.browser.set_onicecandidate(None);
        self.browser.set_onconnectionstatechange(None);
        self.browser.set_ontrack(None);
        self.browser.close();
    }
}

/// Says that what this sends belongs to the stream, for those who look for
/// that. Where the browser cannot, it is a track of its own to them.
fn belongs(sender: &RtcRtpSender, stream: &MediaStream) {
    let set = Reflect::get(sender, &"setStreams".into())
        .ok()
        .and_then(|set| set.dyn_into::<js_sys::Function>().ok());
    if let Some(set) = set
        && let Err(e) = set.call1(sender, stream)
    {
        log::debug!("call: {}", describe(&e));
    }
}

/// The most a screen gets, on which text is to stay readable.
const SCREEN_BITRATE: u32 = 2_500_000;
const SCREEN_RATE: u32 = 15;

/// How a media server gets the pictures: the camera's in several sizes at
/// once, and a screen's in one.
fn encodings(source: Source) -> Array {
    let encoding = |fields: &[(&str, JsValue)]| {
        let encoding = js_sys::Object::new();
        for (name, value) in fields {
            // It takes any on a plain object.
            let _ = Reflect::set(&encoding, &(*name).into(), value);
        }
        encoding
    };
    if source == Source::Screen {
        return Array::of1(&encoding(&[
            ("maxBitrate", SCREEN_BITRATE.into()),
            ("maxFramerate", SCREEN_RATE.into()),
        ]));
    }
    let layers = Layer::ALL.iter().map(|layer| {
        encoding(&[
            ("rid", layer.id().into()),
            ("scaleResolutionDownBy", layer.smaller().into()),
            ("maxBitrate", layer.bitrate().into()),
        ])
    });
    layers.collect()
}

/// Encodes only these sizes from now on, as nobody looks at the others.
async fn send_only(sender: &RtcRtpSender, layers: &[Layer]) -> Result<(), JsValue> {
    let method = |name: &str| -> Result<js_sys::Function, JsValue> {
        Reflect::get(sender, &name.into())?.dyn_into()
    };
    let parameters = method("getParameters")?.call0(sender)?;
    let encodings: Array = Reflect::get(&parameters, &"encodings".into())?.dyn_into()?;
    for encoding in encodings.iter() {
        let id = Reflect::get(&encoding, &"rid".into())?.as_string();
        // One without a name is the only one.
        let wanted = id.is_none_or(|id| layers.iter().any(|layer| layer.id() == id));
        Reflect::set(&encoding, &"active".into(), &wanted.into())?;
    }
    let set = method("setParameters")?.call1(sender, &parameters)?;
    JsFuture::from(set.dyn_into::<js_sys::Promise>()?).await?;
    Ok(())
}

fn only_vp8(line: &RtcRtpTransceiver) -> Result<(), JsValue> {
    let Some(known) = RtcRtpSender::get_capabilities("video") else {
        return Ok(());
    };
    let codecs: Array = Reflect::get(&known, &"codecs".into())?.dyn_into()?;
    let codecs = codecs.filter(&mut |codec: JsValue, _, _| {
        let name = Reflect::get(&codec, &"mimeType".into())
            .ok()
            .and_then(|name| name.as_string())
            .unwrap_or_default();
        ["video/vp8", "video/rtx"].contains(&name.to_lowercase().as_str())
    });
    // Not there in every browser.
    let set = Reflect::get(line, &"setCodecPreferences".into())?;
    if let Some(set) = set.dyn_ref::<js_sys::Function>() {
        set.call1(line, &codecs)?;
    }
    Ok(())
}

/// The description with another name for the track in one line. Browsers
/// name tracks themselves, and media servers go by that.
fn renamed(sdp: &str, line: &str, name: &str) -> String {
    let track = sdp.split("\nm=").skip(1).find_map(|section| {
        let value = |name: &str| {
            let mut lines = section.lines();
            lines.find_map(|line| line.trim_end().strip_prefix(name))
        };
        value("a=mid:").filter(|mid| *mid == line)?;
        value("a=msid:")?.split(' ').nth(1)
    });
    match track {
        Some(track) => sdp.replace(track, name),
        None => sdp.to_owned(),
    }
}

thread_local! {
    /// Numbers the connections, for the lines of each.
    static COUNT: Cell<u32> = const { Cell::new(0) };
}

/// What tells the lines of one connection from those of others.
pub fn prefix() -> String {
    COUNT.set(COUNT.get() + 1);
    format!("{}/", COUNT.get())
}
