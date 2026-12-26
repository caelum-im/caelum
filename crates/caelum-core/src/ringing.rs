// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The calls that ring now, kept with the account: when another run of Caelum
//! takes the account over, such as the app after a push woke it, they ring
//! on there.

use std::path::PathBuf;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{AccountId, Storage, fs};

pub struct RingingCalls {
    path: Option<PathBuf>,
    /// The file there is.
    kept: Option<Vec<u8>>,
}

impl RingingCalls {
    /// What an earlier run left, each in the form the backend gave it.
    pub fn load<T: DeserializeOwned>(storage: &Storage, account: &AccountId) -> (Self, Vec<T>) {
        let dir = storage.account_dir(account);
        let path = dir.ok().map(|dir| dir.join("ringing.json"));
        let kept = path.as_ref().and_then(|path| fs::read(path).ok());
        let calls = kept
            .as_ref()
            .and_then(|kept| serde_json::from_slice(kept).ok())
            .unwrap_or_default();
        (Self { path, kept }, calls)
    }

    /// These ring now, and no others.
    pub fn set<T: Serialize>(&mut self, calls: &[T]) {
        let Some(path) = &self.path else {
            return;
        };
        let new = (!calls.is_empty())
            .then(|| serde_json::to_vec(calls).ok())
            .flatten();
        if new == self.kept {
            return;
        }
        let done = match &new {
            Some(new) => fs::write_atomic(path, new),
            None => fs::remove_file(path),
        };
        if let Err(e) = done {
            log::warn!("keeping the calls that ring: {e}");
        }
        self.kept = new;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_ring_on_in_another_run() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let account = AccountId("xmpp-1".into());
        let (mut ringing, before) = RingingCalls::load::<String>(&storage, &account);
        assert!(before.is_empty());
        ringing.set(&["a", "b"]);
        ringing.set(&["b"]);
        let (mut later, before) = RingingCalls::load::<String>(&storage, &account);
        assert_eq!(before, ["b"]);
        later.set::<String>(&[]);
        let (_, before) = RingingCalls::load::<String>(&storage, &account);
        assert!(before.is_empty());
    }
}
