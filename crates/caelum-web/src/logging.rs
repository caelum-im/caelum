// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Logs to the browser's console: the app's own at info level, the rest
//! (matrix-sdk, GPUI) only when they warn.

use log::{Level, LevelFilter, Log, Metadata, Record};

struct ConsoleLogger;

impl Log for ConsoleLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        let floor = if metadata.target().starts_with("caelum") {
            Level::Info
        } else {
            Level::Warn
        };
        metadata.level() <= floor
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "[{}] {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
        let line = wasm_bindgen::JsValue::from_str(&line);
        match record.level() {
            Level::Error => web_sys::console::error_1(&line),
            Level::Warn => web_sys::console::warn_1(&line),
            Level::Info => web_sys::console::info_1(&line),
            Level::Debug | Level::Trace => web_sys::console::log_1(&line),
        }
    }

    fn flush(&self) {}
}

/// Sends logs and panics to the console.
pub fn init() {
    // Without it, a panic shows only as "unreachable executed".
    console_error_panic_hook::set_once();
    if log::set_logger(&ConsoleLogger).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}
