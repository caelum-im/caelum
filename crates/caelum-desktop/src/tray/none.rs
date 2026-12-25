//! No tray.

use super::Chosen;

pub struct Tray;

impl Tray {
    pub fn new(_: async_channel::Sender<Chosen>) -> Self {
        Self
    }

    pub fn show(&self, _: bool) {}

    pub fn is_there(&self) -> bool {
        false
    }
}
