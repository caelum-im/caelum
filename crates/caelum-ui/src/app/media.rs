// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Playing audio attachments in their bubbles, downloading pictures and
//! videos for the viewer, opening them in another app, and recording voice
//! messages.
//!
//! An attachment is downloaded once into the media cache, under a name
//! made from its message and an extension from its MIME type. The sender
//! chooses the file name, and opening `photo.exe` with the system would run
//! it.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use web_time::Instant;

use crate::layout::{Edge as _, slot_bar, target_size, touch_screen};
use crate::theme::space;
use crate::zoom::px;
use caelum_core::{
    AccountId, Arriving, Attachment, ConversationId, Message, MessageState, WAVEFORM_MAX,
    format_duration,
};
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, relative,
};

use super::CaelumApp;
use crate::PlaybackStatus;
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::icon_button_in;

/// How often playback and recording redraw.
const TICK: Duration = Duration::from_millis(100);
/// The bars a waveform shows.
const BARS: usize = 40;
/// The values a recorded voice message's waveform sends.
const SENT_BARS: usize = 64;
/// Shorter recordings are taps by mistake, and go.
const SHORTEST_MS: u64 = 700;
/// Media files older than this go from the cache when the app starts.
const KEPT: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// An attachment downloading.
struct Fetching {
    /// The file it becomes.
    path: PathBuf,
    /// What to do with it then.
    waiting: Vec<Then>,
    /// What there is of it, if that can be used.
    arriving: Option<Arc<Arriving>>,
}

#[derive(Default)]
pub(super) struct MediaState {
    /// The audio message playing, paused, or loading to play.
    playing: Option<Playing>,
    recording: Option<Recording>,
    /// Whether there was a call when last looked at.
    in_call: bool,
    /// How many were started, which tells them apart.
    recordings: u64,
    /// Attachments downloading, by their partial file.
    fetching: HashMap<PathBuf, Fetching>,
    ticker: Option<Task<()>>,
}

impl MediaState {
    pub(super) fn recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Stops what plays and drops what is being recorded.
    pub(super) fn end(&mut self, audio: &dyn crate::AudioDevice) {
        if self.playing.take().is_some() {
            audio.stop();
        }
        if self.recording.take().is_some() {
            audio.cancel_recording();
        }
    }
}

/// A message in a conversation of an account.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct MediaKey {
    pub(super) account: AccountId,
    pub(super) conversation: ConversationId,
    pub(super) message_id: String,
    pub(super) event_id: Option<String>,
}

impl MediaKey {
    /// What the message goes by for as long as it is there.
    fn lasting(&self) -> &str {
        self.event_id.as_deref().unwrap_or(&self.message_id)
    }

    /// Whether both are the same message. Matrix gives a message another
    /// `message_id` each time its conversation opens.
    fn is_same(&self, other: &Self) -> bool {
        self.account == other.account
            && self.conversation == other.conversation
            && self.lasting() == other.lasting()
    }
}

pub(super) struct Playing {
    key: MediaKey,
    /// The thread it was started from, if one was open.
    thread: Option<String>,
    mime: String,
    /// What to call it where its message does not show.
    title: String,
    /// `None` while the file downloads.
    status: Option<PlaybackStatus>,
}

struct Recording {
    number: u64,
    /// The conversation it is for: leaving it discards the recording.
    conversation: crate::drafts::DraftKey,
    path: PathBuf,
    /// `None` until the microphone is open.
    started: Option<Instant>,
    /// The microphone's loudness at each tick.
    levels: Vec<f32>,
}

/// What a download is for.
#[derive(Clone, PartialEq)]
pub(super) enum Then {
    Play(MediaKey),
    Open(String),
    /// Showing the picture whole or playing the video, in the viewer.
    View(MediaKey),
}

/// The MIME type of an attachment another app may open: an image, video
/// or audio, never a program.
pub(super) fn openable_mime(attachment: &Attachment) -> Option<String> {
    let mime = attachment
        .mime
        .clone()
        .or_else(|| caelum_core::media::guess_mime(&attachment.name))?;
    let kind = mime.split('/').next()?;
    matches!(kind, "image" | "video" | "audio").then_some(mime)
}

