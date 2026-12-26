// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The user interface of Anemo and Vireo, on every platform.
//!
//! The platform entry points create the GPUI application, then call
//! [`init`] and [`open_main_window`]. Platform-specific facts the UI needs
//! (safe-area insets, on-screen keyboard height) come in through
//! [`PlatformHooks`], so this crate does not depend on gpui-mobile.

mod about;
mod app;
mod drafts;
mod errors;
mod icons;
mod images;
pub mod ime;
mod keys;
mod layout;
mod login;
pub mod magnifier;
mod main_window;
mod mention;
mod motion;
mod pages;
mod rich;
mod security;
pub mod select_handles;
mod settings;
mod state;
mod theme;
mod widgets;
mod words;
pub mod zoom;

use std::rc::Rc;
use std::sync::Arc;

use caelum_core::{Notification, PushEndpoint};
use gpui::App;

pub use app::CaelumApp;
pub use icons::Assets;
pub(crate) use main_window::set_runs_on;
pub use main_window::{open_main_window, prepare_main_window, show_main_window};
pub use state::ChatState;

#[cfg(any(test, feature = "demo"))]
pub mod demo;
#[cfg(feature = "demo")]
pub use layout::simulated::set_touch;

/// Insets in logical pixels that content must avoid (status bar, notch,
/// navigation bar).
#[derive(Clone, Copy, Debug, Default)]
pub struct Insets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// Opens a web page in the browser.
pub type UrlOpener = Arc<dyn Fn(&str)>;

/// What the app the user has is called.
pub(crate) fn app_name() -> &'static str {
    caelum_core::app().name
}

/// What the user did with a message notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationAction {
    /// Activated it: open its conversation.
    Open,
    /// Pressed Reply where the notification takes no text: open its
    /// conversation to write there.
    Compose,
    /// Pressed Mark as read.
    MarkRead,
    /// Replied with this text from the notification itself.
    Reply(String),
    /// Took the call that it is about.
    Answer,
    /// Took it without opening its conversation: the device stays locked.
    Take,
    /// Turned the microphone off in the call that it is about, or on.
    Mute(bool),
    Decline,
}

/// A notification's tag and what the user did with it.
pub type NotificationResponse = (String, NotificationAction);

/// The ids of a notification's buttons, where the platform gives them ids.
pub const MARK_READ_ACTION: &str = "mark-read";
pub const REPLY_ACTION: &str = "reply";
pub const ANSWER_ACTION: &str = "answer";
pub const DECLINE_ACTION: &str = "decline";

/// Shows and removes system notifications. Each conversation or thread has at most
/// one, under its `tag`. It offers Mark as read and Reply; what the user does
/// with it comes back with the tag through
/// [`PlatformHooks::notification_actions`].
pub trait Notifier {
    /// Shows `notification`, replacing the one under the same tag.
    fn show(&self, tag: &str, notification: &Notification, cx: &mut App);
    /// Removes the notification under `tag`, if one is showing.
    fn dismiss(&self, tag: &str, cx: &mut App);
}

/// GPUI's own notifications, which have no pictures, for when the platform
/// hooks supply no notifier.
struct GpuiNotifier;

impl Notifier for GpuiNotifier {
    fn show(&self, tag: &str, notification: &Notification, cx: &mut App) {
        cx.show_system_notification(gpui::SystemNotification {
            tag: tag.to_owned().into(),
            title: notification.title.clone().into(),
            body: notification.body().into(),
            // Toasts through GPUI take no text: Reply opens the chat.
            actions: if notification.call {
                [(DECLINE_ACTION, "Decline"), (ANSWER_ACTION, "Answer")]
                    .map(|(id, label)| gpui::SystemNotificationAction {
                        id: id.into(),
                        label: label.into(),
                    })
                    .into()
            } else if notification.actionable {
                vec![
                    gpui::SystemNotificationAction {
                        id: MARK_READ_ACTION.into(),
                        label: "Mark as read".into(),
                    },
                    gpui::SystemNotificationAction {
                        id: REPLY_ACTION.into(),
                        label: "Reply".into(),
                    },
                ]
            } else {
                Vec::new()
            },
        });
    }

