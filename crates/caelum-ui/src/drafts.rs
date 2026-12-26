// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Text written in a conversation and not sent yet, kept for each
//! conversation and thread so it waits there when the user comes back, also
//! after a restart.

use std::collections::HashMap;
use std::path::PathBuf;

use caelum_core::{AccountId, ConversationId};
use serde::{Deserialize, Serialize};

/// Where a draft belongs: an account's conversation, or a thread in it by
/// its first message.
pub type DraftKey = (AccountId, ConversationId, Option<String>);

#[derive(Serialize, Deserialize)]
struct Entry {
    account: String,
    conversation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<String>,
    text: String,
}

/// The drafts, saved in a file whenever one changes.
pub struct Drafts {
    path: PathBuf,
    drafts: HashMap<DraftKey, String>,
}

impl Drafts {
    /// The drafts saved at `path`, if any.
    pub fn load(path: PathBuf) -> Self {
        let entries: Vec<Entry> = caelum_core::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let drafts = entries
            .into_iter()
            .filter(|e| !e.text.trim().is_empty())
            .map(|e| {
                (
                    (
                        AccountId(e.account),
                        ConversationId(e.conversation),
                        e.thread,
                    ),
                    e.text,
                )
            })
            .collect();
        Self { path, drafts }
    }

    pub fn get(&self, key: &DraftKey) -> Option<&str> {
        self.drafts.get(key).map(String::as_str)
    }

    /// Keeps `text` as the draft of `key`, or forgets the draft when
    /// nothing but space is left of it.
    pub fn set(&mut self, key: DraftKey, text: &str) {
        let changed = if text.trim().is_empty() {
            self.drafts.remove(&key).is_some()
        } else {
            self.drafts.insert(key, text.to_owned()).as_deref() != Some(text)
        };
        if changed {
            self.save();
        }
    }

    /// Forgets the drafts of an account that signed out.
    pub fn remove_account(&mut self, account: &AccountId) {
        let before = self.drafts.len();
        self.drafts.retain(|(a, _, _), _| a != account);
        if self.drafts.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let entries: Vec<Entry> = self
            .drafts
            .iter()
            .map(|((account, conversation, thread), text)| Entry {
                account: account.0.clone(),
                conversation: conversation.0.clone(),
                thread: thread.clone(),
                text: text.clone(),
            })
            .collect();
        let saved = serde_json::to_vec(&entries)
            .map_err(std::io::Error::other)
            .and_then(|json| {
                // Written whole and then moved, so a crash cannot leave half.
                let partial = self.path.with_extension("json.partial");
                caelum_core::fs::write(&partial, json)?;
                caelum_core::fs::rename(&partial, &self.path)
            });
        if let Err(e) = saved {
            log::warn!("saving drafts: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_survive_a_restart_and_go_once_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let key = |conversation: &str, thread: Option<&str>| {
            (
                AccountId("mx-1".into()),
                ConversationId(conversation.into()),
                thread.map(str::to_owned),
            )
        };
        let mut drafts = Drafts::load(path.clone());
        drafts.set(key("!a:x", None), "half a thought");
        drafts.set(key("!a:x", Some("$root")), "in the thread");
        drafts.set(key("!b:x", None), "  ");
        let mut drafts = Drafts::load(path.clone());
        assert_eq!(drafts.get(&key("!a:x", None)), Some("half a thought"));
        assert_eq!(
            drafts.get(&key("!a:x", Some("$root"))),
            Some("in the thread")
        );
        assert_eq!(drafts.get(&key("!b:x", None)), None);

        drafts.set(key("!a:x", None), "");
        drafts.remove_account(&AccountId("mx-1".into()));
        let drafts = Drafts::load(path);
        assert_eq!(drafts.get(&key("!a:x", Some("$root"))), None);
    }
}
