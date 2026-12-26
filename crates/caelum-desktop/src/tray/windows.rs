// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The notification area of Windows. Everything here is on the main thread,
//! whose message loop is GPUI's.

use std::cell::RefCell;

use caelum_core::app;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::Chosen;

const OPEN: &str = "open";
const QUIT: &str = "quit";
/// The icon in the executable (see `windows/app.rc` of the apps).
const ICON: u16 = 1;

pub struct Tray(RefCell<Option<TrayIcon>>);

impl Tray {
    pub fn new(chosen: async_channel::Sender<Chosen>) -> Self {
        let clicked = chosen.clone();
        // These run inside the message loop, maybe while GPUI is busy: they
        // only pass on what happened.
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                clicked.try_send(Chosen::Open).ok();
            }
        }));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let what = match event.id.as_ref() {
                OPEN => Chosen::Open,
                QUIT => Chosen::Quit,
                _ => return,
            };
            chosen.try_send(what).ok();
        })));
        Self(RefCell::new(None))
    }

    pub fn show(&self, on: bool) {
        let mut icon = self.0.borrow_mut();
        if !on {
            *icon = None;
        } else if icon.is_none() {
            *icon = build()
                .inspect_err(|e| log::warn!("no icon in the notification area: {e:#}"))
                .ok();
        }
    }

    pub fn is_there(&self) -> bool {
        self.0.borrow().is_some()
    }
}

fn build() -> anyhow::Result<TrayIcon> {
    let menu = Menu::new();
    menu.append(&MenuItem::with_id(
        MenuId::new(OPEN),
        format!("Open {}", app().name),
        true,
        None,
    ))?;
    menu.append(&MenuItem::with_id(MenuId::new(QUIT), "Quit", true, None))?;
    Ok(TrayIconBuilder::new()
        .with_tooltip(app().name)
        .with_icon(Icon::from_resource(ICON, None)?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?)
}