    fn dismiss(&self, tag: &str, cx: &mut App) {
        cx.dismiss_system_notification(tag).detach();
    }
}

/// Callbacks into the platform layer. Desktop leaves them unset.
#[derive(Clone, Default)]
pub struct PlatformHooks {
    pub safe_area: Option<Arc<dyn Fn() -> Insets>>,
    pub keyboard_height: Option<Arc<dyn Fn() -> f32>>,
    /// System Back gestures and button presses.
    pub back: Option<BackHooks>,
    /// Connects a focused field to the platform's soft keyboard.
    pub ime: Option<ime::Connect>,
    /// Shows the system's menu to cut, copy and paste beside text selected
    /// by touch.
    pub edit_menu: Option<ime::ShowEditMenu>,
    /// Draws the system's handles for the ends of text selected by touch.
    pub select_handles: Option<select_handles::DrawHandles>,
    /// Shows the system's magnifier over text being selected by touch.
    pub magnify: Option<magnifier::Magnify>,
    /// Opens a web page in the browser, where GPUI's `open_url` cannot.
    pub open_url: Option<UrlOpener>,
    /// Shows system notifications, where GPUI's do not fit the platform.
    pub notifier: Option<Rc<dyn Notifier>>,
    /// What the user did with notifications, by their tags.
    pub notification_actions: Option<async_channel::Receiver<NotificationResponse>>,
    /// Keeps the app connected while it is in the background, with `true`
    /// while any account is signed in (Android's foreground service).
    pub keep_alive: Option<Arc<dyn Fn(bool)>>,
    /// Staying connected while the app is closed (Android).
    pub background: Option<BackgroundHooks>,
    /// Going on without a window, and starting by itself (the desktop).
    pub running: Option<RunningHooks>,
    /// Puts a file saved at the path into the device's downloads under the
    /// name, and says where it went, where no dialog asks (Android).
    pub save_download: Option<DownloadSaver>,
    /// Wakes the app through UnifiedPush when something notifies while it
    /// does not run (Android).
    pub push: Option<PushHooks>,
    /// Plays audio and records voice messages. Without it, audio opens in
    /// another app and nothing records.
    pub audio: Option<Rc<dyn AudioDevice>>,
    /// Plays videos. Without it, they open in another app.
    pub video: Option<Rc<dyn VideoDevice>>,
    /// Opens a downloaded image, video or audio file in another app, where
    /// GPUI's `open_with_system` cannot (Android).
    pub open_file: Option<FileOpener>,
    /// Scans Matrix sign-in and device verification codes with the camera,
    /// where there is one.
    pub qr_scanner: Option<QrScanner>,
    /// Lets the user lock the accounts with a passphrase, where nothing else
    /// keeps the secrets (the browser); told when that changed.
    pub passphrase_changed: Option<Rc<dyn Fn()>>,
    /// Finds out where the device is, to share that.
    pub locate: Option<Locator>,
    /// Follows where the device goes, to share that for a while.
    pub follow_location: Option<caelum_core::LocationFollower>,
    /// Lets the user pick a file to send, where GPUI's `prompt_for_paths`
    /// cannot (the browser).
    pub pick_file: Option<FilePicker>,
    /// Takes part in calls. Without it, the user cannot call, and nobody
    /// who calls rings.
    pub calls: Option<Rc<dyn CallDevice>>,
}

