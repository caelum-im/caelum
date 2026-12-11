//! Notifications over the freedesktop notification service on D-Bus, one
//! per conversation: a new message replaces its conversation's notification,
//! and reading the conversation closes it. GPUI's own Linux notifications
//! can do neither, and hold a thread for each notification until it closes.

use std::collections::HashMap;
use std::rc::Rc;

use async_channel::{Receiver, Sender};
use conflux_core::Notification;
use conflux_ui::Notifier;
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
}

/// The action key the notification body sends when clicked.
const DEFAULT_ACTION: &str = "default";

enum Command {
    Show {
        tag: String,
        title: String,
        body: String,
    },
    Dismiss(String),
}

/// Talks to the notification service from a thread of its own.
pub struct LinuxNotifier {
    commands: Sender<Command>,
}

impl LinuxNotifier {
    /// Starts the notifier; activated notifications' tags arrive on the
    /// receiver.
    pub fn start() -> (Rc<dyn Notifier>, Receiver<String>) {
        let (commands, commands_rx) = async_channel::unbounded();
        let (opened_tx, opened) = async_channel::unbounded();
        let spawned = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                let served = async_io::block_on(async {
                    let connection = zbus::Connection::session().await?;
                    serve(&connection, commands_rx, opened_tx).await
                });
                if let Err(e) = served {
                    log::warn!("no desktop notifications: {e}");
                }
            });
        if let Err(e) = spawned {
            log::warn!("no desktop notifications: {e}");
        }
        (Rc::new(Self { commands }), opened)
    }
}

impl Notifier for LinuxNotifier {
    fn show(&self, tag: &str, notification: &Notification, _: &mut App) {
        self.commands
            .try_send(Command::Show {
                tag: tag.to_owned(),
                title: notification.title.clone(),
                body: notification.body(),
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
    Closed(u32),
}

async fn serve(
    connection: &zbus::Connection,
    commands: Receiver<Command>,
    opened: Sender<String>,
) -> zbus::Result<()> {
    let proxy = NotificationsProxy::new(connection).await?;
    let markup = proxy
        .get_capabilities()
        .await
        .is_ok_and(|c| c.iter().any(|c| c == "body-markup"));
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
    let mut events = stream::select(
        stream::select(commands.map(Event::Command).boxed(), invoked.boxed()),
        closed.boxed(),
    );
    // The server's id of each conversation's notification, and back.
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut tags: HashMap<u32, String> = HashMap::new();
    while let Some(event) = events.next().await {
        match event {
            Event::Command(Command::Show { tag, title, body }) => {
                let replaces = ids.get(&tag).copied().unwrap_or(0);
                let body = if markup { escape(&body) } else { body };
                let hints = HashMap::from([
                    ("desktop-entry", Value::from(conflux_ui::APP_ID)),
                    ("category", Value::from("im.received")),
                    ("sound-name", Value::from("message-new-instant")),
                ]);
                match proxy
                    .notify(
                        "Conflux",
                        replaces,
                        "",
                        &title,
                        &body,
                        &[DEFAULT_ACTION, "Open"],
                        hints,
                        -1,
                    )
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
            Event::Invoked(id, action) => {
                if let Some(tag) = tags.get(&id)
                    && (action == DEFAULT_ACTION || action == "Open")
                {
                    opened.try_send(tag.clone()).ok();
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

/// Escapes text for servers that read the body as markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command as Process, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use zbus::object_server::SignalEmitter;

    use super::*;

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape("a <b> & c"), "a &lt;b&gt; &amp; c");
    }

    /// A notification server that records its calls.
    struct Server {
        calls: Arc<Mutex<Vec<String>>>,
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
            _actions: Vec<String>,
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
            vec!["body".into(), "body-markup".into(), "actions".into()]
        }

        #[zbus(signal)]
        async fn action_invoked(
            emitter: &SignalEmitter<'_>,
            id: u32,
            action_key: &str,
        ) -> zbus::Result<()>;
    }

    /// A message bus of the test's own, away from the user's session.
    struct Bus(std::process::Child);

    impl Bus {
        fn start() -> Option<(Self, String)> {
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
    fn notifications_replace_close_and_open_over_dbus() {
        let Some((_bus, address)) = Bus::start() else {
            eprintln!("skipped: dbus-daemon is not installed");
            return;
        };
        async_io::block_on(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let server = Server {
                calls: calls.clone(),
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
            let (opened_tx, opened) = async_channel::unbounded();
            // It serves until the process ends, as the real one does.
            std::thread::spawn(move || {
                async_io::block_on(serve(&client, commands_rx, opened_tx)).unwrap()
            });
            let show = |tag: &str, title: &str, body: &str| {
                commands
                    .try_send(Command::Show {
                        tag: tag.into(),
                        title: title.into(),
                        body: body.into(),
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
            let entry = conflux_ui::APP_ID;

            // A conversation's new message replaces its notification, with
            // the body escaped for a server that reads markup.
            show("a", "Alice", "Hi <3");
            show("a", "Alice", "Again");
            show("b", "Bob", "Yo");
            assert_eq!(
                calls_until(3).await,
                [
                    format!("show 1 {entry} Alice: Hi &lt;3"),
                    format!("show 1 {entry} Alice: Again"),
                    format!("show 2 {entry} Bob: Yo"),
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
            let tag = futures_util::future::select(
                Box::pin(opened.recv()),
                Box::pin(async_io::Timer::after(Duration::from_secs(5))),
            )
            .await;
            match tag {
                futures_util::future::Either::Left((tag, _)) => assert_eq!(tag.unwrap(), "b"),
                futures_util::future::Either::Right(_) => panic!("no click came through"),
            }

            // Reading a conversation closes its notification, once.
            commands.try_send(Command::Dismiss("a".into())).unwrap();
            commands.try_send(Command::Dismiss("a".into())).unwrap();
            show("c", "Carol", "Hey");
            assert_eq!(
                calls_until(5).await[3..],
                ["close 1".to_owned(), format!("show 3 {entry} Carol: Hey")]
            );
            assert!(opened.try_recv().is_err());
        });
    }
}
