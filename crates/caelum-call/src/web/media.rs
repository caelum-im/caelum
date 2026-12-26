// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The microphone, the camera, the screen and the speakers of the browser.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use tokio::sync::mpsc;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AnalyserNode, AudioContext, DisplayMediaStreamConstraints, HtmlAudioElement, HtmlMediaElement,
    MediaDevices, MediaStream, MediaStreamAudioDestinationNode, MediaStreamAudioSourceNode,
    MediaStreamConstraints, MediaStreamTrack, MediaStreamTrackState,
};
use web_time::{Duration, Instant};

use super::describe;
use super::view::View;
use crate::{Kind, Source};

/// Something wrong with the sound, for the user.
pub type Problem = Rc<RefCell<Option<String>>>;

/// The microphone, the camera or a screen, which goes off when this is
/// dropped.
struct Captured {
    track: MediaStreamTrack,
    /// Called when the device goes away by itself.
    _on_end: Closure<dyn FnMut()>,
}

impl Captured {
    fn new(source: Source, track: MediaStreamTrack, news: mpsc::UnboundedSender<News>) -> Self {
        let on_end = Closure::<dyn FnMut()>::new(move || {
            let _ = news.send(News(Told::Gone(source)));
        });
        track.set_onended(Some(on_end.as_ref().unchecked_ref()));
        Self {
            track,
            _on_end: on_end,
        }
    }

    fn is_over(&self) -> bool {
        self.track.ready_state() == MediaStreamTrackState::Ended
    }
}

impl Drop for Captured {
    fn drop(&mut self) {
        self.track.set_onended(None);
        self.track.stop();
    }
}

/// What becomes of the microphone, the camera and the screen, for
/// [`Own::hear`].
pub struct News(Told);

enum Told {
    Got(Source, Result<Captured, String>),
    /// A screen, and what plays there if the browser hands that over.
    GotScreen(Captured, Option<Captured>),
    /// The user wants to share no screen after all.
    ChoseNone,
    Gone(Source),
}

/// The browser asks the user which screen to share.
pub struct Asked {
    answer: Result<JsFuture, JsValue>,
    at: Instant,
}

/// Nobody closes the browser's question this fast.
const BY_ITSELF: Duration = Duration::from_millis(250);

/// Whether this browser lets pages share a screen. Those of phones mostly
/// do not.
pub fn can_share_screen() -> bool {
    let has = |of: &JsValue, name: &str| js_sys::Reflect::get(of, &name.into());
    web_sys::window()
        .and_then(|window| has(&window.navigator(), "mediaDevices").ok())
        .filter(|devices| !devices.is_undefined())
        .and_then(|devices| has(&devices, "getDisplayMedia").ok())
        .is_some_and(|share| share.is_function())
}

/// Has the browser hand over what plays along with a screen, but never what
/// the others in the call say: they would hear themselves. Not every browser
/// can leave that out, and those can only share the sound of another tab.
fn with_sound(devices: &MediaDevices, asked: &JsValue) -> Result<(), JsValue> {
    let set =
        |of: &JsValue, name: &str, value: JsValue| js_sys::Reflect::set(of, &name.into(), &value);
    let known = devices.get_supported_constraints();
    let leaves_out = js_sys::Reflect::get(&known, &"restrictOwnAudio".into())?.is_truthy();
    let sound = js_sys::Object::new();
    // It is no microphone.
    for name in ["echoCancellation", "noiseSuppression", "autoGainControl"] {
        set(&sound, name, false.into())?;
    }
    if leaves_out {
        set(&sound, "restrictOwnAudio", true.into())?;
        set(asked, "systemAudio", "include".into())?;
    } else {
        set(asked, "systemAudio", "exclude".into())?;
        set(asked, "windowAudio", "exclude".into())?;
    }
    set(asked, "audio", sound.into())?;
    Ok(())
}

/// Has the browser ask. Browsers only do so while they handle what the user
/// pressed, so this is not to wait for anything.
pub fn ask_for_screen() -> Asked {
    let ask = || {
        if !can_share_screen() {
            return Err("there is no way to".into());
        }
        let pictures = js_sys::Object::new();
        js_sys::Reflect::set(&pictures, &"frameRate".into(), &15.into())?;
        let constraints = DisplayMediaStreamConstraints::new();
        constraints.set_video(&pictures);
        let window = web_sys::window().ok_or("no window")?;
        let devices = window.navigator().media_devices()?;
        with_sound(&devices, &constraints)?;
        devices.get_display_media_with_constraints(&constraints)
    };
    Asked {
        answer: ask().map(JsFuture::from),
        at: Instant::now(),
    }
}