/// Deletes media and recordings older than [`KEPT`].
pub(super) fn prune(dirs: &[PathBuf]) {
    let now = web_time::SystemTime::now();
    for dir in dirs {
        let Ok(entries) = caelum_core::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries {
            let old = entry
                .modified
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > KEPT);
            if old {
                let _ = caelum_core::fs::remove_file(&entry.path);
            }
        }
    }
}

/// Below this loudness, a recording is silence, which its waveform does
/// not blow up to full height.
const QUIET: f32 = 0.05;

/// `waveform` as `bars` values from 0 to 1, the loudest at 1, or flat when
/// there is none.
/// How far a download has come: a percentage of its size, or else the
/// bytes so far.
pub(super) fn progress(received: u64, total: Option<u64>) -> String {
    match total.filter(|&t| t > 0) {
        Some(total) => format!("{}%", received.saturating_mul(100) / total),
        None => caelum_core::format_size(received),
    }
}

fn bars(waveform: &[u16], bars: usize) -> Vec<f32> {
    if waveform.is_empty() {
        return vec![0.3; bars];
    }
    let levels: Vec<f32> = waveform
        .iter()
        .map(|v| f32::from(*v) / f32::from(WAVEFORM_MAX))
        .collect();
    let mut shown: Vec<f32> = caelum_core::waveform(&levels, bars)
        .into_iter()
        .map(|v| f32::from(v) / f32::from(WAVEFORM_MAX))
        .collect();
    let loudest = shown.iter().copied().fold(QUIET, f32::max);
    shown.iter_mut().for_each(|v| *v /= loudest);
    shown
}

impl CaelumApp {
    /// The open conversation's message `message_id`.
    pub(super) fn media_key(&self, message: &Message, cx: &Context<Self>) -> Option<MediaKey> {
        let chat = self.chat.read(cx);
        Some(MediaKey {
            account: chat.active_account.clone()?,
            conversation: chat.active_conversation.clone()?,
            message_id: message.id.clone(),
            event_id: message.event_id.clone(),
        })
    }

    /// Where an attachment is cached: a name from its message, with the
    /// extension of its type.
    pub(super) fn media_path(&self, key: &MediaKey, mime: &str, cx: &Context<Self>) -> PathBuf {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        // Matrix timeline item IDs are reused across threads and reopenings.
        // Only an event ID can identify a remote Matrix file across sessions.
        (&key.account, &key.conversation, key.lasting()).hash(&mut hasher);
        let extension = caelum_core::media::extension_for(mime).unwrap_or("bin");
        self.chat
            .read(cx)
            .media_dir()
            .join(format!("{:016x}.{extension}", hasher.finish()))
    }

    /// Plays or pauses an audio message, downloading it first.
    pub(super) fn toggle_play(&mut self, message: &Message, cx: &mut Context<Self>) {
        let Some(audio) = self.hooks.audio.clone() else {
            // Without a player, another app plays it.
            self.open_media(message, cx);
            return;
        };
        let Some(key) = self.media_key(message, cx) else {
            return;
        };
        if (self.media.playing.as_ref()).is_some_and(|playing| playing.key.is_same(&key)) {
            self.toggle_playing(cx);
            return;
        }
        audio.stop();
        let mime = self.audio_mime(message);
        let path = self.media_path(&key, &mime, cx);
        let title = match &message.attachment {
            Some(file) if !file.voice => file.name.clone(),
            _ if message.own => "Your voice message".to_owned(),
            _ => format!("Voice message from {}", message.sender_name),
        };
        self.media.playing = Some(Playing {
            key: key.clone(),
            thread: self.chat.read(cx).thread_root(),
            mime,
            title,
            status: None,
        });
        if caelum_core::fs::is_file(&path) {
            self.start_playback(&path, cx);
        } else {
            self.fetch(&key, path, Then::Play(key.clone()), cx);
        }
        cx.notify();
    }

    /// Pauses what plays, or goes on with it: from the start again once it
    /// played to the end.
    pub(super) fn toggle_playing(&mut self, cx: &mut Context<Self>) {
        let (Some(audio), Some(playing)) = (self.hooks.audio.clone(), &mut self.media.playing)
        else {
            return;
        };
        match playing.status {
            Some(status) if status.playing => audio.pause(),
            Some(status) if !status.finished => audio.resume(),
            // Still downloading: tapping again gives up waiting.
            None => {
                self.media.playing = None;
                cx.notify();
                return;
            }
            Some(_) => {
                let (key, mime) = (playing.key.clone(), playing.mime.clone());
                let path = self.media_path(&key, &mime, cx);
                self.start_playback(&path, cx);
                return;
            }
        }
        playing.status = audio.status();
        self.keep_ticking(cx);
        cx.notify();
    }

