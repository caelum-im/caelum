// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Audio messages through the browser: an `<audio>` element that is never
//! put into the page plays them, and a `MediaRecorder` records them.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use caelum_ui::{AudioDevice, AudioTask, PlaybackStatus};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AnalyserNode, AudioContext, Blob, BlobEvent, HtmlAudioElement, MediaDevices, MediaRecorder,
    MediaRecorderOptions, MediaStream, MediaStreamAudioSourceNode, MediaStreamConstraints,
    MediaStreamTrack,
};

use crate::files::{blob_url, describe};

/// `HTMLMediaElement.HAVE_METADATA`: the duration is known.
const HAVE_METADATA: u16 = 1;
/// Enough for speech in mono.
const BITRATE: u32 = 32_000;
/// How many samples to look at for how loud it is: more than come between
/// two looks of the UI, 100 ms apart.
const LOOKED_AT: u32 = 8192;

#[derive(Default)]
pub struct WebAudio {
    player: RefCell<Option<Player>>,
    recording: Rc<RefCell<Option<Recording>>>,
    /// Counts recordings, so that one given up while the browser asks for
    /// the microphone does not start.
    turn: Rc<Cell<u64>>,
}

struct Player {
    element: HtmlAudioElement,
    url: String,
}

impl Player {
    fn open(path: &Path) -> Result<Self, String> {
        let element = HtmlAudioElement::new().map_err(describe)?;
        // Without its type, which the sender chose: browsers look at the
        // file.
        let url = blob_url(path, None)?;
        element.set_preload("auto");
        element.set_src(&url);
        Ok(Self { element, url })
    }

    fn play(&self) {
        match self.element.play() {
            // Browsers may want another tap first: then it stays paused,
            // which shows.
            Ok(playing) => spawn_local(async move {
                if let Err(e) = JsFuture::from(playing).await {
                    log::info!("audio: {}", describe(e));
                }
            }),
            Err(e) => log::warn!("audio: {}", describe(e)),
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.element.pause();
        let _ = self.element.remove_attribute("src");
        self.element.load();
        let _ = web_sys::Url::revoke_object_url(&self.url);
    }
}

/// The formats to record in, best first, with the extension of the file it
/// becomes. WebM becomes Ogg (see `webm.rs`).
const FORMATS: [(&str, &str); 3] = [
    ("audio/ogg;codecs=opus", "ogg"),
    ("audio/webm;codecs=opus", "ogg"),
    ("audio/mp4", "m4a"),
];

fn format() -> Option<(&'static str, &'static str)> {
    let knows = js_sys::Reflect::has(&js_sys::global(), &"MediaRecorder".into());
    if !knows.unwrap_or(false) {
        return None;
    }
    FORMATS
        .into_iter()
        .find(|(mime, _)| MediaRecorder::is_type_supported(mime))
}

/// The microphone, which is let go when this is dropped.
struct Microphone(MediaStream);

impl Drop for Microphone {
    fn drop(&mut self) {
        for track in self.0.get_tracks().iter() {
            track.unchecked_into::<MediaStreamTrack>().stop();
        }
    }
}

/// How loud the microphone is.
struct Ear {
    context: AudioContext,
    _source: MediaStreamAudioSourceNode,
    ear: AnalyserNode,
}

impl Ear {
    fn new(microphone: &Microphone) -> Result<Self, JsValue> {
        let context = AudioContext::new()?;
        let source = context.create_media_stream_source(&microphone.0)?;
        let ear = context.create_analyser()?;
        ear.set_fft_size(LOOKED_AT);
        source.connect_with_audio_node(&ear)?;
        Ok(Self {
            context,
            _source: source,
            ear,
        })
    }

    fn level(&self) -> f32 {
        let mut samples = vec![0.; LOOKED_AT as usize];
        self.ear.get_float_time_domain_data(&mut samples);
        samples.iter().fold(0., |loudest, s| loudest.max(s.abs()))
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = self.context.close();
    }
}

struct Recording {
    recorder: MediaRecorder,
    /// All of it, which the browser hands over at the end.
    recorded: async_channel::Receiver<Blob>,
    _on_data: Closure<dyn FnMut(BlobEvent)>,
    /// Without it, only the picture of the loudness is missing.
    ear: Option<Ear>,
    started: f64,
    path: PathBuf,
    _microphone: Microphone,
}

fn name(error: &JsValue) -> Option<String> {
    js_sys::Reflect::get(error, &"name".into())
        .ok()?
        .as_string()
}

fn refused(error: JsValue) -> String {
    let told = match name(&error).as_deref() {
        Some("NotAllowedError") => {
            "This page may not use the microphone. Allow it in the browser’s settings."
        }
        Some("NotFoundError" | "OverconstrainedError") => "This device has no microphone.",
        Some("NotReadableError" | "AbortError") => {
            "The microphone does not start. Another app may be using it."
        }
        _ => "The microphone does not start.",
    };
    log::warn!("recording: {}", describe(error));
    told.to_owned()
}

/// Missing on pages that are not secure.
fn devices() -> Option<MediaDevices> {
    let navigator = web_sys::window()?.navigator();
    let there = js_sys::Reflect::get(&navigator, &"mediaDevices".into()).ok()?;
    there.dyn_into().ok()
}

async fn microphone() -> Result<Microphone, String> {
    let devices = devices().ok_or("Browsers let only pages served over HTTPS record.")?;
    let constraints = MediaStreamConstraints::new();
    constraints.set_audio(&true.into());
    let asked = devices
        .get_user_media_with_constraints(&constraints)
        .map_err(refused)?;
    let stream = JsFuture::from(asked).await.map_err(refused)?;
    Ok(Microphone(stream.unchecked_into()))
}

impl Recording {
    fn start(microphone: Microphone, path: PathBuf) -> Result<Self, JsValue> {
        let (mime, _) = format().ok_or("no format to record in")?;
        let options = MediaRecorderOptions::new();
        options.set_mime_type(mime);
        options.set_audio_bits_per_second(BITRATE);
        let recorder = MediaRecorder::new_with_media_stream_and_media_recorder_options(
            &microphone.0,
            &options,
        )?;
        let (sender, recorded) = async_channel::bounded(1);
        let on_data = Closure::<dyn FnMut(BlobEvent)>::new(move |event: BlobEvent| {
            if let Some(data) = event.data() {
                let _ = sender.try_send(data);
            }
        });
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        let ear = Ear::new(&microphone)
            .inspect_err(|e| log::warn!("recording: no loudness: {}", describe(e.clone())))
            .ok();
        recorder.start()?;
        Ok(Self {
            recorder,
            recorded,
            _on_data: on_data,
            ear,
            started: js_sys::Date::now(),
            path,
            _microphone: microphone,
        })
    }