impl Asked {
    /// The screen and what plays there, or `None` if the user chose none. The
    /// error is for them.
    async fn answered(
        self,
    ) -> Result<Option<(MediaStreamTrack, Option<MediaStreamTrack>)>, String> {
        let answer = match self.answer {
            Ok(answer) => answer.await,
            Err(e) => Err(e),
        };
        let e = match answer {
            Ok(stream) => {
                let stream: MediaStream = stream.unchecked_into();
                let first = |tracks: js_sys::Array| {
                    let track = tracks.iter().next();
                    track.map(|track| track.unchecked_into::<MediaStreamTrack>())
                };
                let track = first(stream.get_video_tracks().unchecked_into());
                let sound = first(stream.get_audio_tracks().unchecked_into());
                if let Some(track) = &track {
                    // Better fewer pictures than ones nobody can read.
                    let _ = js_sys::Reflect::set(track, &"contentHint".into(), &"detail".into());
                }
                return Ok(track.map(|track| (track, sound)));
            }
            Err(e) => e,
        };
        log::info!("call: no screen: {}", describe(&e));
        let by_system = describe(&e).contains("system");
        if name(&e).as_deref() != Some("NotAllowedError") {
            Err("This browser does not let pages share the screen.".into())
        } else if by_system || self.at.elapsed() < BY_ITSELF {
            Err(
                "The browser may not share the screen. Allow it in its settings, or in those \
                 of your system."
                    .into(),
            )
        } else {
            Ok(None)
        }
    }
}

/// What this device sends.
pub struct Own {
    microphone: Option<Captured>,
    camera: Option<Captured>,
    screen: Option<Captured>,
    screen_sound: Option<Captured>,
    /// The microphone and the screen's sound as one, where that is wanted.
    mixed: Option<Mixed>,
    /// They are to be on.
    sound: bool,
    pictures: bool,
    shares: bool,
    view: Arc<View>,
    problem: Problem,
    news: mpsc::UnboundedSender<News>,
}

impl Own {
    /// Nothing is on before [`Self::start`]. What the receiver gets is for
    /// [`Self::hear`].
    pub fn new(
        sound: bool,
        view: Arc<View>,
        problem: Problem,
    ) -> (Self, mpsc::UnboundedReceiver<News>) {
        let (news, heard) = mpsc::unbounded_channel();
        let own = Self {
            microphone: None,
            camera: None,
            screen: None,
            screen_sound: None,
            mixed: None,
            sound,
            pictures: false,
            shares: false,
            view,
            problem,
            news,
        };
        (own, heard)
    }

    /// Asks for the microphone, and for the camera with it, so that the user
    /// is asked once.
    pub fn start(&mut self, pictures: bool) {
        self.pictures = pictures;
        self.ask(match pictures {
            true => &[Source::Microphone, Source::Camera],
            false => &[Source::Microphone],
        });
    }

    fn ask(&self, sources: &'static [Source]) {
        let news = self.news.clone();
        // Goes on if the call ends meanwhile, as there is no way to take the
        // question back: what it gets is then let go of at once.
        spawn_local(async move {
            for (source, track) in capture(sources).await {
                let got = track.map(|track| Captured::new(source, track, news.clone()));
                let _ = news.send(News(Told::Got(source, got)));
            }
        });
    }

    pub fn track(&self, source: Source) -> Option<MediaStreamTrack> {
        let captured = match source {
            Source::Microphone => &self.microphone,
            Source::Camera => &self.camera,
            Source::Screen => &self.screen,
            Source::ScreenSound => &self.screen_sound,
        };
        captured.as_ref().map(|captured| captured.track.clone())
    }