    /// An audio attachment's type: what it says, or else what its name
    /// suggests.
    fn audio_mime(&self, message: &Message) -> String {
        message
            .attachment
            .as_ref()
            .and_then(openable_mime)
            .unwrap_or_else(|| "audio/ogg".to_owned())
    }

    fn start_playback(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(audio) = self.hooks.audio.clone() else {
            return;
        };
        match audio.play(path) {
            Ok(()) => {
                if let Some(playing) = &mut self.media.playing {
                    playing.status = audio.status();
                }
                self.keep_ticking(cx);
            }
            Err(e) => {
                self.media.playing = None;
                self.chat.update(cx, |chat, cx| {
                    chat.error = Some(format!("Could not play it: {e}"));
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// Jumps to `fraction` of the audio message, if it is the one playing.
    fn seek(&mut self, key: &MediaKey, mime: &str, fraction: f32, cx: &mut Context<Self>) {
        let Some(audio) = self.hooks.audio.clone() else {
            return;
        };
        let Some(status) = self
            .media
            .playing
            .as_ref()
            .filter(|p| p.key.is_same(key))
            .and_then(|p| p.status)
        else {
            return;
        };
        let Some(duration) = status.duration_ms else {
            return;
        };
        if status.finished {
            // A player lets the file go once it played to the end.
            let path = self.media_path(key, mime, cx);
            self.start_playback(&path, cx);
        }
        audio.seek((duration as f32 * fraction.clamp(0.0, 1.0)) as u64);
        if let Some(playing) = &mut self.media.playing {
            playing.status = audio.status();
        }
        self.keep_ticking(cx);
        cx.notify();
    }

    /// Stops the audio message playing, if one is.
    pub(super) fn stop_audio(&mut self, cx: &mut Context<Self>) {
        if self.media.playing.take().is_some() {
            if let Some(audio) = &self.hooks.audio {
                audio.stop();
            }
            cx.notify();
        }
    }

    /// Stops what plays when a call begins, however it was answered.
    pub(super) fn quiet_for_call(&mut self, cx: &mut Context<Self>) {
        let in_call = self.chat.read(cx).calls.current.is_some();
        if in_call && !std::mem::replace(&mut self.media.in_call, in_call) {
            self.stop_audio(cx);
        }
        self.media.in_call = in_call;
    }

    /// The open conversation, with its account.
    pub(super) fn shown_conversation(
        &self,
        cx: &Context<Self>,
    ) -> Option<(AccountId, ConversationId)> {
        let chat = self.chat.read(cx);
        Some((
            chat.active_account.clone()?,
            chat.active_conversation.clone()?,
        ))
    }

    /// Opens an image, video or audio attachment in another app,
    /// downloading it first.
    pub(super) fn open_media(&mut self, message: &Message, cx: &mut Context<Self>) {
        let Some(attachment) = &message.attachment else {
            return;
        };
        let Some(mime) = openable_mime(attachment) else {
            return;
        };
        let Some(key) = self.media_key(message, cx) else {
            return;
        };
        let path = self.media_path(&key, &mime, cx);
        if caelum_core::fs::is_file(&path) || self.cache_whole_preview(&message.id, &path, cx) {
            self.open_path(&path, &mime, cx);
        } else {
            self.chat.update(cx, |chat, cx| {
                chat.set_notice("Downloading…".to_owned(), cx)
            });
            self.fetch(&key, path, Then::Open(mime), cx);
        }
    }

    /// Puts a picture the timeline has whole into the media cache at
    /// `path`, rather than downloading it again. Says whether it did.
    fn cache_whole_preview(&self, message_id: &str, path: &Path, cx: &Context<Self>) -> bool {
        let Some(crate::state::Preview::Ready {
            image, whole: true, ..
        }) = self.chat.read(cx).preview(message_id)
        else {
            return false;
        };
        let (_, bytes) = image.data();
        let written = path
            .parent()
            .map_or(Ok(()), caelum_core::fs::create_dir_all)
            .and_then(|()| caelum_core::fs::write_atomic(path, &bytes));
        if let Err(e) = &written {
            log::warn!("media cache: {e}");
        }
        written.is_ok()
    }

    fn open_path(&mut self, path: &Path, mime: &str, cx: &mut Context<Self>) {
        match &self.hooks.open_file {
            Some(open) => {
                if let Err(e) = open(path, mime) {
                    self.chat.update(cx, |chat, cx| {
                        chat.error = Some(e);
                        cx.notify();
                    });
                }
            }
            None => cx.open_with_system(path),
        }
    }

    /// Downloads the attachment of `key`'s message to `path`, through a
    /// partial file, then does `then`.
    pub(super) fn fetch(
        &mut self,
        key: &MediaKey,
        path: PathBuf,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        let mut partial = path.clone().into_os_string();
        partial.push(".part");
        let partial = PathBuf::from(partial);
        if let Some(fetching) = self.media.fetching.get_mut(&partial) {
            // Already on its way.
            let arriving = fetching.arriving.clone();
            if !fetching.waiting.contains(&then) {
                fetching.waiting.push(then.clone());
            }
            if let (Then::View(key), Some(file)) = (then, arriving) {
                self.viewed_arriving(&key, file, cx);
            }
            return;
        }
        let early = matches!(then, Then::View(_))
            && (self.viewer.as_ref()).is_some_and(|v| v.shows(key) && v.is_video())
            && (self.hooks.video.as_ref()).is_some_and(|video| video.plays_early());
        if let Some(dir) = path.parent()
            && let Err(e) = caelum_core::fs::create_dir_all(dir)
        {
            self.chat.update(cx, |chat, cx| {
                chat.error = Some(format!("Could not download it: {e}"));
                cx.notify();
            });
            return;
        }
        let fetching = Fetching {
            path,
            waiting: vec![then],
            arriving: None,
        };
        self.media.fetching.insert(partial.clone(), fetching);
        let id = key.message_id.clone();
        self.chat
            .update(cx, |chat, _| chat.save_media(id, partial, early));
    }

    /// The start of an attachment downloading here can be used already.
    pub(super) fn media_arriving(
        &mut self,
        partial: &Path,
        file: &Arc<Arriving>,
        cx: &mut Context<Self>,
    ) {
        let Some(fetching) = self.media.fetching.get_mut(partial) else {
            return;
        };
        fetching.arriving = Some(file.clone());
        let viewed = fetching.waiting.iter().find_map(|then| match then {
            Then::View(key) => Some(key.clone()),
            _ => None,
        });
        if let Some(key) = viewed {
            self.viewed_arriving(&key, file.clone(), cx);
        }
    }

    /// A file is saved: if it was an attachment downloading here, finishes
    /// what it was for and says so.
    pub(super) fn media_saved(&mut self, partial: &Path, cx: &mut Context<Self>) -> bool {
        let Some(Fetching { path, waiting, .. }) = self.media.fetching.remove(partial) else {
            return false;
        };
        if let Err(e) = caelum_core::fs::rename(partial, &path) {
            self.chat.update(cx, |chat, cx| {
                chat.error = Some(format!("Could not download it: {e}"));
                cx.notify();
            });
            for then in waiting {
                self.download_failed(then, cx);
            }
            return true;
        }
        for then in waiting {
            match then {
                // Unless another started meanwhile.
                Then::Play(key) => {
                    if self
                        .media
                        .playing
                        .as_ref()
                        .is_some_and(|p| p.key.is_same(&key))
                    {
                        self.start_playback(&path, cx);
                    }
                }
                Then::Open(mime) => self.open_path(&path, &mime, cx),
                Then::View(key) => self.viewed_saved(&key, &path, cx),
            }
        }
        true
    }

    /// A download failed: stops waiting for it.
    pub(super) fn media_save_failed(&mut self, partial: &Path, cx: &mut Context<Self>) {
        if let Some(Fetching { waiting, .. }) = self.media.fetching.remove(partial) {
            for then in waiting {
                self.download_failed(then, cx);
            }
        }
    }

    fn download_failed(&mut self, then: Then, cx: &mut Context<Self>) {
        match then {
            Then::Play(key)
                if self
                    .media
                    .playing
                    .as_ref()
                    .is_some_and(|p| p.key.is_same(&key)) =>
            {
                self.media.playing = None;
                cx.notify();
            }
            Then::View(key) => self.viewed_failed(&key, cx),
            Then::Play(_) | Then::Open(_) => {}
        }
    }

    /// Starts recording a voice message, stopping what plays.
    pub(super) fn start_recording(&mut self, cx: &mut Context<Self>) {
        let Some(audio) = self.hooks.audio.clone() else {
            return;
        };
        let Some(conversation) = self.chat.read(cx).draft_key() else {
            return;
        };
        audio.stop();
        self.media.playing = None;
        let path = match self
            .chat
            .read(cx)
            .recording_path(&audio.recording_extension())
        {
            Ok(path) => path,
            Err(e) => {
                self.chat.update(cx, |chat, cx| {
                    chat.error = Some(format!("Could not record: {e}"));
                    cx.notify();
                });
                return;
            }
        };
        self.media.recordings += 1;
        let number = self.media.recordings;
        let opening = audio.start_recording(&path);
        self.media.recording = Some(Recording {
            number,
            conversation,
            path,
            started: None,
            levels: Vec::new(),
        });
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |this, cx| this.recording_opened(number, opened, cx));
        })
        .detach();
        self.keep_ticking(cx);
        cx.notify();
    }

    /// The microphone is open, or cannot be.
    fn recording_opened(
        &mut self,
        number: u64,
        opened: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        // The user may have given up on it.
        let Some(recording) = self
            .media
            .recording
            .as_mut()
            .filter(|recording| recording.number == number)
        else {
            return;
        };
        match opened {
            Ok(()) => recording.started = Some(Instant::now()),
            Err(e) => {
                self.media.recording = None;
                self.recording_failed(e, cx);
            }
        }
        cx.notify();
    }

    fn recording_failed(&mut self, why: String, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.error = Some(why);
            cx.notify();
        });
    }