    /// Ends it and writes its file. Says how long it is.
    async fn finish(self) -> Result<u64, String> {
        let length = (js_sys::Date::now() - self.started).max(0.) as u64;
        // The browser ended it by itself if the microphone is gone, and has
        // handed it over then.
        if self.recorder.state() != web_sys::RecordingState::Inactive {
            self.recorder.stop().map_err(describe)?;
        }
        let blob = self.recorded.recv().await.map_err(|e| e.to_string())?;
        let buffer = JsFuture::from(blob.array_buffer())
            .await
            .map_err(describe)?;
        let mut bytes = js_sys::Uint8Array::new(&buffer).to_vec();
        if bytes.is_empty() {
            return Err("the browser recorded nothing".to_owned());
        }
        if self.recorder.mime_type().starts_with("audio/webm") {
            bytes = crate::webm::to_ogg(&bytes)?;
        }
        caelum_core::fs::write(&self.path, bytes).map_err(|e| e.to_string())?;
        Ok(length)
    }
}

impl AudioDevice for WebAudio {
    fn play(&self, path: &Path) -> Result<(), String> {
        self.stop();
        let player = Player::open(path)?;
        player.play();
        self.player.replace(Some(player));
        Ok(())
    }

    fn pause(&self) {
        if let Some(player) = &*self.player.borrow() {
            let _ = player.element.pause();
        }
    }

    fn resume(&self) {
        if let Some(player) = &*self.player.borrow() {
            player.play();
        }
    }

    fn stop(&self) {
        self.player.take();
    }

    fn seek(&self, position_ms: u64) {
        if let Some(player) = &*self.player.borrow() {
            player.element.set_current_time(position_ms as f64 / 1000.);
        }
    }

    fn status(&self) -> Option<PlaybackStatus> {
        let player = self.player.borrow();
        let element = &player.as_ref()?.element;
        if element.error().is_some() {
            return None;
        }
        let ms = |seconds: f64| (seconds.max(0.) * 1000.) as u64;
        let known = element.ready_state() >= HAVE_METADATA;
        let ended = element.ended();
        Some(PlaybackStatus {
            position_ms: ms(element.current_time()),
            duration_ms: Some(element.duration())
                .filter(|d| known && d.is_finite())
                .map(ms),
            playing: !element.paused() && !ended,
            finished: ended,
        })
    }

    fn problem(&self) -> Option<String> {
        let player = self.player.borrow();
        let error = player.as_ref()?.element.error()?;
        log::info!("audio: {} {}", error.code(), error.message());
        Some("the browser does not know this format. Save it to play it elsewhere.".to_owned())
    }

    fn recording_extension(&self) -> String {
        format()
            .map_or("ogg", |(_, extension)| extension)
            .to_owned()
    }

    fn start_recording(&self, path: &Path) -> AudioTask<()> {
        self.cancel_recording();
        let (turn, now) = (self.turn.clone(), self.turn.get());
        let recording = self.recording.clone();
        let path = path.to_owned();
        Box::pin(async move {
            if format().is_none() {
                return Err("This browser cannot record.".to_owned());
            }
            // Dropped, and so let go, if the user gave up meanwhile.
            let microphone = microphone().await?;
            if turn.get() != now {
                return Err("The recording was given up.".to_owned());
            }
            let started = Recording::start(microphone, path)
                .map_err(|e| format!("Could not record: {}", describe(e)))?;
            recording.replace(Some(started));
            Ok(())
        })
    }

    fn level(&self) -> f32 {
        let recording = self.recording.borrow();
        let ear = recording.as_ref().and_then(|r| r.ear.as_ref());
        ear.map_or(0., Ear::level)
    }

    fn finish_recording(&self) -> AudioTask<u64> {
        let recording = self.recording.take();
        Box::pin(async move {
            let recording = recording.ok_or("nothing is recording")?;
            recording.finish().await
        })
    }

    fn cancel_recording(&self) {
        self.turn.set(self.turn.get() + 1);
        if let Some(recording) = self.recording.take() {
            // What it hands over then is not to be kept.
            recording.recorder.set_ondataavailable(None);
            let _ = recording.recorder.stop();
        }
    }
}
