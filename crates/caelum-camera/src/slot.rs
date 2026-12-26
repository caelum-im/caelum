// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Where the thread that gets pictures leaves the latest, for the one that
//! uses them, as pictures or as whatever the system has them in. Earlier
//! ones that nobody took are out of date.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::Picture;

struct State<T> {
    latest: Option<T>,
    /// Nothing more comes, with why unless that is as it should be.
    over: Option<Option<String>>,
}

pub struct Slot<T = Picture> {
    state: Mutex<State<T>>,
    came: Condvar,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                latest: None,
                over: None,
            }),
            came: Condvar::new(),
        }
    }
}

impl<T> Slot<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn put(&self, picture: T) {
        self.state().latest = Some(picture);
        self.came.notify_one();
    }

    /// The first reason stays.
    pub fn end(&self, why: Option<String>) {
        self.state().over.get_or_insert(why);
        self.came.notify_one();
    }

    /// Whether it ended without anything being wrong.
    pub fn is_over(&self) -> bool {
        self.state().over == Some(None)
    }

    /// The latest picture, once there is one within `wait`. The error is why
    /// there are no more.
    pub fn take(&self, wait: Duration) -> Result<Option<T>, String> {
        let until = Instant::now() + wait;
        let mut state = self.state();
        loop {
            match &state.over {
                Some(Some(why)) => return Err(why.clone()),
                Some(None) => return Ok(None),
                None => {}
            }
            if let Some(picture) = state.latest.take() {
                return Ok(Some(picture));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let waited = self.came.wait_timeout(state, left);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn picture(width: u32) -> Picture {
        Picture {
            width,
            height: 1,
            bgra: vec![0; width as usize * 4],
        }
    }

    #[test]
    fn the_latest_picture_is_the_one_that_counts() {
        let slot = Arc::new(Slot::default());
        assert_eq!(slot.take(Duration::ZERO), Ok(None));
        slot.put(picture(1));
        slot.put(picture(2));
        assert_eq!(slot.take(Duration::ZERO), Ok(Some(picture(2))));
        assert_eq!(slot.take(Duration::from_millis(1)), Ok(None));
        let later = slot.clone();
        let thread = std::thread::spawn(move || later.take(Duration::from_secs(5)));
        slot.put(picture(3));
        assert_eq!(thread.join().unwrap(), Ok(Some(picture(3))));
        assert!(!slot.is_over());
        slot.end(None);
        slot.end(Some("late".into()));
        assert!(slot.is_over());
        assert_eq!(slot.take(Duration::from_secs(5)), Ok(None));
    }
}