    /// Ends the recording and sends it to the open conversation.
    pub(super) fn send_recording(&mut self, cx: &mut Context<Self>) {
        if self
            .media
            .recording
            .as_ref()
            .is_some_and(|r| Some(&r.conversation) != self.chat.read(cx).draft_key().as_ref())
        {
            self.cancel_recording(cx);
            return;
        }
        // There is nothing to send before the microphone is open.
        let ready = |r: &mut Recording| r.started.is_some();
        let (Some(audio), Some(recording)) = (
            self.hooks.audio.clone(),
            self.media.recording.take_if(ready),
        ) else {
            return;
        };
        cx.notify();
        let finishing = audio.finish_recording();
        cx.spawn(async move |this, cx| {
            let finished = finishing.await;
            let _ = this.update(cx, |this, cx| this.recorded(recording, finished, cx));
        })
        .detach();
    }

    /// The file of a recording to send is there, or cannot be.
    fn recorded(
        &mut self,
        recording: Recording,
        finished: Result<u64, String>,
        cx: &mut Context<Self>,
    ) {
        let duration_ms = match finished {
            Ok(ms) => ms,
            Err(e) => {
                let _ = caelum_core::fs::remove_file(&recording.path);
                self.recording_failed(format!("Could not record: {e}"), cx);
                return;
            }
        };
        if duration_ms < SHORTEST_MS {
            let _ = caelum_core::fs::remove_file(&recording.path);
            self.chat.update(cx, |chat, cx| {
                chat.set_notice("Too short to send".to_owned(), cx)
            });
            return;
        }
        let loudest = recording.levels.iter().copied().fold(QUIET, f32::max);
        let levels: Vec<f32> = recording.levels.iter().map(|l| l / loudest).collect();
        let waveform = caelum_core::waveform(&levels, SENT_BARS);
        let still_open = self.chat.read(cx).draft_key().as_ref() == Some(&recording.conversation);
        // The backend reads the file when it uploads; old recordings go
        // when the app next starts.
        self.chat.update(cx, |chat, _| {
            chat.send_voice(
                recording.conversation,
                recording.path,
                duration_ms,
                waveform,
            )
        });
        if still_open {
            self.messages.jump_to_end();
        }
    }

