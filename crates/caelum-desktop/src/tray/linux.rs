// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A StatusNotifierItem with a `com.canonical.dbusmenu` menu, over D-Bus:
//! KDE Plasma and most other desktops show it, GNOME with an extension.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_channel::{Receiver, Sender};
use caelum_core::app;
use futures_util::StreamExt as _;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Structure, Value};

use super::Chosen;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// The menu's entries by their ids.
const ENTRIES: [(i32, Chosen); 2] = [(1, Chosen::Open), (2, Chosen::Quit)];

/// Pixels as the protocol has them: width, height, and ARGB bytes.
type Pixmap = (i32, i32, Vec<u8>);

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait Watcher {
    fn register_status_notifier_item(&self, service: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> zbus::Result<bool>;
}

/// Shows the icon from a thread of its own.
pub struct Tray {
    wanted: Sender<bool>,
    there: Arc<AtomicBool>,
}

impl Tray {
    pub fn new(chosen: Sender<Chosen>) -> Self {
        let (wanted, wanted_rx) = async_channel::unbounded();
        let there = Arc::new(AtomicBool::new(false));
        let shown = there.clone();
        let spawned = std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || async_io::block_on(run(wanted_rx, chosen, &shown)));
        if let Err(e) = spawned {
            log::warn!("no tray icon: {e}");
        }
        Self { wanted, there }
    }

    pub fn show(&self, on: bool) {
        self.wanted.try_send(on).ok();
    }

    /// Whether a tray shows it.
    pub fn is_there(&self) -> bool {
        self.there.load(Ordering::Relaxed)
    }
}

async fn run(wanted: Receiver<bool>, chosen: Sender<Chosen>, there: &AtomicBool) {
    while let Ok(mut on) = wanted.recv().await {
        while on {
            // The icon goes when its connection does.
            let shown = std::pin::pin!(async {
                match zbus::Connection::session().await {
                    Ok(connection) => show(&connection, &chosen, there).await,
                    Err(e) => Err(e),
                }
            });
            let changed = std::pin::pin!(wanted.recv());
            match futures_util::future::select(shown, changed).await {
                futures_util::future::Either::Left((ended, _)) => {
                    if let Err(e) = ended {
                        log::warn!("no tray icon: {e}");
                    }
                    break;
                }
                futures_util::future::Either::Right((Ok(now), _)) => on = now,
                futures_util::future::Either::Right((Err(_), _)) => return,
            }
        }
        there.store(false, Ordering::Relaxed);
    }
}

/// Shows the icon in whatever tray there is, now or later.
async fn show(
    connection: &zbus::Connection,
    chosen: &Sender<Chosen>,
    there: &AtomicBool,
) -> zbus::Result<()> {
    let item = Item {
        chosen: chosen.clone(),
        icon: pixmaps(),
    };
    let menu = Menu {
        chosen: chosen.clone(),
    };
    let server = connection.object_server();
    server.at(ITEM_PATH, item).await?;
    server.at(MENU_PATH, menu).await?;
    let bus = DBusProxy::new(connection).await?;
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, WATCHER)])
        .await?;
    let watcher = WatcherProxy::builder(connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    loop {
        let has_owner = bus.name_has_owner(BusName::try_from(WATCHER)?).await?;
        if has_owner {
            // The path alone: the watcher takes the name of the connection.
            match watcher.register_status_notifier_item(ITEM_PATH).await {
                Ok(()) => {
                    // Without a host the watcher keeps it for later.
                    let host = watcher.is_status_notifier_host_registered().await;
                    there.store(host.unwrap_or(true), Ordering::Relaxed);
                }
                Err(e) => log::warn!("the tray refused the icon: {e}"),
            }
        } else {
            there.store(false, Ordering::Relaxed);
        }
        if owners.next().await.is_none() {
            return Ok(());
        }
    }
}

/// The app's icon, for trays that do not find it by its name.
fn pixmaps() -> Vec<Pixmap> {
    let [small, large, _] = app().icons;
    [small, large]
        .into_iter()
        .filter_map(|png| {
            let (width, height, mut pixels) = caelum_image::png_pixels(png)
                .inspect_err(|e| log::warn!("the tray icon: {e:#}"))
                .ok()?;
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            Some((width.try_into().ok()?, height.try_into().ok()?, pixels))
        })
        .collect()
}

struct Item {
    chosen: Sender<Chosen>,
    icon: Vec<Pixmap>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        self.chosen.try_send(Chosen::Open).ok();
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.chosen.try_send(Chosen::Open).ok();
    }

    // The tray shows the menu itself.
    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "Communications"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        app().id
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        app().name
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    // Trays take a name before the pixels, and show a gap when they do not
    // find it: only an installed Caelum has an icon by its name.
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.icon.clone()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (String::new(), Vec::new(), app().name.into(), String::new())
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }
}

struct Menu {
    chosen: Sender<Chosen>,
}

type Properties = HashMap<String, OwnedValue>;