/// See [`PlatformHooks::calls`].
pub trait CallDevice {
    /// What a call that starts now is to use.
    fn devices(&self) -> caelum_call::Devices;
    /// Rings, or stops ringing. It is told the same again.
    fn ring(&self, on: bool);
    /// A call goes on, or none anymore.
    fn in_call(&self, _call: Option<InCall>) {}
    /// Whether the others are heard through the loudspeaker, where the user
    /// can choose between that and holding the device to the ear.
    fn loudspeaker(&self) -> Option<bool> {
        None
    }
    fn set_loudspeaker(&self, _on: bool) {}
    /// Whether [`Self::switch_camera`] turns to another camera.
    fn has_other_camera(&self) -> bool {
        false
    }
    fn switch_camera(&self) {}
    /// Whether the user can share a screen.
    fn can_share_screen(&self) -> bool {
        self.devices().can_share_screen()
    }
}

/// The call that goes on, as the platform needs to know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InCall {
    /// Who or what it is with.
    pub name: String,
    /// The camera is on.
    pub pictures: bool,
    /// The microphone is off.
    pub muted: bool,
    /// They are connected, and hear each other.
    pub talks: bool,
    /// What the user should know of who could listen in.
    pub warning: Option<&'static str>,
    /// For a notification about it: [`NotificationAction::Decline`] with this
    /// tag hangs up.
    pub tag: String,
}

/// Where a dialog to save a file starts: the user's downloads, or their
/// home.
pub(crate) fn downloads_directory() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .map(|home| {
            let downloads = home.join("Downloads");
            if downloads.is_dir() { downloads } else { home }
        })
        .unwrap_or_default()
}

/// Lets the user pick one file, through the platform's picker or GPUI's
/// prompt; resolves to the file, `None` if they picked none, or an error
/// for the user.
pub(crate) fn pick_file<T>(
    hooks: &PlatformHooks,
    prompt: &str,
    cx: &mut gpui::Context<T>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<std::path::PathBuf>>>>>
{
    match &hooks.pick_file {
        Some(pick) => {
            let picked = pick();
            Box::pin(async move {
                match picked.recv().await {
                    Ok(Ok(path)) => Ok(Some(path)),
                    Ok(Err(e)) => Err(anyhow::anyhow!(e)),
                    Err(_) => Ok(None),
                }
            })
        }
        None => {
            let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(prompt.to_owned().into()),
            });
            Box::pin(async move {
                match picked.await {
                    Ok(Ok(Some(mut paths))) if !paths.is_empty() => Ok(Some(paths.remove(0))),
                    Ok(Ok(_)) | Err(_) => Ok(None),
                    Ok(Err(e)) => Err(e),
                }
            })
        }
    }
}

/// See [`PlatformHooks::locate`]. The receiver gets the place, or an error
/// for the user. It closes without either when the user does not allow it.
pub type Locator = Arc<dyn Fn() -> async_channel::Receiver<Result<caelum_core::Location, String>>>;

/// See [`PlatformHooks::pick_file`]. The receiver gets the picked file,
/// copied where [`caelum_core::fs`] reads it, or an error for the user. It
/// closes without either when the user picks nothing.
pub type FilePicker = Arc<dyn Fn() -> async_channel::Receiver<Result<std::path::PathBuf, String>>>;

#[derive(Clone)]
pub struct BackHooks {
    pub requested: async_channel::Receiver<()>,
    /// At the root, let the system handle Back itself.
    pub set_enabled: Rc<dyn Fn(bool)>,
}

/// See [`PlatformHooks::qr_scanner`].
#[derive(Clone)]
pub struct QrScanner {
    /// Opens the camera. The error is for the user.
    pub open: Arc<dyn Fn() -> Result<(), String>>,
    /// What each opening read: the code's bytes, or `None` when the user
    /// closed the camera without scanning one.
    pub scanned: async_channel::Receiver<Option<Vec<u8>>>,
    /// For the UI to show what the camera sees, where the platform does not
    /// do that itself (the desktop).
    pub view: Option<CameraView>,
    /// Whether there is a camera now, where one may be plugged in or out
    /// (the desktop). It may take a moment.
    pub is_there: Option<CameraCheck>,
}

/// See [`QrScanner::is_there`].
pub type CameraCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// See [`QrScanner::view`].
#[derive(Clone)]
pub struct CameraView {
    pub shows: async_channel::Receiver<CameraShows>,
    /// The user leaves. `scanned` answers that, if it did not answer yet.
    pub close: Rc<dyn Fn()>,
}

