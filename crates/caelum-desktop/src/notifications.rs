// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Notifications over the freedesktop notification service on D-Bus, one
//! per conversation: a new message replaces its conversation's notification,
//! and reading the conversation closes it. Each offers Mark as read and
//! Reply: servers with KDE's inline replies take the reply in the
//! notification, elsewhere Reply opens the conversation. GPUI's own Linux
//! notifications can do none of this, and hold a thread for each
//! notification until it closes.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use caelum_core::{Notification, app};
use caelum_ui::{
    ANSWER_ACTION, DECLINE_ACTION, MARK_READ_ACTION, NotificationAction, NotificationResponse,
    Notifier, REPLY_ACTION,
};
use futures_util::StreamExt as _;
use futures_util::stream;
use gpui::App;
use zbus::zvariant::Value;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;

    /// KDE's inline reply, for servers with the `inline-reply` capability.
    #[zbus(signal)]
    fn notification_replied(&self, id: u32, text: String) -> zbus::Result<()>;
}

/// The action key the notification body sends when clicked.
const DEFAULT_ACTION: &str = "default";
/// The action key of a reply typed in the notification, on servers with
/// the `inline-reply` capability.
const INLINE_REPLY_ACTION: &str = "inline-reply";

enum Command {
    Show {
        tag: String,
        title: String,
        body: String,
        actionable: bool,
        /// Someone calls.
        call: bool,
        sound: bool,
        /// The sender's picture, as PNG.
        picture: Option<Arc<Vec<u8>>>,
    },
    Dismiss(String),
}

/// Talks to the notification service from a thread of its own.
pub struct LinuxNotifier {
    commands: Sender<Command>,
}

impl LinuxNotifier {
    /// Starts the notifier; what the user does with notifications arrives
    /// on the receiver.
    pub fn start() -> (Rc<dyn Notifier>, Receiver<NotificationResponse>) {
        let (commands, commands_rx) = async_channel::unbounded();
        let (actions_tx, actions) = async_channel::unbounded();
        let spawned = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                let served = async_io::block_on(async {
                    let connection = zbus::Connection::session().await?;
                    serve(&connection, commands_rx, actions_tx).await
                });
                if let Err(e) = served {
                    log::warn!("no desktop notifications: {e}");
                }
            });
        if let Err(e) = spawned {
            log::warn!("no desktop notifications: {e}");
        }
        (Rc::new(Self { commands }), actions)
    }
}

impl Notifier for LinuxNotifier {
    fn show(&self, tag: &str, notification: &Notification, _: &mut App) {
        self.commands
            .try_send(Command::Show {
                tag: tag.to_owned(),
                title: notification.title.clone(),
                body: notification.body(),
                actionable: notification.actionable,
                call: notification.call,
                sound: notification.sound,
                picture: notification.picture.clone(),
            })
            .ok();
    }

    fn dismiss(&self, tag: &str, _: &mut App) {
        self.commands
            .try_send(Command::Dismiss(tag.to_owned()))
            .ok();
    }
}

enum Event {
    Command(Command),
    Invoked(u32, String),
    Replied(u32, String),
    Closed(u32),
}

