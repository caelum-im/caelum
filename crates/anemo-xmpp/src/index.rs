//! The encrypted messages this device has read, kept to be searched: a
//! server cannot search what it cannot read.
//!
//! Each conversation has a file of its own, encrypted with the key of the
//! OMEMO state and next to it, so that a new message rewrites only its
//! conversation's. Corrections and retractions change what is kept, also of
//! messages that are not loaded.

use std::collections::{BTreeSet, HashMap};

use anemo_core::markup::{Rich, split_spoiler};
use anemo_core::{Message, MessageKind, MessageState};
use anemo_omemo::Omemo;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio_xmpp::jid::BareJid;

/// Messages kept of each conversation, the newest.
const KEPT: usize = 10_000;

/// The index of every conversation used this session.
#[derive(Default)]
pub struct Index {
    conversations: HashMap<BareJid, Texts>,
    /// Those with changes to write.
    changed: BTreeSet<BareJid>,
}

/// What is kept of one conversation.
#[derive(Default)]
struct Texts {
    entries: HashMap<String, Entry>,
    /// Every id an entry is known by, to its key in `entries`.
    ids: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// The id the message is shown under, then the others it is known by,
    /// as a later session may show it under one of those.
    ids: Vec<String>,
    sender: String,
    /// The sender's id in the room (XEP-0421), where the room sets it.
    #[serde(default)]
    occupant: Option<String>,
    name: String,
    own: bool,
    at: i64,
    body: String,
    /// An action by the sender (`/me`).
    #[serde(default)]
    emote: bool,
    /// The marked part of the body is hidden.
    #[serde(default)]
    spoiler: bool,
    #[serde(default)]
    edited: bool,
}

/// How the timeline knows a message, beside the id it shows it under.
#[derive(Default)]
pub struct Known {
    pub ids: Vec<String>,
    pub occupant: Option<String>,
}

/// A change to a message that is not loaded.
pub enum Change<'a> {
    /// Its sender deleted it.
    Delete,
    /// Its room removed it.
    Moderate,
    Correct(&'a Message),
}