/// What to show of the camera.
pub enum CameraShows {
    Starting,
    Picture(VideoFrame),
    /// Why there is no picture, for the user.
    Problem(String),
    /// Nothing more: a code was scanned, or the user left.
    Closed,
}

/// See [`PlatformHooks::open_file`]: the file and its MIME type.
pub type FileOpener = Arc<dyn Fn(&std::path::Path, &str) -> Result<(), String>>;

/// Where playback stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackStatus {
    pub position_ms: u64,
    /// How long the file plays, when known.
    pub duration_ms: Option<u64>,
    pub playing: bool,
    /// It played to the end.
    pub finished: bool,
}

/// What audio takes a while for, as browsers ask the user first. It goes on
/// only while it is awaited.
pub type AudioTask<T> = std::pin::Pin<Box<dyn Future<Output = Result<T, String>>>>;

/// The platform's audio: one file playing and one recording at a time.
pub trait AudioDevice {
    /// Plays the file from its start, stopping what played before.
    fn play(&self, path: &std::path::Path) -> Result<(), String>;
    fn pause(&self);
    fn resume(&self);
    /// Stops playing and forgets the file.
    fn stop(&self);
    fn seek(&self, position_ms: u64);
    /// Where the file playing stands, or `None` when none plays.
    fn status(&self) -> Option<PlaybackStatus>;
    /// Why the file does not play after all, if that showed only once it was
    /// to: [`Self::status`] is `None` then.
    fn problem(&self) -> Option<String> {
        None
    }
    /// The extension of the files recordings are saved in, which says
    /// their format, such as `ogg`.
    fn recording_extension(&self) -> String;
    /// Starts recording a voice message into a file at `path`. The error
    /// is for the user, such as that the microphone may not be used. If
    /// the recording is cancelled before this is done, it does not start.
    fn start_recording(&self, path: &std::path::Path) -> AudioTask<()>;
    /// The loudest the microphone was since this was last asked, from 0 to
    /// 1.
    fn level(&self) -> f32;
    /// Ends the recording, and says how long it is in milliseconds once its
    /// file is there.
    fn finish_recording(&self) -> AudioTask<u64>;
    /// Ends the recording and deletes its file.
    fn cancel_recording(&self);
}

/// See [`PlatformHooks::video`].
pub trait VideoDevice {
    /// Opens the file and starts playing it. Loading goes on in the
    /// background, and what goes wrong there shows in
    /// [`VideoPlayer::status`]. The errors are for the user.
    fn open(&self, path: &std::path::Path, mime: &str) -> Result<Rc<dyn VideoPlayer>, String>;
    /// Whether it can play a video still downloading.
    fn plays_early(&self) -> bool {
        false
    }
    /// Plays a video still downloading, as far as it is here. Only asked
    /// where [`Self::plays_early`].
    fn open_arriving(
        &self,
        _file: Arc<caelum_core::Arriving>,
        _mime: &str,
    ) -> Result<Rc<dyn VideoPlayer>, String> {
        Err("this player needs the whole file".to_owned())
    }
}

/// A video, which stops once this is dropped.
pub trait VideoPlayer {
    /// Goes on, or starts again from the start once it finished.
    fn play(&self);
    fn pause(&self);
    /// Goes to a position, and stays paused if it is. The picture there
    /// comes either way.
    fn seek(&self, position_ms: u64);
    fn set_muted(&self, muted: bool);
    fn status(&self) -> VideoStatus;
    /// The picture to show now, if it is another than the last one this
    /// gave. `fit` is how large it shows, in the screen's pixels: a larger
    /// one is a waste. Asked for often while the video plays.
    fn frame(&self, fit: (u32, u32)) -> Option<VideoFrame>;
}