    /// The microphone, together with what the shared screen plays.
    pub fn sounds(&mut self) -> Option<MediaStreamTrack> {
        let microphone = self.track(Source::Microphone);
        let Some(screen) = self.track(Source::ScreenSound) else {
            self.mixed = None;
            return microphone;
        };
        let Some(microphone) = microphone else {
            return Some(screen);
        };
        if self.mixed.is_none() {
            match Mixed::new(&[&microphone, &screen]) {
                Ok(mixed) => self.mixed = Some(mixed),
                Err(e) => log::error!("call: the screen's sound: {}", describe(&e)),
            }
        }
        let mixed = self.mixed.as_ref().and_then(Mixed::track);
        Some(mixed.unwrap_or(microphone))
    }

    /// The screen while it is shared, or else what the camera sees.
    pub fn pictures(&self) -> Option<MediaStreamTrack> {
        let screen = self.track(Source::Screen);
        screen.or_else(|| self.track(Source::Camera))
    }

    pub fn is_filming(&self) -> bool {
        self.camera.is_some()
    }

    pub fn is_sharing(&self) -> bool {
        self.screen.is_some()
    }

    /// Shows the user what the others see.
    fn show(&self) {
        self.view.show(self.pictures().as_ref());
    }

    pub fn set_sound(&mut self, on: bool) {
        self.sound = on;
        if let Some(microphone) = &self.microphone {
            microphone.track.set_enabled(on);
        }
    }

    /// Turns the camera on, which [`Self::hear`] tells of, or off at once.
    pub fn set_pictures(&mut self, on: bool) {
        self.pictures = on;
        if !on {
            if self.camera.take().is_some() {
                self.show();
            }
        } else if self.camera.is_none() {
            self.ask(&[Source::Camera]);
        }
    }

    /// Shares the screen the user chooses, which [`Self::hear`] tells of, or
    /// at once no longer.
    pub fn set_screen(&mut self, asked: Option<Asked>) {
        self.shares = asked.is_some();
        let Some(asked) = asked else {
            self.screen_sound = None;
            if self.screen.take().is_some() {
                self.show();
            }
            return;
        };
        let news = self.news.clone();
        spawn_local(async move {
            let captured = |source, track| Captured::new(source, track, news.clone());
            let told = match asked.answered().await {
                Ok(None) => Told::ChoseNone,
                Ok(Some((track, sound))) => Told::GotScreen(
                    captured(Source::Screen, track),
                    sound.map(|sound| captured(Source::ScreenSound, sound)),
                ),
                Err(why) => Told::Got(Source::Screen, Err(why)),
            };
            let _ = news.send(News(told));
        });
    }

    /// Takes in what became of a device, and says of which: whether it is on
    /// now, with an error for the user if that is not what they want.
    pub fn hear(&mut self, News(news): News) -> Option<(Source, Result<bool, String>)> {
        match news {
            Told::Got(Source::Microphone, Ok(microphone)) => {
                microphone.track.set_enabled(self.sound);
                self.microphone = Some(microphone);
                Some((Source::Microphone, Ok(true)))
            }
            Told::Got(Source::Microphone, Err(why)) => {
                self.problem.replace(Some(why.clone()));
                Some((Source::Microphone, Err(why)))
            }
            // Not wanted anymore, or asked for twice.
            Told::Got(Source::Camera, _) if !self.pictures || self.camera.is_some() => None,
            Told::Got(Source::Camera, Ok(camera)) => {
                self.camera = Some(camera);
                self.show();
                Some((Source::Camera, Ok(true)))
            }
            Told::Got(Source::Camera, Err(why)) => {
                self.pictures = false;
                Some((Source::Camera, Err(why)))
            }
            // The same, for a screen.
            Told::Got(..) | Told::GotScreen(..) | Told::ChoseNone
                if !self.shares || self.screen.is_some() =>
            {
                None
            }
            Told::GotScreen(screen, sound) => {
                self.screen = Some(screen);
                self.screen_sound = sound;
                self.show();
                Some((Source::Screen, Ok(true)))
            }
            Told::Got(_, Ok(_)) => None,
            Told::Got(_, Err(why)) => {
                self.shares = false;
                Some((Source::Screen, Err(why)))
            }
            Told::ChoseNone => {
                self.shares = false;
                Some((Source::Screen, Ok(false)))
            }
            Told::Gone(Source::Microphone) => {
                let why = "The microphone is gone, so the others do not hear you.";
                self.problem.replace(Some(why.into()));
                self.microphone = None;
                Some((Source::Microphone, Err(why.into())))
            }
            Told::Gone(Source::Camera) => {
                self.camera.as_ref().filter(|camera| camera.is_over())?;
                self.set_pictures(false);
                Some((Source::Camera, Err("The camera stopped.".into())))
            }
            Told::Gone(Source::ScreenSound) => {
                self.screen_sound.take_if(|sound| sound.is_over())?;
                Some((Source::ScreenSound, Ok(false)))
            }
            // The user stops it in the browser's own bar, or closed the
            // window.
            Told::Gone(Source::Screen) => {
                self.screen.as_ref().filter(|screen| screen.is_over())?;
                self.set_screen(None);
                Some((Source::Screen, Ok(false)))
            }
        }
    }
}

