//! The microphone, the camera and the speakers of the browser.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use tokio::sync::mpsc;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AnalyserNode, AudioContext, HtmlAudioElement, HtmlMediaElement, MediaStream,
    MediaStreamAudioSourceNode, MediaStreamConstraints, MediaStreamTrack, MediaStreamTrackState,
};

use super::describe;
use super::view::View;
use crate::Kind;

/// Something wrong with the sound, for the user.
pub type Problem = Rc<RefCell<Option<String>>>;

/// The microphone or the camera, which goes off when this is dropped.
struct Captured {
    track: MediaStreamTrack,
    /// Called when the device goes away by itself.
    _on_end: Closure<dyn FnMut()>,
}

impl Captured {
    fn new(kind: Kind, track: MediaStreamTrack, news: mpsc::UnboundedSender<News>) -> Self {
        let on_end = Closure::<dyn FnMut()>::new(move || {
            let _ = news.send(News(Told::Gone(kind)));
        });
        track.set_onended(Some(on_end.as_ref().unchecked_ref()));
        Self {
            track,
            _on_end: on_end,
        }
    }
}

impl Drop for Captured {
    fn drop(&mut self) {
        self.track.set_onended(None);
        self.track.stop();
    }
}

/// What becomes of the microphone and the camera, for [`Own::hear`].
pub struct News(Told);

enum Told {
    Got(Kind, Result<Captured, String>),
    Gone(Kind),
}

/// What this device sends.
pub struct Own {
    microphone: Option<Captured>,
    camera: Option<Captured>,
    /// They are to be on.
    sound: bool,
    pictures: bool,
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
            sound,
            pictures: false,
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
            true => &[Kind::Audio, Kind::Video],
            false => &[Kind::Audio],
        });
    }

    fn ask(&self, kinds: &'static [Kind]) {
        let news = self.news.clone();
        // Goes on if the call ends meanwhile, as there is no way to take the
        // question back: what it gets is then let go of at once.
        spawn_local(async move {
            for (kind, track) in capture(kinds).await {
                let got = track.map(|track| Captured::new(kind, track, news.clone()));
                let _ = news.send(News(Told::Got(kind, got)));
            }
        });
    }

    pub fn track(&self, kind: Kind) -> Option<MediaStreamTrack> {
        let captured = match kind {
            Kind::Audio => &self.microphone,
            Kind::Video => &self.camera,
        };
        captured.as_ref().map(|captured| captured.track.clone())
    }

    pub fn is_filming(&self) -> bool {
        self.camera.is_some()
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
            self.view.show(None);
            self.camera = None;
        } else if self.camera.is_none() {
            self.ask(&[Kind::Video]);
        }
    }

    /// Takes in what became of a device, and says of which, with an error
    /// for the user if it is not there to use.
    pub fn hear(&mut self, News(news): News) -> Option<(Kind, Result<(), String>)> {
        match news {
            Told::Got(Kind::Audio, Ok(microphone)) => {
                microphone.track.set_enabled(self.sound);
                self.microphone = Some(microphone);
                Some((Kind::Audio, Ok(())))
            }
            Told::Got(Kind::Audio, Err(why)) => {
                self.problem.replace(Some(why.clone()));
                Some((Kind::Audio, Err(why)))
            }
            // Not wanted anymore, or asked for twice.
            Told::Got(Kind::Video, _) if !self.pictures || self.camera.is_some() => None,
            Told::Got(Kind::Video, Ok(camera)) => {
                self.view.show(Some(&camera.track));
                self.camera = Some(camera);
                Some((Kind::Video, Ok(())))
            }
            Told::Got(Kind::Video, Err(why)) => {
                self.pictures = false;
                Some((Kind::Video, Err(why)))
            }
            Told::Gone(Kind::Audio) => {
                let why = "The microphone is gone, so the others do not hear you.";
                self.problem.replace(Some(why.into()));
                self.microphone = None;
                Some((Kind::Audio, Err(why.into())))
            }
            Told::Gone(Kind::Video) => {
                let ended = |camera: &mut Captured| {
                    camera.track.ready_state() == MediaStreamTrackState::Ended
                };
                self.camera.take_if(ended)?;
                self.set_pictures(false);
                Some((Kind::Video, Err("The camera stopped.".into())))
            }
        }
    }
}

type Tracks = Vec<(Kind, Result<MediaStreamTrack, String>)>;

/// Asks the browser for the microphone or the camera, and it the user if it
/// does not know yet. The errors are for the user.
async fn capture(kinds: &[Kind]) -> Tracks {
    let e = match ask(kinds).await {
        Ok(tracks) => return tracks.into_iter().map(|(kind, t)| (kind, Ok(t))).collect(),
        Err(e) => e,
    };
    log::warn!("call: no {kinds:?} from this device: {}", describe(&e));
    // One may be there without the other. Nobody wants to be asked again.
    if kinds.len() > 1 && name(&e).as_deref() != Some("NotAllowedError") {
        let mut tracks = Tracks::new();
        for kind in kinds {
            tracks.extend(Box::pin(capture(std::slice::from_ref(kind))).await);
        }
        return tracks;
    }
    let failed = |kind: &Kind| (*kind, Err(problem(*kind, &e).to_owned()));
    kinds.iter().map(failed).collect()
}

async fn ask(kinds: &[Kind]) -> Result<Vec<(Kind, MediaStreamTrack)>, JsValue> {
    let navigator = web_sys::window().ok_or("no window")?.navigator();
    // Missing on pages that are not secure.
    let devices = js_sys::Reflect::get(&navigator, &"mediaDevices".into())?;
    if devices.is_undefined() {
        return Err("the page is not secure".into());
    }
    let constraints = MediaStreamConstraints::new();
    for kind in kinds {
        match kind {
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
    Ok(tracks.map(|track| (kind_of(&track), track)).collect())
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
            "Anemo may not use the microphone, so the others do not hear you. Allow it in the \
             browser’s settings for this page."
        }
        (Kind::Audio, _) => "Anemo cannot use a microphone, so the others do not hear you.",
        (Kind::Video, Some("NotAllowedError")) => {
            "Anemo may not use the camera. Allow it in the browser’s settings for this page."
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
                    "The browser does not let Anemo play sound, so you do not hear the others.";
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
