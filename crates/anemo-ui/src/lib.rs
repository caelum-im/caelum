//! The Anemo user interface, shared by the desktop and Android builds.
//!
//! The platform entry points create the GPUI application, then call
//! [`init`] and [`open_main_window`]. Platform-specific facts the UI needs
//! (safe-area insets, on-screen keyboard height) come in through
//! [`PlatformHooks`], so this crate does not depend on gpui-mobile.

mod app;
mod drafts;
mod errors;
mod icons;
mod images;
pub mod ime;
mod keys;
mod login;
mod mention;
mod motion;
mod rich;
mod security;
mod settings;
mod state;
mod theme;
mod widgets;
pub mod zoom;

use std::rc::Rc;
use std::sync::Arc;

use anemo_core::{AccountId, ConversationId, Notification, PushEndpoint, Storage};
use gpui::{App, AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};

pub use app::AnemoApp;
pub use icons::Assets;
pub use state::ChatState;

#[cfg(feature = "demo")]
pub mod demo;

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

/// The application's identity towards the operating system: its desktop
/// entry, macOS bundle identifier, Windows AppUserModelID and notification source.
pub const APP_ID: &str = "im.anemo.Anemo";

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
}

/// A notification's tag and what the user did with it.
pub type NotificationResponse = (String, NotificationAction);

/// The ids of a notification's buttons, where the platform gives them ids.
pub const MARK_READ_ACTION: &str = "mark-read";
pub const REPLY_ACTION: &str = "reply";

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

/// GPUI handles Windows toasts and macOS Notification Center when the
/// platform hooks supply no notifier.
struct GpuiNotifier;