type Tracks = Vec<(Source, Result<MediaStreamTrack, String>)>;

/// Asks the browser for the microphone or the camera, and it the user if it
/// does not know yet. The errors are for the user.
async fn capture(sources: &[Source]) -> Tracks {
    let e = match ask(sources).await {
        Ok(tracks) => return tracks.into_iter().map(|(of, t)| (of, Ok(t))).collect(),
        Err(e) => e,
    };
    log::warn!("call: no {sources:?} from this device: {}", describe(&e));
    // One may be there without the other. Nobody wants to be asked again.
    if sources.len() > 1 && name(&e).as_deref() != Some("NotAllowedError") {
        let mut tracks = Tracks::new();
        for source in sources {
            tracks.extend(Box::pin(capture(std::slice::from_ref(source))).await);
        }
        return tracks;
    }
    let failed = |source: &Source| (*source, Err(problem(source.kind(), &e).to_owned()));
    sources.iter().map(failed).collect()
}

async fn ask(sources: &[Source]) -> Result<Vec<(Source, MediaStreamTrack)>, JsValue> {
    let navigator = web_sys::window().ok_or("no window")?.navigator();
    // Missing on pages that are not secure.
    let devices = js_sys::Reflect::get(&navigator, &"mediaDevices".into())?;
    if devices.is_undefined() {
        return Err("the page is not secure".into());
    }
    let constraints = MediaStreamConstraints::new();
    for source in sources {
        match source.kind() {
            // Browsers clean it up without being asked: echo, noise,
            // loudness.
            Kind::Audio => constraints.set_audio(&true.into()),
            Kind::Video => {
                let wanted = js_sys::Object::new();
                js_sys::Reflect::set(&wanted, &"facingMode".into(), &"user".into())?;
                for (name, value) in [("width", 1280), ("height", 720), ("frameRate", 30)] {
                    let ideal = js_sys::Object::new();
                    js_sys::Reflect::set(&ideal, &"ideal".into(), &value.into())?;
                    js_sys::Reflect::set(&wanted, &name.into(), &ideal)?;
                }
                constraints.set_video(&wanted);
            }
        }
    }
    let devices = navigator.media_devices()?;
    let stream: MediaStream =
        JsFuture::from(devices.get_user_media_with_constraints(&constraints)?)
            .await?
            .dyn_into()?;
    let tracks = stream.get_tracks();
    let tracks = tracks.iter().map(|track| track.unchecked_into());
    let source = |track: &MediaStreamTrack| match kind_of(track) {
        Kind::Audio => Source::Microphone,
        Kind::Video => Source::Camera,
    };
    Ok(tracks.map(|track| (source(&track), track)).collect())
}

pub fn kind_of(track: &MediaStreamTrack) -> Kind {
    match track.kind().as_str() {
        "video" => Kind::Video,
        _ => Kind::Audio,
    }
}

/// The name of a browser's error.
fn name(error: &JsValue) -> Option<String> {
    js_sys::Reflect::get(error, &"name".into())
        .ok()?
        .as_string()
}

/// What to tell the user.
fn problem(kind: Kind, error: &JsValue) -> &'static str {
    match (kind, name(error).as_deref()) {
        (Kind::Audio, Some("NotAllowedError")) => {
            "This page may not use the microphone, so the others do not hear you. Allow it in the \
             browser’s settings for this page."
        }
        (Kind::Audio, _) => "There is no microphone to use, so the others do not hear you.",
        (Kind::Video, Some("NotAllowedError")) => {
            "This page may not use the camera. Allow it in the browser’s settings."
        }
        (Kind::Video, Some("NotFoundError" | "OverconstrainedError")) => {
            "This device has no camera."
        }
        (Kind::Video, Some("NotReadableError" | "AbortError")) => {
            "The camera does not start. Another app may be using it."
        }
        (Kind::Video, _) => "The camera does not start.",
    }
}