    pub(super) fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if let (Some(audio), Some(_)) = (self.hooks.audio.clone(), self.media.recording.take()) {
            audio.cancel_recording();
            cx.notify();
        }
    }

    /// Redraws while something plays or records.
    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        if self.media.ticker.is_some() {
            return;
        }
        self.media.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let going = this.update(cx, |this, cx| this.tick(cx)).unwrap_or(false);
                if !going {
                    let _ = this.update(cx, |this, _| this.media.ticker = None);
                    break;
                }
            }
        }));
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(audio) = self.hooks.audio.clone() else {
            return false;
        };
        // What records belongs to the open conversation. What plays goes on
        // without it, as long as its account is there.
        if self
            .media
            .recording
            .as_ref()
            .is_some_and(|r| Some(&r.conversation) != self.chat.read(cx).draft_key().as_ref())
        {
            self.cancel_recording(cx);
        }
        let chat = self.chat.read(cx);
        if (self.media.playing.as_ref())
            .is_some_and(|p| !chat.signed_in().any(|a| a.id == p.key.account))
        {
            audio.stop();
            self.media.playing = None;
        }
        let mut going = false;
        if let Some(recording) = &mut self.media.recording {
            if recording.started.is_some() {
                recording.levels.push(audio.level());
            }
            going = true;
        }
        if let Some(playing) = &mut self.media.playing
            && playing.status.is_some()
        {
            match audio.status() {
                Some(status) => {
                    going |= status.playing;
                    playing.status = Some(status);
                }
                // Stopped from elsewhere, or it cannot be played.
                None => {
                    self.media.playing = None;
                    if let Some(why) = audio.problem() {
                        audio.stop();
                        self.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not play it: {why}"));
                            cx.notify();
                        });
                    }
                }
            }
        }
        cx.notify();
        going
    }

    /// What plays while its conversation is not the one shown.
    pub(super) fn playing_elsewhere(&self, cx: &gpui::App) -> Option<&Playing> {
        let chat = self.chat.read(cx);
        self.media.playing.as_ref().filter(|playing| {
            let shows = !self.adding_account
                && chat.is_open(&playing.key.account, &playing.key.conversation);
            !shows && !playing.status.is_some_and(|status| status.finished)
        })
    }

    /// Back to the message that plays.
    pub(super) fn show_playing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(playing) = &self.media.playing else {
            return;
        };
        let (key, thread) = (playing.key.clone(), playing.thread.clone());
        self.adding_account = false;
        self.leave_timeline(window, cx);
        self.open = Default::default();
        self.chat.update(cx, |chat, cx| {
            chat.notification_opened(key.account.clone(), key.conversation.clone(), thread, cx)
        });
        self.sync_timeline(cx);
        let chat = self.chat.read(cx);
        if !chat.is_open(&key.account, &key.conversation) {
            return;
        }
        let loading = chat.active_timeline().is_some_and(|t| t.loading_older);
        self.open.seeking = Some(caelum_core::file_of(key.lasting()).0.to_owned());
        // Else once what is on its way is there.
        if !loading {
            self.seek_message(cx);
        }
    }

    /// Steers what plays while its conversation is not the one shown.
    pub(super) fn render_playing(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let playing = self.playing_elsewhere(cx)?;
        let status = playing.status;
        let going = status.is_some_and(|s| s.playing);
        let time = match status {
            None => "Downloading…".to_owned(),
            Some(s) => match s.duration_ms {
                Some(d) => format!(
                    "{} / {}",
                    format_duration(s.position_ms),
                    format_duration(d)
                ),
                None => format_duration(s.position_ms),
            },
        };
        let (mark, says) = match status {
            None => (Icon::Loader, "Cancel"),
            Some(_) if going => (Icon::Pause, "Pause"),
            Some(_) => (Icon::Play, "Play"),
        };
        let label = format!("Show {}", playing.title);
        Some(
            slot_bar(palette)
                .bg(palette.surface)
                .child(
                    icon_button_in(
                        "playing-toggle",
                        mark,
                        16.,
                        palette.primary,
                        says,
                        palette,
                        cx.listener(|this, _, _, cx| this.toggle_playing(cx)),
                    )
                    .icon_flush(target_size(space::ICON_BUTTON), 16.),
                )
                .child(
                    crate::widgets::Button::new("playing-show")
                        .accessibility_label(label)
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .items_center()
                        .justify_start()
                        .gap_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.show_playing(window, cx)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .t_name()
                                .text_color(palette.foreground)
                                .child(playing.title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(time),
                        ),
                )
                .child(
                    icon_button_in(
                        "playing-stop",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Stop",
                        palette,
                        cx.listener(|this, _, _, cx| this.stop_audio(cx)),
                    )
                    .icon_flush(target_size(space::ICON_BUTTON), 16.),
                )
                .into_any_element(),
        )
    }

    /// An audio attachment: a play button, the waveform (tap to seek once
    /// it plays) and the time.
    pub(super) fn render_audio(
        &self,
        message: &Message,
        attachment: &Attachment,
        fg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.media_key(message, cx);
        let current = self
            .media
            .playing
            .as_ref()
            .filter(|p| key.as_ref().is_some_and(|key| p.key.is_same(key)));
        let status = current.and_then(|p| p.status);
        let loading = current.is_some() && status.is_none();
        let playing = status.is_some_and(|s| s.playing);
        let duration = status
            .and_then(|s| s.duration_ms)
            .or(attachment.duration_ms);
        let played = match (status, duration) {
            (Some(s), Some(d)) if d > 0 => (s.position_ms as f32 / d as f32).min(1.0),
            _ => 0.0,
        };
        let download = self.chat.read(cx).download(&message.id);
        let time = match (status, duration) {
            (None, _) if loading && let Some((received, total)) = download => {
                format!("Downloading… {}", progress(received, total))
            }
            (Some(s), Some(d)) if !s.finished => {
                format!(
                    "{} / {}",
                    format_duration(s.position_ms),
                    format_duration(d)
                )
            }
            (_, Some(d)) => format_duration(d),
            (_, None) if message.state == MessageState::Sending => "Uploading…".to_owned(),
            (_, None) => String::new(),
        };
        let sendable = !matches!(message.state, MessageState::Sending);
        let mime = self.audio_mime(message);
        let tap = message.clone();
        let palette = crate::theme::Palette::get(cx);
        // A filled button: the brand colour on others' messages, and white
        // on the user's own, which are already in the brand colour.
        let (button_bg, button_fg, played_bar) = if message.own {
            (fg, palette.primary, fg)
        } else {
            (palette.primary, palette.primary_foreground, palette.brand)
        };
        let button = div()
            .id(gpui::ElementId::Name(format!("play-{}", message.id).into()))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(crate::widgets::target_size(36.))
            .rounded_full()
            .hover_fade(
                button_bg,
                if sendable {
                    button_bg.opacity(0.88)
                } else {
                    button_bg
                },
            )
            .when(sendable, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_play(&tap, cx);
                        cx.stop_propagation();
                    }))
            })
            .child(icon(
                if loading {
                    Icon::Loader
                } else if playing {
                    Icon::Pause
                } else {
                    Icon::Play
                },
                // In proportion to the button, which touch screens enlarge.
                if touch_screen() { 20. } else { 16. },
                button_fg,
            ));
        let shown = bars(&attachment.waveform, BARS);
        let mut wave = div()
            .flex()
            .items_center()
            .h(px(28.))
            .w_full()
            .min_w(px(120.));
        for (i, level) in shown.iter().enumerate() {
            let fraction = i as f32 / BARS as f32;
            let lit = current.is_some() && fraction < played;
            let key = key.clone();
            let mime = mime.clone();
            wave = wave.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("wave-{}-{i}", message.id).into(),
                    ))
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(current.is_some(), |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(key) = &key {
                                    this.seek(key, &mime, fraction, cx);
                                }
                                cx.stop_propagation();
                            }))
                    })
                    .child(
                        div()
                            .w(px(3.))
                            .h(relative(0.15 + 0.85 * level))
                            .rounded_full()
                            .bg(if lit {
                                played_bar
                            } else if current.is_some() {
                                fg.opacity(0.3)
                            } else {
                                fg.opacity(0.6)
                            }),
                    ),
            );
        }
        div()
            .my_1()
            .flex()
            .flex_col()
            .gap_1()
            .min_w(px(200.))
            .when(!attachment.voice, |d| {
                d.child(
                    div()
                        .t_name()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(attachment.name.clone()),
                )
            })
            .child(
                div().flex().items_center().gap_2().child(button).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(wave)
                        .child(div().t_meta().opacity(0.75).child(time)),
                ),
            )
            .into_any_element()
    }

    /// What replaces the composer while recording: cancel, the time and
    /// the microphone's loudness, and send.
    pub(super) fn render_recording(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(recording) = &self.media.recording else {
            return div().into_any_element();
        };
        let time = match recording.started {
            Some(started) => format_duration(started.elapsed().as_millis() as u64),
            None => "Waiting for the microphone…".to_owned(),
        };
        let loudest = recording.levels.iter().copied().fold(QUIET, f32::max);
        let recent = recording.levels.iter().rev().take(BARS).rev();
        let mut levels = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(28.))
            .flex_1()
            .overflow_hidden();
        for level in recent {
            levels = levels.child(
                div()
                    .w(px(3.))
                    .flex_none()
                    .h(relative(0.1 + 0.9 * (level / loudest).min(1.0)))
                    .rounded_full()
                    .bg(palette.foreground.opacity(0.6)),
            );
        }
        let send_hover = palette.primary_hover;
        div()
            .flex()
            .items_center()
            .gap_2()
            // The composer's own row: the same height and insets.
            .px_1()
            .py(px(4.))
            .child(
                icon_button_in(
                    "cancel-recording",
                    Icon::Trash,
                    18.,
                    palette.destructive,
                    "Discard the recording",
                    palette,
                    cx.listener(|this, _, _, cx| this.cancel_recording(cx)),
                )
                .size(crate::widgets::target_size(32.))
                .rounded_full(),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .h(crate::widgets::target_size(32.))
                    .px_3()
                    .rounded_full()
                    .bg(palette.muted)
                    .child(
                        div()
                            .size(px(10.))
                            .flex_none()
                            .rounded_full()
                            .bg(palette.destructive),
                    )
                    .child(
                        div()
                            .flex_none()
                            .t_body()
                            .text_color(palette.foreground)
                            .child(time),
                    )
                    .child(levels),
            )
            .child(
                icon_button_in(
                    "send-recording",
                    Icon::Send,
                    18.,
                    palette.primary_foreground,
                    "Send the voice message",
                    palette,
                    cx.listener(|this, _, _, cx| this.send_recording(cx)),
                )
                .size(crate::widgets::target_size(32.))
                .rounded_full()
                .colors(palette.primary, send_hover)
                .press(palette.primary_pressed),
            )
            .into_any_element()
    }
}