impl Notifier for GpuiNotifier {
    fn show(&self, tag: &str, notification: &Notification, cx: &mut App) {
        cx.show_system_notification(gpui::SystemNotification {
            tag: tag.to_owned().into(),
            title: notification.title.clone().into(),
            body: notification.body().into(),
            // Toasts through GPUI take no text: Reply opens the chat.
            actions: if notification.actionable {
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

/// Keep two-part tags compatible with existing room notifications. A third
/// field carries the thread through Android process death as well as live taps.
pub fn notification_tag(
    account: &AccountId,
    conversation: &ConversationId,
    thread: Option<&str>,
) -> String {
    let mut tag = format!("{}\n{}", account.0, conversation.0);
    if let Some(root) = thread {
        tag.push('\n');
        tag.push_str(root);
    }
    tag
}

/// What of a conversation was read between two of its states, whose
/// notifications can go: `None` for its own timeline, the root of each
/// thread read. Reading one thread elsewhere can leave the rest unread.
pub fn read_between(
    old: &anemo_core::Conversation,
    new: &anemo_core::Conversation,
) -> Vec<Option<String>> {
    let main_unread =
        |c: &anemo_core::Conversation| c.unread > c.thread_unread.values().sum::<u64>();
    let mut read = Vec::new();
    if main_unread(old) && !main_unread(new) {
        read.push(None);
    }
    for root in old.thread_unread.keys() {
        if !new.thread_unread.contains_key(root) {
            read.push(Some(root.clone()));
        }
    }
    read
}

pub fn parse_notification_tag(tag: &str) -> Option<(AccountId, ConversationId, Option<String>)> {
    let mut fields = tag.splitn(3, '\n');
    let account = AccountId(fields.next()?.to_owned());
    let conversation = ConversationId(fields.next()?.to_owned());
    Some((account, conversation, fields.next().map(str::to_owned)))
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
    /// Scans Matrix sign-in and device verification codes with the camera, where there is one (Android and the
    /// browser).
    pub qr_scanner: Option<QrScanner>,
    /// Lets the user lock the accounts with a passphrase, where nothing else
    /// keeps the secrets (the browser); told when that changed.
    pub passphrase_changed: Option<Rc<dyn Fn()>>,
    /// Lets the user pick a file to send, where GPUI's `prompt_for_paths`
    /// cannot (the browser).
    pub pick_file: Option<FilePicker>,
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

/// See [`PlatformHooks::pick_file`]. The receiver gets the picked file,
/// copied where [`anemo_core::fs`] reads it, or an error for the user. It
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
    /// The extension of the files recordings are saved in, which says
    /// their format, such as `ogg`.
    fn recording_extension(&self) -> String;
    /// Starts recording a voice message into a file at `path`. The error
    /// is for the user, such as that the microphone may not be used.
    fn start_recording(&self, path: &std::path::Path) -> Result<(), String>;
    /// The loudest the microphone was since this was last asked, from 0 to
    /// 1.
    fn level(&self) -> f32;
    /// Ends the recording, and says how long it is in milliseconds.
    fn finish_recording(&self) -> Result<u64, String>;
    /// Ends the recording and deletes its file.
    fn cancel_recording(&self);
}

/// See [`PlatformHooks::video`].
pub trait VideoDevice {
    /// Opens the file and starts playing it. Loading goes on in the
    /// background, and what goes wrong there shows in
    /// [`VideoPlayer::status`]. The errors are for the user.
    fn open(&self, path: &std::path::Path, mime: &str) -> Result<Rc<dyn VideoPlayer>, String>;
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
}

/// How messages can arrive while the app is closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackgroundState {
    /// The accounts stay connected.
    pub stay_connected: bool,
    /// The user chose whether they do.
    pub decided: bool,
    /// Something on the device can wake the app instead (a UnifiedPush
    /// distributor).
    pub push: bool,
    /// The system does not limit what the app does in the background.
    pub unrestricted: bool,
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

    /// Whether the accounts go on without the window once the app closes.
    fn stays_connected(&self) -> bool {
        self.background
            .as_ref()
            .is_some_and(|b| (b.state)().stay_connected)
    }

    pub fn keep_alive(&self, on: bool) {
        if let Some(keep_alive) = &self.keep_alive {
            keep_alive(on);
        }
    }
}

/// Switches between the light and dark theme.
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

/// The window's own icon, which X11 shows when no desktop entry matches the
/// window's class. Wayland has none: compositors find the icon through the
/// desktop entry named after the app id (`scripts/install-linux.sh`).
fn window_icon() -> Option<Arc<image::RgbaImage>> {
    const PNG: &[u8] = include_bytes!("../../anemo-desktop/linux/icons/im.anemo.Anemo-128.png");
    image::load_from_memory_with_format(PNG, image::ImageFormat::Png)
        .inspect_err(|e| log::warn!("cannot decode the window icon: {e}"))
        .ok()
        .map(|icon| Arc::new(icon.into_rgba8()))
}

/// Opens the main window. `fullscreen` is for phones, where the system owns
/// the window size. GPUI opens windows on a later tick: the task finishes
/// once the window is open.
pub fn open_main_window(
    storage: Storage,
    mut hooks: PlatformHooks,
    fullscreen: bool,
    cx: &mut App,
) -> gpui::Task<anyhow::Result<()>> {
    cx.set_app_identity(APP_ID, "Anemo");
    if hooks.notifier.is_none() {
        hooks.notifier = Some(Rc::new(GpuiNotifier));
        let (actions_tx, actions) = async_channel::unbounded();
        cx.on_system_notification_response(move |response, _| {
            let action = match response.action_id.as_deref() {
                Some(MARK_READ_ACTION) => NotificationAction::MarkRead,
                Some(REPLY_ACTION) => NotificationAction::Compose,
                _ => NotificationAction::Open,
            };
            actions_tx.try_send((response.tag.to_string(), action)).ok();
        });
        hooks.notification_actions = Some(actions);
    }
    let can_scan_qr = hooks.qr_scanner.is_some();
    let chat = cx.new(|cx| ChatState::with_camera(storage, can_scan_qr, cx));
    let options = if fullscreen {
        WindowOptions {
            window_bounds: None,
            ..Default::default()
        }
    } else {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1100.), px(720.)),
                cx,
            ))),
            window_min_size: Some(size(px(360.), px(480.))),
            app_id: Some(APP_ID.into()),
            icon: window_icon(),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Anemo".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    };
    zoom::handle_actions(chat.downgrade(), cx);
    let shutdown_chat = chat.clone();
    let quit_hooks = hooks.clone();
    // GPUI waits up to its SHUTDOWN_TIMEOUT (200 ms) for this.
    cx.on_app_quit(move |cx| {
        // Notifications would outlive the app that opens their chats,
        // unless its accounts go on in the background.
        let stays = quit_hooks.stays_connected();
        let notified = shutdown_chat.update(cx, |chat, _| chat.take_notified());
        if let Some(notifier) = &quit_hooks.notifier
            && !stays
        {
            for (account, conversation, thread) in notified {
                notifier.dismiss(
                    &notification_tag(&account, &conversation, thread.as_deref()),
                    cx,
                );
            }
        }
        if !stays {
            quit_hooks.keep_alive(false);
        }
        shutdown_chat.update(cx, |chat, _| chat.shutdown())
    })
    .detach();
    // Everything in the window, overlays included, inherits the root's font.
    let font = gpui_base::Theme::global(cx).tokens.typography.sans;
    let window = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| AnemoApp::new(chat, hooks, window, cx));
        cx.new(|cx| gpui::Styled::font_family(gpui_base::Root::new(view, window, cx), font))
    });
    cx.spawn(async move |cx| {
        window.await?;
        cx.update(|cx| {
            keys::install(cx);
            cx.activate(true);
        });
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_tags_name_their_conversation() {
        let account = AccountId("xmpp-1".into());
        let conversation = ConversationId("room@conference.example.org".into());
        let threaded = notification_tag(&account, &conversation, Some("$root:example.org"));
        assert_eq!(
            parse_notification_tag(&threaded),
            Some((
                account.clone(),
                conversation.clone(),
                Some("$root:example.org".into())
            ))
        );
        let tag = notification_tag(&account, &conversation, None);
        assert_eq!(
            parse_notification_tag(&tag),
            Some((account, conversation, None))
        );
        assert_eq!(parse_notification_tag("no separator"), None);
    }
}