/// Has an element play, or says why it does not.
pub fn play(element: &HtmlMediaElement, failed: impl FnOnce(String) + 'static) {
    match element.play() {
        Ok(playing) => spawn_local(async move {
            if let Err(e) = JsFuture::from(playing).await {
                failed(describe(&e));
            }
        }),
        Err(e) => failed(describe(&e)),
    }
}

/// What measures how loud the others are. Browsers want few of these.
struct Meter(AudioContext);

impl Drop for Meter {
    fn drop(&mut self) {
        let _ = self.0.close();
    }
}

thread_local! {
    static METER: RefCell<Weak<Meter>> = const { RefCell::new(Weak::new()) };
}

impl Meter {
    /// The one there is for as long as anyone uses it.
    fn get() -> Result<Rc<Self>, JsValue> {
        METER.with_borrow_mut(|there| {
            if let Some(meter) = there.upgrade() {
                return Ok(meter);
            }
            let meter = Rc::new(Self(AudioContext::new()?));
            *there = Rc::downgrade(&meter);
            Ok(meter)
        })
    }
}

/// Several sounds in one track, until this is dropped.
struct Mixed {
    sources: Vec<MediaStreamAudioSourceNode>,
    to: MediaStreamAudioDestinationNode,
    meter: Rc<Meter>,
}

impl Mixed {
    fn new(tracks: &[&MediaStreamTrack]) -> Result<Self, JsValue> {
        let meter = Meter::get()?;
        let mut mixed = Self {
            sources: Vec::new(),
            to: meter.0.create_media_stream_destination()?,
            meter,
        };
        for track in tracks {
            let stream = MediaStream::new()?;
            stream.add_track(track);
            let source = mixed.meter.0.create_media_stream_source(&stream)?;
            source.connect_with_audio_node(&mixed.to)?;
            mixed.sources.push(source);
        }
        Ok(mixed)
    }

    fn track(&self) -> Option<MediaStreamTrack> {
        let track = self.to.stream().get_audio_tracks().iter().next();
        track.map(|track| track.unchecked_into())
    }
}

impl Drop for Mixed {
    fn drop(&mut self) {
        for source in &self.sources {
            let _ = source.disconnect();
        }
    }
}

/// Someone's sound, which plays until this is dropped.
pub struct Voice {
    player: HtmlAudioElement,
    source: MediaStreamAudioSourceNode,
    ear: AnalyserNode,
    _meter: Rc<Meter>,
}

/// How many samples to look at for how loud it is.
const LOOKED_AT: u32 = 1024;

impl Voice {
    pub fn play(track: &MediaStreamTrack, problem: &Problem) -> Result<Self, JsValue> {
        let stream = MediaStream::new()?;
        stream.add_track(track);
        // Only an element plays through the device that the browser takes
        // the echo of out of the microphone.
        let player = HtmlAudioElement::new()?;
        player.set_src_object(Some(&stream));
        let problem = Rc::downgrade(problem);
        let ended = player.clone();
        play(&player, move |e| {
            // It was over before it began.
            if ended.src_object().is_none() {
                return;
            }
            log::warn!("call: no sound: {e}");
            if let Some(problem) = problem.upgrade() {
                let told =
                    "The browser does not let this page play sound, so you do not hear the others.";
                problem.borrow_mut().get_or_insert_with(|| told.to_owned());
            }
        });
        let meter = Meter::get()?;
        let source = meter.0.create_media_stream_source(&stream)?;
        let ear = meter.0.create_analyser()?;
        ear.set_fft_size(LOOKED_AT);
        source.connect_with_audio_node(&ear)?;
        Ok(Self {
            player,
            source,
            ear,
            _meter: meter,
        })
    }

    /// How loud it is, from 0 to 1.
    pub fn level(&self) -> f32 {
        let mut samples = [0.; LOOKED_AT as usize];
        self.ear.get_float_time_domain_data(&mut samples);
        (samples.iter().map(|s| s * s).sum::<f32>() / LOOKED_AT as f32).sqrt()
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.source.disconnect();
        let _ = self.player.pause();
        self.player.set_src_object(None);
    }
}