/// Where a video stands.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoStatus {
    pub playback: PlaybackStatus,
    /// The picture to go on with is not there yet.
    pub loading: bool,
    pub muted: bool,
    /// Width and height in pixels as it shows, once known.
    pub size: Option<(u32, u32)>,
    /// Why it cannot play.
    pub error: Option<String>,
}

/// A picture of a video.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// Four bytes a pixel: blue, green, red and alpha.
    pub bgra: Vec<u8>,
}

/// See [`PushHooks::register`].
pub type PushRegistrar = Arc<dyn Fn(&str, bool)>;

/// See [`PushHooks::key`].
pub type PushKeySetter = Arc<dyn Fn(&str, Option<&str>)>;

/// See [`PlatformHooks::push`].
#[derive(Clone)]
pub struct PushHooks {
    /// Asks for a push endpoint for the account (`true`), or gives its
    /// endpoint up (`false`).
    pub register: PushRegistrar,
    /// The key the account's pushes are signed with (VAPID, base64url), or
    /// none, to register its endpoint with from now on.
    pub key: PushKeySetter,
    /// Endpoints as the platform gets them: the account, and its endpoint or
    /// `None` once it has none.
    pub endpoints: async_channel::Receiver<(String, Option<PushEndpoint>)>,
}

/// See [`PlatformHooks::background`]. The choice is the device's, for all
/// its accounts.
#[derive(Clone)]
pub struct BackgroundHooks {
    pub state: Arc<dyn Fn() -> BackgroundState>,
    /// Chooses whether to stay connected, which may ask the user to lift
    /// battery limits.
    pub set: Arc<dyn Fn(bool)>,
    /// Asks the user to lift battery limits.
    pub ask_unrestricted: Arc<dyn Fn()>,
    /// Asks the user to let the app see where the device is while closed.
    pub ask_to_follow: Arc<dyn Fn()>,
}

/// How messages can arrive while the app is closed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackgroundState {
    /// The accounts stay connected.
    pub stay_connected: bool,
    /// The user chose whether they do.
    pub decided: bool,
    /// Something on the device can wake the app instead (a UnifiedPush
    /// distributor).
    pub push: bool,
    /// The name of the app that does, once it took the accounts.
    pub push_app: Option<String>,
    /// The system does not limit what the app does in the background.
    pub unrestricted: bool,
    /// The system tells the app where the device is then, too.
    pub follows: bool,
    /// So accounts go on sharing the user's live location, whether or not
    /// they stay connected.
    pub shares: bool,
}

/// See [`PlatformHooks::running`]. The choices are the computer's, for all
/// its accounts.
#[derive(Clone)]
pub struct RunningHooks {
    pub state: Rc<dyn Fn() -> RunningState>,
    /// Chooses whether Caelum goes on once its window closes. The errors are
    /// for the user.
    pub set_after_close: Rc<dyn Fn(bool) -> Result<(), String>>,
    /// Chooses whether Caelum starts, without its window, when the user signs
    /// in to the computer.
    pub set_at_login: Rc<dyn Fn(bool) -> Result<(), String>>,
    /// The window closed and Caelum goes on. Returns whether the user is yet
    /// to be told so.
    pub closed: Rc<dyn Fn() -> bool>,
}

/// What Caelum does on the desktop without its window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunningState {
    pub after_close: bool,
    pub at_login: bool,
    /// An icon brings the window back and quits: the tray's, or the Dock's.
    pub icon: bool,
}

/// See [`PlatformHooks::save_download`].
pub type DownloadSaver =
    Arc<dyn Fn(&std::path::Path, &str) -> Result<String, String> + Send + Sync>;

impl PlatformHooks {
    /// Opens a web page in the user's browser.
    pub fn open_url(&self, url: &str, cx: &App) {
        match &self.open_url {
            Some(open) => open(url),
            None => cx.open_url(url),
        }
    }

    /// The safe-area insets in UI pixels, which [`zoom::px`] takes.
    pub fn safe_area(&self) -> Insets {
        let insets: Insets = self.safe_area.as_ref().map(|f| f()).unwrap_or_default();
        let zoom = zoom::factor();
        Insets {
            top: insets.top / zoom,
            bottom: insets.bottom / zoom,
            left: insets.left / zoom,
            right: insets.right / zoom,
        }
    }