fn file(conversation: &BareJid) -> String {
    let digest = Sha1::digest(conversation.as_str().as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("search-{hex}")
}

impl Texts {
    fn from_entries(entries: Vec<Entry>) -> Self {
        let mut texts = Self::default();
        for entry in entries {
            texts.insert(entry);
        }
        texts
    }

    /// The key of the message by `sender` known by one of `ids`.
    fn find(&self, ids: &[String], sender: &str) -> Option<String> {
        ids.iter()
            .filter_map(|id| self.ids.get(id))
            .find(|key| self.entries.get(*key).is_some_and(|e| e.sender == sender))
            .cloned()
    }

    /// Adds a message, or replaces what is kept of it. Returns whether that
    /// changed anything.
    fn insert(&mut self, mut entry: Entry) -> bool {
        let known = self.find(&entry.ids, &entry.sender);
        if let Some(old) = known.as_ref().and_then(|key| self.entries.get(key)) {
            for id in &old.ids {
                if !entry.ids.contains(id) {
                    entry.ids.push(id.clone());
                }
            }
            if *old == entry {
                return false;
            }
        }
        if let Some(key) = known {
            self.remove(&key);
        }
        let Some(key) = entry.ids.first().cloned() else {
            return false;
        };
        if self.entries.contains_key(&key) {
            // The same id from another sender, who must not replace it.
            return false;
        }
        for id in &entry.ids {
            self.ids.entry(id.clone()).or_insert_with(|| key.clone());
        }
        self.entries.insert(key, entry);
        true
    }

    fn remove(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.remove(key) else {
            return false;
        };
        for id in &entry.ids {
            if self.ids.get(id).is_some_and(|k| k == key) {
                self.ids.remove(id);
            }
        }
        true
    }

    /// Forgets the oldest messages beyond the newest `kept`.
    fn prune(&mut self, kept: usize) {
        if self.entries.len() <= kept {
            return;
        }
        let mut by_age: Vec<(i64, String)> = self
            .entries
            .iter()
            .map(|(key, e)| (e.at, key.clone()))
            .collect();
        by_age.sort();
        for (_, key) in &by_age[..by_age.len() - kept] {
            self.remove(key);
        }
    }
}

impl Entry {
    fn new(message: &Message, known: Known) -> Self {
        let mut ids = vec![message.id.clone()];
        for id in known.ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        Self {
            ids,
            sender: message.sender_id.clone(),
            occupant: known.occupant,
            name: message.sender_name.clone(),
            own: message.own,
            at: message.timestamp_ms,
            body: message.body.clone(),
            emote: message.kind == MessageKind::Emote,
            spoiler: message.formatted.as_ref().is_some_and(Rich::has_spoilers),
            edited: message.edited,
        }
    }

    fn message(&self) -> Message {
        let mut message = Message::text(
            self.ids.first().cloned().unwrap_or_default(),
            self.sender.clone(),
            self.body.clone(),
            self.at,
        );
        message.sender_name = self.name.clone();
        message.own = self.own;
        message.encrypted = true;
        message.edited = self.edited;
        if self.emote {
            message.kind = MessageKind::Emote;
        }
        if self.spoiler {
            message.formatted =
                split_spoiler(&self.body).map(|(hint, secret)| Rich::spoiler(&hint, &secret));
        }
        message
    }
}

impl Index {
    fn texts(&mut self, omemo: &Omemo, conversation: &BareJid) -> &mut Texts {
        self.conversations
            .entry(conversation.clone())
            .or_insert_with(|| {
                let entries = match omemo.read_file(&file(conversation)) {
                    Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                        log::warn!("starting the search index of a chat over: {e}");
                        Vec::new()
                    }),
                    Ok(None) => Vec::new(),
                    Err(e) => {
                        log::warn!("starting the search index of a chat over: {e}");
                        Vec::new()
                    }
                };
                Texts::from_entries(entries)
            })
    }

    /// Keeps a message as it shows now, or drops it once deleted. Leaves alone what is not an encrypted message with
    /// a text, or was not sent.
    pub fn keep(&mut self, omemo: &Omemo, conversation: &BareJid, message: &Message, known: Known) {
        let entry = Entry::new(message, known);
        let changed = match message.kind {
            MessageKind::Redacted => {
                let texts = self.texts(omemo, conversation);
                match texts.find(&entry.ids, &entry.sender) {
                    Some(key) => texts.remove(&key),
                    None => false,
                }
            }
            MessageKind::Text | MessageKind::Emote | MessageKind::Notice
                if message.encrypted
                    && !message.body.is_empty()
                    && !matches!(message.state, MessageState::Sending | MessageState::Failed) =>
            {
                self.texts(omemo, conversation).insert(entry)
            }
            _ => false,
        };
        if changed {
            self.changed.insert(conversation.clone());
        }
    }

    /// Changes a message that is not loaded, known as `target`, for
    /// `sender`, whose id in the room is `occupant` where it has one: only
    /// the one who wrote it, or for moderating, its room.
    pub fn change(
        &mut self,
        omemo: &Omemo,
        conversation: &BareJid,
        target: &str,
        sender: &str,
        occupant: Option<&str>,
        change: Change,
    ) {
        let texts = self.texts(omemo, conversation);
        let Some(key) = texts.ids.get(target).cloned() else {
            return;
        };
        let Some(entry) = texts.entries.get_mut(&key) else {
            return;
        };
        // As in the timeline: a nickname may change hands.
        let by_sender = match (entry.occupant.as_deref(), occupant) {
            (Some(theirs), Some(sender)) => theirs == sender,
            _ => entry.sender == sender,
        };
        // The room speaks for itself only.
        let by_room = entry.sender.split_once('/').map(|(room, _)| room) == Some(sender);
        let changed = match change {
            Change::Delete if by_sender => texts.remove(&key),
            Change::Moderate if by_room => texts.remove(&key),
            Change::Correct(new) if by_sender && new.encrypted => {
                entry.body = new.body.clone();
                entry.emote = new.kind == MessageKind::Emote;
                entry.spoiler = new.formatted.as_ref().is_some_and(Rich::has_spoilers);
                entry.edited = true;
                true
            }
            _ => false,
        };
        if changed {
            self.changed.insert(conversation.clone());
        }
    }

    /// The messages kept of `conversation` that hold every word of `query`.
    pub fn search(&mut self, omemo: &Omemo, conversation: &BareJid, query: &str) -> Vec<Message> {
        self.texts(omemo, conversation)
            .entries
            .values()
            .filter(|e| anemo_core::matches_query(&e.body, query))
            .map(Entry::message)
            .collect()
    }

    /// Writes the conversations that changed.
    pub fn save(&mut self, omemo: &Omemo) {
        for conversation in std::mem::take(&mut self.changed) {
            let Some(texts) = self.conversations.get_mut(&conversation) else {
                continue;
            };
            texts.prune(KEPT);
            let mut entries: Vec<&Entry> = texts.entries.values().collect();
            entries.sort_by_key(|e| e.at);
            let result = serde_json::to_vec(&entries)
                .map_err(|e| e.to_string())
                .and_then(|json| {
                    omemo
                        .write_file(&file(&conversation), &json)
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = result {
                log::warn!("saving the search index of a chat: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BO: &str = "bo@example.org";

    fn said(id: &str, sender: &str, body: &str, at: i64) -> Message {
        let mut message = Message::text(id, sender, body, at);
        message.encrypted = true;
        message.state = MessageState::Sent;
        message
    }

    fn found(index: &mut Index, omemo: &Omemo, query: &str) -> Vec<String> {
        let mut found: Vec<String> = index
            .search(omemo, &BareJid::new(BO).unwrap(), query)
            .into_iter()
            .map(|m| m.body)
            .collect();
        found.sort();
        found
    }

    #[test]
    fn what_was_read_is_found_in_the_next_session() {
        let dir = tempfile::tempdir().unwrap();
        let bo = BareJid::new(BO).unwrap();
        let omemo = Omemo::open(dir.path(), [7; 32]).unwrap();
        let mut index = Index::default();
        index.keep(
            &omemo,
            &bo,
            &said("1", BO, "Lunch at noon?", 1),
            Known::default(),
        );
        let mut hidden = said("2", BO, "Lunch is ||soup||", 2);
        hidden.formatted = Some(Rich::spoiler("Lunch is", "soup"));
        index.keep(&omemo, &bo, &hidden, Known::default());
        // Neither plain nor unsent messages are kept.
        let mut plain = said("3", BO, "lunch in the clear", 3);
        plain.encrypted = false;
        index.keep(&omemo, &bo, &plain, Known::default());
        let mut unsent = said("4", BO, "lunch unsent", 4);
        unsent.state = MessageState::Failed;
        index.keep(&omemo, &bo, &unsent, Known::default());
        index.save(&omemo);

        for file in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(5).any(|w| w == b"Lunch"));
        }
        let mut index = Index::default();
        assert_eq!(
            found(&mut index, &omemo, "lunch"),
            ["Lunch at noon?", "Lunch is ||soup||"]
        );
        let again = index.search(&omemo, &bo, "soup");
        assert_eq!(again[0].formatted, hidden.formatted);
        assert_eq!(again[0].timestamp_ms, 2);
    }

    #[test]
    fn a_message_shown_under_another_id_is_kept_once() {
        let omemo = Omemo::in_memory();
        let bo = BareJid::new(BO).unwrap();
        let mut index = Index::default();
        index.keep(
            &omemo,
            &bo,
            &said("live", BO, "hello", 1),
            Known {
                ids: vec!["7".into()],
                ..Known::default()
            },
        );
        index.keep(&omemo, &bo, &said("7", BO, "hello", 1), Known::default());
        assert_eq!(found(&mut index, &omemo, "hello"), ["hello"]);
        // The same id from someone else replaces nothing.
        index.keep(
            &omemo,
            &bo,
            &said("7", "eve@example.org", "hello!", 2),
            Known::default(),
        );
        assert_eq!(found(&mut index, &omemo, "hello"), ["hello"]);
    }

    #[test]
    fn corrections_and_deletions_change_what_is_found() {
        let omemo = Omemo::in_memory();
        let bo = BareJid::new(BO).unwrap();
        let mut index = Index::default();
        for (id, body) in [("1", "first"), ("2", "second"), ("3", "third")] {
            index.keep(&omemo, &bo, &said(id, BO, body, 1), Known::default());
        }
        let new = said("x", BO, "corrected", 5);
        index.change(
            &omemo,
            &bo,
            "1",
            "eve@example.org",
            None,
            Change::Correct(&new),
        );
        index.change(&omemo, &bo, "2", "eve@example.org", None, Change::Delete);
        assert_eq!(found(&mut index, &omemo, "first"), ["first"]);
        assert_eq!(found(&mut index, &omemo, "second"), ["second"]);
        index.change(&omemo, &bo, "1", BO, None, Change::Correct(&new));
        index.change(&omemo, &bo, "2", BO, None, Change::Delete);
        assert_eq!(found(&mut index, &omemo, "first"), [""; 0]);
        assert_eq!(found(&mut index, &omemo, "corrected"), ["corrected"]);
        assert_eq!(found(&mut index, &omemo, "second"), [""; 0]);

        let mut deleted = said("3", BO, "Message deleted", 1);
        deleted.kind = MessageKind::Redacted;
        index.keep(&omemo, &bo, &deleted, Known::default());
        assert_eq!(found(&mut index, &omemo, "third"), [""; 0]);

        // A contact cannot delete the user's own.
        let own = "alice@example.org";
        index.keep(&omemo, &bo, &said("5", own, "mine", 1), Known::default());
        for change in [Change::Delete, Change::Moderate] {
            index.change(&omemo, &bo, "5", BO, None, change);
        }
        assert_eq!(found(&mut index, &omemo, "mine"), ["mine"]);

        // Whoever takes a nickname over is not who had it.
        let known = Known {
            occupant: Some("a".into()),
            ..Known::default()
        };
        index.keep(&omemo, &bo, &said("4", BO, "fourth", 1), known);
        index.change(&omemo, &bo, "4", BO, Some("b"), Change::Delete);
        assert_eq!(found(&mut index, &omemo, "fourth"), ["fourth"]);
    }

    #[test]
    fn only_the_newest_are_kept() {
        let mut texts = Texts::from_entries(
            (0..5)
                .map(|i| Entry::new(&said(&i.to_string(), BO, "hi", i), Known::default()))
                .collect(),
        );
        texts.prune(2);
        let mut left: Vec<i64> = texts.entries.values().map(|e| e.at).collect();
        left.sort();
        assert_eq!(left, [3, 4]);
        assert_eq!(texts.ids.len(), 2);
    }
}