fn properties(id: i32) -> Properties {
    let own = |value: Value<'_>| value.try_to_owned().expect("no file descriptor in it");
    match ENTRIES.iter().find(|(entry, _)| *entry == id) {
        Some((_, chosen)) => {
            let label = match chosen {
                Chosen::Open => format!("Open {}", app().name),
                Chosen::Quit => "Quit".to_owned(),
            };
            HashMap::from([("label".to_owned(), own(Value::from(label)))])
        }
        None if id == 0 => {
            HashMap::from([("children-display".to_owned(), own(Value::from("submenu")))])
        }
        None => HashMap::new(),
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        _names: Vec<String>,
    ) -> (u32, (i32, Properties, Vec<OwnedValue>)) {
        let children = if parent == 0 && depth != 0 {
            ENTRIES
                .iter()
                .map(|(id, _)| {
                    let entry = Structure::from((*id, properties(*id), Vec::<OwnedValue>::new()));
                    Value::from(entry)
                        .try_to_owned()
                        .expect("no file descriptor in it")
                })
                .collect()
        } else {
            Vec::new()
        };
        (1, (parent, properties(parent), children))
    }

    fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Properties)> {
        let all = || ENTRIES.iter().map(|(id, _)| *id).collect();
        let ids = if ids.is_empty() { all() } else { ids };
        ids.into_iter().map(|id| (id, properties(id))).collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        properties(id)
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such property".into()))
    }

    fn event(&self, id: i32, event: &str, _data: Value<'_>, _timestamp: u32) {
        if event == "clicked"
            && let Some((_, chosen)) = ENTRIES.iter().find(|(entry, _)| *entry == id)
        {
            self.chosen.try_send(*chosen).ok();
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event, data, at) in events {
            self.event(id, &event, data.into(), at);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &SignalEmitter<'_>,
        updated: Vec<(i32, Properties)>,
        removed: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::notifications::tests::Bus;

    /// A tray that keeps what is registered with it.
    struct Host(Sender<(String, String)>);

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl Host {
        fn register_status_notifier_item(
            &self,
            service: String,
            #[zbus(header)] header: zbus::message::Header<'_>,
        ) {
            let sender = header.sender().unwrap().to_string();
            self.0.try_send((sender, service)).unwrap();
        }

        #[zbus(property)]
        fn is_status_notifier_host_registered(&self) -> bool {
            true
        }
    }

    async fn connect(address: &str) -> zbus::Connection {
        zbus::connection::Builder::address(address)
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    #[test]
    fn a_tray_shows_the_icon_and_its_menu() {
        let Some((_bus, address)) = Bus::start() else {
            eprintln!("skipped: dbus-daemon is not installed");
            return;
        };
        async_io::block_on(async {
            let client = connect(&address).await;
            let (chosen_tx, chosen) = async_channel::unbounded();
            let there = Arc::new(AtomicBool::new(false));
            let shown = there.clone();
            std::thread::spawn(move || {
                async_io::block_on(show(&client, &chosen_tx, &shown)).unwrap()
            });
            // The tray may start after Caelum, and start again.
            for _ in 0..2 {
                async_io::Timer::after(Duration::from_millis(200)).await;
                assert!(!there.load(Ordering::Relaxed));
                let (registered_tx, registered) = async_channel::unbounded();
                let host = connect(&address).await;
                host.object_server()
                    .at("/StatusNotifierWatcher", Host(registered_tx))
                    .await
                    .unwrap();
                host.request_name(WATCHER).await.unwrap();
                let (service, path) = registered.recv().await.unwrap();
                assert_eq!(path, ITEM_PATH);
                for _ in 0..100 {
                    if there.load(Ordering::Relaxed) {
                        break;
                    }
                    async_io::Timer::after(Duration::from_millis(20)).await;
                }
                assert!(there.load(Ordering::Relaxed));

                let item = zbus::Proxy::new(
                    &host,
                    service.clone(),
                    ITEM_PATH,
                    "org.kde.StatusNotifierItem",
                )
                .await
                .unwrap();
                let pixmaps: Vec<Pixmap> = item.get_property("IconPixmap").await.unwrap();
                assert_eq!(pixmaps.len(), 2);
                assert_eq!(pixmaps[0].2.len(), 32 * 32 * 4);
                item.call_method("Activate", &(0, 0)).await.unwrap();
                assert_eq!(chosen.recv().await, Ok(Chosen::Open));

                let menu = zbus::Proxy::new(&host, service, MENU_PATH, "com.canonical.dbusmenu")
                    .await
                    .unwrap();
                let (_, (root, _, entries)): (u32, (i32, Properties, Vec<OwnedValue>)) = menu
                    .call("GetLayout", &(0, -1, Vec::<String>::new()))
                    .await
                    .unwrap();
                assert_eq!((root, entries.len()), (0, 2));
                let quit = entries.into_iter().nth(1).unwrap();
                let quit = Structure::try_from(Value::from(quit)).unwrap();
                assert_eq!(quit.signature().to_string(), "(ia{sv}av)");
                assert_eq!(quit.fields()[0], Value::from(2));
                menu.call_method("Event", &(2, "clicked", Value::from(0), 0u32))
                    .await
                    .unwrap();
                assert_eq!(chosen.recv().await, Ok(Chosen::Quit));
                host.close().await.unwrap();
            }
        });
    }
}
