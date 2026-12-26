// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Finds out where the device is, which the browser asks the user about.

use std::sync::Arc;

use caelum_core::{Following, Location, LocationFollower};
use caelum_ui::Locator;
use wasm_bindgen::prelude::*;
use web_sys::{Geolocation, Position, PositionError, PositionOptions};

/// How long to look, in milliseconds.
const PATIENCE: u32 = 30_000;
const UNTOLD: &str = "The browser does not tell where you are.";

/// Where the browser may say so: over HTTPS or from this machine.
fn geolocation() -> Option<Geolocation> {
    let window = web_sys::window()?;
    if !window.is_secure_context() {
        return None;
    }
    window.navigator().geolocation().ok()
}

/// Follows the device while the page is open.
pub fn follower() -> Option<LocationFollower> {
    let geolocation = geolocation()?;
    Some(Arc::new(move || {
        let (sender, places) = async_channel::unbounded();
        match watch(&geolocation, sender.clone()) {
            Ok((id, callbacks)) => {
                let geolocation = geolocation.clone();
                Following::new(places, move || {
                    geolocation.clear_watch(id);
                    drop(callbacks);
                })
            }
            Err(e) => {
                log::warn!("following the device: {e:?}");
                let _ = sender.try_send(Err(UNTOLD.to_owned()));
                Following::new(places, || {})
            }
        }
    }))
}

/// What the browser calls while it follows the device.
type Callbacks = (
    Closure<dyn FnMut(Position)>,
    Closure<dyn FnMut(PositionError)>,
);

fn watch(
    geolocation: &Geolocation,
    sender: async_channel::Sender<Result<Location, String>>,
) -> Result<(i32, Callbacks), JsValue> {
    let refused = sender.clone();
    let on_found = Closure::new(move |position: Position| {
        if let Some(here) = place(&position) {
            let _ = sender.try_send(Ok(here));
        }
    });
    let on_refused = Closure::new(move |error: PositionError| {
        // The browser goes on looking after any other error.
        if error.code() == PositionError::PERMISSION_DENIED {
            let _ = refused.try_send(Err(problem(&error).to_owned()));
        }
    });
    let options = PositionOptions::new();
    options.set_enable_high_accuracy(true);
    let id = geolocation.watch_position_with_error_callback_and_options(
        on_found.as_ref().unchecked_ref(),
        Some(on_refused.as_ref().unchecked_ref()),
        &options,
    )?;
    Ok((id, (on_found, on_refused)))
}

fn place(position: &Position) -> Option<Location> {
    let coords = position.coords();
    let mut here = Location::new(coords.latitude(), coords.longitude())?;
    here.accuracy = Some(coords.accuracy());
    Some(here)
}

/// Why the browser does not say where the device is, for the user.
fn problem(error: &PositionError) -> &'static str {
    match error.code() {
        PositionError::PERMISSION_DENIED => {
            "This page is not allowed to see where you are. You can allow that in the browser's settings \
             for this page."
        }
        PositionError::TIMEOUT => "The browser took too long to find out.",
        _ => "The browser does not know where you are.",
    }
}

/// Asks once.
pub fn locator() -> Option<Locator> {
    let geolocation = geolocation()?;
    Some(Arc::new(move || {
        let (sender, found) = async_channel::bounded(1);
        if let Err(e) = ask(&geolocation, sender.clone()) {
            log::warn!("asking where the device is: {e:?}");
            let _ = sender.try_send(Err(UNTOLD.to_owned()));
        }
        found
    }))
}

fn ask(
    geolocation: &Geolocation,
    sender: async_channel::Sender<Result<Location, String>>,
) -> Result<(), JsValue> {
    let refused = sender.clone();
    let on_found = Closure::once_into_js(move |position: Position| {
        let here = place(&position);
        let _ = sender
            .try_send(here.ok_or_else(|| "The browser does not know where you are.".to_owned()));
    });
    let on_refused = Closure::once_into_js(move |error: PositionError| {
        let _ = refused.try_send(Err(problem(&error).to_owned()));
    });
    let options = PositionOptions::new();
    options.set_enable_high_accuracy(true);
    options.set_timeout(PATIENCE);
    geolocation.get_current_position_with_error_callback_and_options(
        on_found.unchecked_ref(),
        Some(on_refused.unchecked_ref()),
        &options,
    )
}