#[cfg(any(test, feature = "demo"))]
impl CaelumApp {
    /// Has a voice message of another conversation playing.
    pub(super) fn play_elsewhere(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.chat.read(cx).active_account.clone() else {
            return;
        };
        self.media.playing = Some(Playing {
            key: MediaKey {
                account,
                conversation: ConversationId("!elsewhere:example.org".into()),
                message_id: "1".into(),
                event_id: None,
            },
            thread: None,
            mime: "audio/ogg".into(),
            title: "Voice message from Ana".into(),
            status: Some(PlaybackStatus {
                position_ms: 4_000,
                duration_ms: Some(12_000),
                playing: true,
                finished: false,
            }),
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_a_share_of_the_size_or_the_bytes_so_far() {
        assert_eq!(progress(512, Some(2048)), "25%");
        assert_eq!(progress(2048, Some(2048)), "100%");
        assert_eq!(progress(0, Some(0)), caelum_core::format_size(0));
        assert_eq!(progress(1536, None), caelum_core::format_size(1536));
    }

    #[test]
    fn only_media_opens() {
        let file = |name: &str, mime: Option<&str>| Attachment {
            name: name.to_owned(),
            mime: mime.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            openable_mime(&file("clip.mp4", None)).as_deref(),
            Some("video/mp4")
        );
        assert_eq!(
            openable_mime(&file("x", Some("audio/ogg"))).as_deref(),
            Some("audio/ogg")
        );
        assert_eq!(openable_mime(&file("setup.exe", None)), None);
        assert_eq!(openable_mime(&file("page.html", None)), None);
        // The type decides, whatever the name says.
        assert_eq!(
            openable_mime(&file("photo.exe", Some("image/png"))).as_deref(),
            Some("image/png")
        );
    }

    #[test]
    fn waveforms_fill_the_bars() {
        assert_eq!(bars(&[], 4), vec![0.3; 4]);
        assert_eq!(bars(&[512, 256], 4), vec![1.0, 1.0, 0.5, 0.5]);
        let many: Vec<u16> = (0..100).map(|i| i * 10).collect();
        let shown = bars(&many, 10);
        assert_eq!(shown.len(), 10);
        assert_eq!(shown[9], 1.0);
        assert!(shown[0] < shown[5]);
    }
}