    /// The on-screen keyboard's height in UI pixels, which [`zoom::px`]
    /// takes.
    pub fn keyboard_height(&self) -> f32 {
        self.keyboard_height.as_ref().map(|f| f()).unwrap_or(0.) / zoom::factor()
    }

    /// Pads a full-window overlay so the dialog it centers keeps `margin`
    /// clear of the status and navigation bars and of the keyboard. The
    /// overlay itself still covers the whole window, bars included.
    pub(crate) fn pad_dialog<E: gpui::Styled>(&self, overlay: E, margin: f32) -> E {
        let insets = self.safe_area();
        overlay
            .pt(zoom::px(margin + insets.top))
            .pb(zoom::px(margin + insets.bottom + self.keyboard_height()))
            .pl(zoom::px(margin + insets.left))
            .pr(zoom::px(margin + insets.right))
    }

    /// Chooses whether the accounts stay connected while the app is closed.
    pub(crate) fn stay_connected(&self, on: bool, chat: &gpui::Entity<ChatState>, cx: &mut App) {
        if let Some(background) = &self.background {
            (background.set)(on);
            self.update_background(chat, cx);
        }
    }

    /// Has the state know how messages arrive while the app is closed, which
    /// may have changed in the system's settings.
    pub(crate) fn update_background(&self, chat: &gpui::Entity<ChatState>, cx: &mut App) {
        let state = self.background.as_ref().map(|b| (b.state)());
        chat.update(cx, |chat, cx| {
            if chat.background != state {
                chat.background = state;
                cx.notify();
            }
        });
    }

    /// Whether accounts go on without the window once the app closes.
    fn stays_connected(&self) -> bool {
        self.background.as_ref().is_some_and(|b| {
            let state = (b.state)();
            state.stay_connected || state.shares
        })
    }

    /// Whether Caelum goes on once its window closes (the desktop).
    pub(crate) fn runs_on(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| (r.state)().after_close)
    }

    /// Shows or removes the system notification that `event` is about, if it
    /// is about one.
    pub(crate) fn follow_notifications(&self, event: &state::ChatEvent, cx: &mut App) {
        let Some(notifier) = &self.notifier else {
            return;
        };
        match event {
            state::ChatEvent::Notify(account, notification) => {
                let tag = caelum_core::notification_tag(
                    account,
                    &notification.conversation,
                    notification.thread.as_deref(),
                );
                notifier.show(&tag, notification, cx);
            }
            state::ChatEvent::DismissNotification(account, conversation, thread) => {
                let tag = caelum_core::notification_tag(account, conversation, thread.as_deref());
                notifier.dismiss(&tag, cx);
            }
            _ => {}
        }
    }

    pub fn keep_alive(&self, on: bool) {
        if let Some(keep_alive) = &self.keep_alive {
            keep_alive(on);
        }
    }
}

/// Tells whether the system is light or dark, which the theme follows unless
/// the user chose one.
pub fn set_appearance(appearance: gpui::WindowAppearance, cx: &mut App) {
    theme::apply(appearance, cx);
}

/// Calls `f` with whether the theme is dark and its background color, now
/// and whenever the theme changes, for system bars drawn around the window.
pub fn observe_theme(f: impl Fn(bool, gpui::Rgba) + 'static, cx: &mut App) {
    let report = move |cx: &mut App| {
        let palette = theme::Palette::get(cx);
        f(palette.dark, palette.background.into());
    };
    report(cx);
    cx.observe_global::<gpui_base::Theme>(report).detach();
}

/// Global setup; call once before opening windows.
pub fn init(cx: &mut App) {
    gpui_base::init(cx);
    app::bind_keys(cx);
    theme::apply(cx.window_appearance(), cx);
    theme::apply_ui_font(cx);
}