async fn serve(
    connection: &zbus::Connection,
    commands: Receiver<Command>,
    actions: Sender<NotificationResponse>,
) -> zbus::Result<()> {
    let proxy = NotificationsProxy::new(connection).await?;
    let capabilities = proxy.get_capabilities().await.unwrap_or_default();
    let markup = capabilities.iter().any(|c| c == "body-markup");
    let inline_reply = capabilities.iter().any(|c| c == INLINE_REPLY_ACTION);
    // Key and label pairs. The body's default action shows no button.
    let buttons = [
        DEFAULT_ACTION,
        "Open",
        MARK_READ_ACTION,
        "Mark as read",
        if inline_reply {
            INLINE_REPLY_ACTION
        } else {
            REPLY_ACTION
        },
        "Reply",
    ];
    let call_buttons = [
        DEFAULT_ACTION,
        "Open",
        ANSWER_ACTION,
        "Answer",
        DECLINE_ACTION,
        "Decline",
    ];
    let invoked = proxy
        .receive_action_invoked()
        .await?
        .filter_map(|signal| async move {
            let args = signal.args().ok()?;
            Some(Event::Invoked(args.id, args.action_key))
        });
    let closed = proxy
        .receive_notification_closed()
        .await?
        .filter_map(|signal| async move { Some(Event::Closed(signal.args().ok()?.id)) });
    let replied = proxy
        .receive_notification_replied()
        .await?
        .filter_map(|signal| async move {
            let args = signal.args().ok()?;
            Some(Event::Replied(args.id, args.text))
        });
    let mut events = stream::select_all([
        commands.map(Event::Command).boxed(),
        invoked.boxed(),
        replied.boxed(),
        closed.boxed(),
    ]);
    // The server's id of each conversation's notification, and back.
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut tags: HashMap<u32, String> = HashMap::new();
    while let Some(event) = events.next().await {
        match event {
            Event::Command(Command::Show {
                tag,
                title,
                body,
                actionable,
                call,
                sound,
                picture,
            }) => {
                let buttons = if call {
                    &call_buttons[..]
                } else if actionable {
                    &buttons[..]
                } else {
                    &buttons[..2]
                };
                let replaces = ids.get(&tag).copied().unwrap_or(0);
                let body = if markup { escape(&body) } else { body };
                let mut hints = HashMap::from([
                    ("desktop-entry", Value::from(app().id)),
                    (
                        "category",
                        Value::from(if call { "call.incoming" } else { "im.received" }),
                    ),
                    match sound {
                        true => ("sound-name", Value::from("message-new-instant")),
                        false => ("suppress-sound", Value::from(true)),
                    },
                ]);
                if call {
                    // It stays until it is answered, over full screens too.
                    hints.insert("urgency", Value::from(2u8));
                    hints.insert("resident", Value::from(true));
                }
                if let Some(image) = picture.and_then(|png| image_data(&png)) {
                    hints.insert("image-data", image);
                }
                if actionable && inline_reply {
                    hints.insert(
                        "x-kde-reply-placeholder-text",
                        Value::from(format!("Reply to {title}")),
                    );
                }
                match proxy
                    .notify(app().name, replaces, "", &title, &body, buttons, hints, -1)
                    .await
                {
                    Ok(id) => {
                        if replaces != 0 && replaces != id {
                            tags.remove(&replaces);
                        }
                        ids.insert(tag.clone(), id);
                        tags.insert(id, tag);
                    }
                    Err(e) => log::warn!("showing a notification: {e}"),
                }
            }
            Event::Command(Command::Dismiss(tag)) => {
                if let Some(id) = ids.remove(&tag) {
                    tags.remove(&id);
                    if let Err(e) = proxy.close_notification(id).await {
                        log::debug!("closing a notification: {e}");
                    }
                }
            }
            // Signals reach every client; only ids this one holds count.
            Event::Invoked(id, key) => {
                let action = match key.as_str() {
                    DEFAULT_ACTION | "Open" => NotificationAction::Open,
                    MARK_READ_ACTION => NotificationAction::MarkRead,
                    REPLY_ACTION => NotificationAction::Compose,
                    ANSWER_ACTION => NotificationAction::Answer,
                    DECLINE_ACTION => NotificationAction::Decline,
                    _ => continue,
                };
                if let Some(tag) = tags.get(&id) {
                    actions.try_send((tag.clone(), action)).ok();
                }
            }
            Event::Replied(id, text) => {
                if let Some(tag) = tags.get(&id) {
                    actions
                        .try_send((tag.clone(), NotificationAction::Reply(text)))
                        .ok();
                }
            }
            Event::Closed(id) => {
                if let Some(tag) = tags.remove(&id) {
                    ids.remove(&tag);
                }
            }
        }
    }
    Ok(())
}

/// A picture as the `image-data` hint takes it: width, height, bytes in a
/// row, whether it has transparency, bits per channel, channels, and pixels.
fn image_data(png: &[u8]) -> Option<Value<'static>> {
    let (width, height, pixels) = caelum_image::png_pixels(png)
        .inspect_err(|e| log::debug!("a notification's picture: {e:#}"))
        .ok()?;
    let (width, height) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    Some(Value::from((
        width,
        height,
        width.checked_mul(4)?,
        true,
        8i32,
        4i32,
        pixels,
    )))
}

