//! Finds out where the device is, which the browser asks the user about.

use std::sync::Arc;

use anemo_core::Location;
use anemo_ui::Locator;
use wasm_bindgen::prelude::*;
use web_sys::{Geolocation, Position, PositionError, PositionOptions};

/// How long to look, in milliseconds.
const PATIENCE: u32 = 30_000;

/// Where the browser may say so: over HTTPS or from this machine.
pub fn locator() -> Option<Locator> {
    let window = web_sys::window()?;
    if !window.is_secure_context() {
        return None;
    }
    let geolocation = window.navigator().geolocation().ok()?;
    Some(Arc::new(move || {
        let (sender, found) = async_channel::bounded(1);
        if let Err(e) = ask(&geolocation, sender.clone()) {
            log::warn!("asking where the device is: {e:?}");
            let _ = sender.try_send(Err("The browser does not tell where you are.".to_owned()));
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
        let coords = position.coords();
        let here = Location::new(coords.latitude(), coords.longitude())
            .map(|mut here| {
                here.accuracy = Some(coords.accuracy());
                here
            })
            .ok_or_else(|| "The browser does not know where you are.".to_owned());
        let _ = sender.try_send(here);
    });
    let on_refused = Closure::once_into_js(move |error: PositionError| {
        let problem = match error.code() {
            PositionError::PERMISSION_DENIED => {
                "Anemo is not allowed to see where you are. You can allow that in the browser's settings \
                 for this page."
            }
            PositionError::TIMEOUT => "The browser took too long to find out.",
            _ => "The browser does not know where you are.",
        };
        let _ = refused.try_send(Err(problem.to_owned()));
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