/// Escapes text for servers that read the body as markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command as Process, Stdio};
    use std::sync::Mutex;
    use std::time::Duration;

    use zbus::object_server::SignalEmitter;

    use super::*;

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape("a <b> & c"), "a &lt;b&gt; &amp; c");
    }

    const PICTURE: &[u8] = include_bytes!("../../caelum-image/tests/images/two.png");

    /// The width, height and row length of a picture, and how many bytes
    /// it has.
    type Size = (i32, i32, i32, usize);

    /// A notification server that records its calls.
    struct Server {
        calls: Arc<Mutex<Vec<String>>>,
        /// The action keys and labels of the latest notification.
        actions: Arc<Mutex<Vec<String>>>,
        /// The size of its picture.
        picture: Arc<Mutex<Option<Size>>>,
        last: u32,
    }

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Server {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &mut self,
            _app_name: &str,
            replaces_id: u32,
            _app_icon: &str,
            summary: &str,
            body: &str,
            actions: Vec<String>,
            hints: HashMap<String, zbus::zvariant::OwnedValue>,
            _expire_timeout: i32,
        ) -> u32 {
            let id = if replaces_id == 0 {
                self.last += 1;
                self.last
            } else {
                replaces_id
            };
            let entry = String::try_from(hints["desktop-entry"].clone()).unwrap();
            assert_eq!(
                hints.contains_key("x-kde-reply-placeholder-text"),
                actions.iter().any(|a| a == INLINE_REPLY_ACTION)
            );
            *self.actions.lock().unwrap() = actions;
            *self.picture.lock().unwrap() = hints.get("image-data").map(|hint| {
                type ImageData = (i32, i32, i32, bool, i32, i32, Vec<u8>);
                let image = ImageData::try_from(hint.try_clone().unwrap()).unwrap();
                assert_eq!((image.3, image.4, image.5), (true, 8, 4));
                (image.0, image.1, image.2, image.6.len())
            });
            self.calls
                .lock()
                .unwrap()
                .push(format!("show {id} {entry} {summary}: {body}"));
            id
        }

        fn close_notification(&mut self, id: u32) {
            self.calls.lock().unwrap().push(format!("close {id}"));
        }

        fn get_capabilities(&self) -> Vec<String> {
            vec![
                "body".into(),
                "body-markup".into(),
                "actions".into(),
                "inline-reply".into(),
            ]
        }

        #[zbus(signal)]
        async fn action_invoked(
            emitter: &SignalEmitter<'_>,
            id: u32,
            action_key: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn notification_replied(
            emitter: &SignalEmitter<'_>,
            id: u32,
            text: &str,
        ) -> zbus::Result<()>;
    }

    /// A message bus of the test's own, away from the user's session.
    pub(crate) struct Bus(std::process::Child);

    impl Bus {
        pub(crate) fn start() -> Option<(Self, String)> {
            let mut daemon = Process::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .ok()?;
            let mut address = String::new();
            BufReader::new(daemon.stdout.take()?)
                .read_line(&mut address)
                .ok()?;
            Some((Self(daemon), address.trim().to_owned()))
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn notifications_replace_close_and_answer_over_dbus() {
        let Some((_bus, address)) = Bus::start() else {
            eprintln!("skipped: dbus-daemon is not installed");
            return;
        };
        async_io::block_on(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let actions = Arc::new(Mutex::new(Vec::new()));
            let picture = Arc::new(Mutex::new(None));
            let server = Server {
                picture: picture.clone(),
                calls: calls.clone(),
                actions: actions.clone(),
                last: 0,
            };
            let server = zbus::connection::Builder::address(address.as_str())
                .unwrap()
                .name("org.freedesktop.Notifications")
                .unwrap()
                .serve_at("/org/freedesktop/Notifications", server)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = zbus::connection::Builder::address(address.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            let (commands, commands_rx) = async_channel::unbounded();
            let (answered_tx, answered) = async_channel::unbounded();
            // It serves until the process ends, as the real one does.
            std::thread::spawn(move || {
                async_io::block_on(serve(&client, commands_rx, answered_tx)).unwrap()
            });
            let next_answer = || async {
                let answer = futures_util::future::select(
                    Box::pin(answered.recv()),
                    Box::pin(async_io::Timer::after(Duration::from_secs(5))),
                )
                .await;
                match answer {
                    futures_util::future::Either::Left((answer, _)) => answer.unwrap(),
                    futures_util::future::Either::Right(_) => panic!("no answer came through"),
                }
            };
            let show = |tag: &str, title: &str, body: &str, actionable: bool| {
                commands
                    .try_send(Command::Show {
                        tag: tag.into(),
                        title: title.into(),
                        body: body.into(),
                        actionable,
                        call: tag == "call",
                        sound: actionable,
                        picture: (tag == "b").then(|| Arc::new(PICTURE.to_vec())),
                    })
                    .unwrap()
            };
            let calls_until = |count: usize| {
                let calls = calls.clone();
                async move {
                    for _ in 0..250 {
                        if calls.lock().unwrap().len() >= count {
                            break;
                        }
                        async_io::Timer::after(Duration::from_millis(20)).await;
                    }
                    calls.lock().unwrap().clone()
                }
            };
            let entry = app().id;

            // A conversation's new message replaces its notification, with
            // the body escaped for a server that reads markup.
            show("a", "Alice", "Hi <3", true);
            show("a", "Alice", "Again", true);
            show("b", "Bob", "Yo", true);
            assert_eq!(
                calls_until(3).await,
                [
                    format!("show 1 {entry} Alice: Hi &lt;3"),
                    format!("show 1 {entry} Alice: Again"),
                    format!("show 2 {entry} Bob: Yo"),
                ]
            );
            assert_eq!(*picture.lock().unwrap(), Some((16, 16, 64, 16 * 64)));
            // The server takes replies in the notification.
            assert_eq!(
                *actions.lock().unwrap(),
                [
                    "default",
                    "Open",
                    "mark-read",
                    "Mark as read",
                    "inline-reply",
                    "Reply"
                ]
            );

            // Clicking a notification sends its tag; clicks on other
            // clients' notifications are not this one's.
            let emitter = server
                .object_server()
                .interface::<_, Server>("/org/freedesktop/Notifications")
                .await
                .unwrap();
            Server::action_invoked(emitter.signal_emitter(), 99, DEFAULT_ACTION)
                .await
                .unwrap();
            Server::action_invoked(emitter.signal_emitter(), 2, DEFAULT_ACTION)
                .await
                .unwrap();
            assert_eq!(next_answer().await, ("b".into(), NotificationAction::Open));

            // Its buttons mark it read, and replies come with their text.
            Server::action_invoked(emitter.signal_emitter(), 1, MARK_READ_ACTION)
                .await
                .unwrap();
            assert_eq!(
                next_answer().await,
                ("a".into(), NotificationAction::MarkRead)
            );
            Server::notification_replied(emitter.signal_emitter(), 99, "not ours")
                .await
                .unwrap();
            Server::notification_replied(emitter.signal_emitter(), 2, "On my way")
                .await
                .unwrap();
            assert_eq!(
                next_answer().await,
                ("b".into(), NotificationAction::Reply("On my way".into()))
            );

            // Reading a conversation closes its notification, once.
            commands.try_send(Command::Dismiss("a".into())).unwrap();
            commands.try_send(Command::Dismiss("a".into())).unwrap();
            show("c", "Carol", "Hey", true);
            assert_eq!(
                calls_until(5).await[3..],
                ["close 1".to_owned(), format!("show 3 {entry} Carol: Hey")]
            );
            show("d", "Invite", "Join us", false);
            calls_until(6).await;
            assert_eq!(*actions.lock().unwrap(), ["default", "Open"]);
            assert_eq!(*picture.lock().unwrap(), None);
            assert!(answered.try_recv().is_err());

            show("call", "Ed", "Voice call", false);
            calls_until(7).await;
            assert_eq!(
                *actions.lock().unwrap(),
                ["default", "Open", "answer", "Answer", "decline", "Decline"]
            );
            Server::action_invoked(emitter.signal_emitter(), 5, ANSWER_ACTION)
                .await
                .unwrap();
            assert_eq!(
                next_answer().await,
                ("call".into(), NotificationAction::Answer)
            );
        });
    }
}
