// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Messages this device has read, kept for what a server cannot find: the
//! encrypted ones, to be searched, as it cannot read them, and those in
//! threads, as an archive cannot be asked for the messages of one.
//!
//! Each conversation has a file of its own, encrypted with the key of the
//! OMEMO state and next to it, so that a new message rewrites only its
//! conversation's. What changed lately is in a second, small file, so that
//! a new message need not rewrite the first either. Corrections and
//! retractions change what is kept, also of messages that are not loaded.

use std::collections::{BTreeSet, HashMap, HashSet};

use caelum_core::markup::{Rich, split_spoiler};
use caelum_core::{Message, MessageKind, MessageState};
use caelum_omemo::Omemo;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio_xmpp::jid::BareJid;

/// Messages kept of each conversation, the newest.
const KEPT: usize = 10_000;
/// Changes to a conversation written apart from the rest of it, before they
/// are written with it.
const RECENT: usize = 200;

/// What an index is for.
#[derive(Clone, Copy, Default)]
enum Kind {
    #[default]
    Search,
    Threads,
}

/// The index of every conversation used this session.
#[derive(Default)]
pub struct Index {
    kind: Kind,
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
    /// The last [`Entry::order`] given.
    order: u64,
    /// The keys of what changed, or went, since all of it was written.
    recent: HashSet<String>,
    /// What [`digest`] gives of the file with all of it, once there is one.
    written: Option<String>,
}

/// The file of what changed since the one with all of a conversation.
#[derive(Serialize, Deserialize)]
struct Recent<E> {
    /// The file it goes with, by its [`digest`]: once that is written anew,
    /// what is here is in it, or outdated.
    of: String,
    gone: Vec<String>,
    entries: Vec<E>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn digest(contents: &[u8]) -> String {
    hex(&Sha1::digest(contents))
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
    /// Its place among those sent in the same millisecond: they keep the
    /// order they came in, as in the timeline. 0 until it is kept, and in
    /// files of older versions.
    #[serde(default)]
    order: u64,
    body: String,
    /// An action by the sender (`/me`).
    #[serde(default)]
    emote: bool,
    /// The marked part of the body is hidden.
    #[serde(default)]
    spoiler: bool,
    #[serde(default)]
    edited: bool,
    /// It was sent unencrypted.
    #[serde(default)]
    plain: bool,
    /// It was deleted, and is only here as the start of a thread.
    #[serde(default)]
    deleted: bool,
    /// The thread it is in, or starts by being answered.
    #[serde(default)]
    thread: Option<InThread>,
}

/// A message's place in a thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InThread {
    /// The thread's id.
    pub id: String,
    /// It is the one that the thread's first message answers.
    pub starts: bool,
}

/// A message kept of a thread.
pub struct Kept {
    /// All that it is known by.
    pub ids: Vec<String>,
    pub message: Message,
    pub starts: bool,
}

/// How the timeline knows a message, beside the id it shows it under.
#[derive(Default)]
pub struct Known {
    pub ids: Vec<String>,
    pub occupant: Option<String>,
}

/// A change to a message that is not loaded.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    /// Its sender deleted it.
    Delete,
    /// Its room removed it.
    Moderate,
    Correct(&'a Message),
}

fn file(kind: Kind, conversation: &BareJid) -> String {
    let kind = match kind {
        Kind::Search => "search",
        Kind::Threads => "threads",
    };
    format!("{kind}-{}", digest(conversation.as_str().as_bytes()))
}

/// The file of what changed lately.
fn recent_file(kind: Kind, conversation: &BareJid) -> String {
    format!("{}-recent", file(kind, conversation))
}

impl Texts {
    fn from_entries(entries: Vec<Entry>) -> Self {
        let mut texts = Self::default();
        for entry in entries {
            texts.insert(entry);
        }
        texts.recent.clear();
        texts
    }

    /// Reads what is kept of `conversation`.
    fn load(kind: Kind, omemo: &Omemo, conversation: &BareJid) -> Self {
        let read = |name: String| {
            omemo.read_file(&name).unwrap_or_else(|e| {
                log::warn!("starting the search index of a chat over: {e}");
                None
            })
        };
        let Some(all) = read(file(kind, conversation)) else {
            return Self::default();
        };
        let entries = match serde_json::from_slice(&all) {
            Ok(entries) => entries,
            Err(e) => {
                log::warn!("starting the search index of a chat over: {e}");
                return Self::default();
            }
        };
        let mut texts = Self::from_entries(entries);
        let written = digest(&all);
        if let Some(bytes) = read(recent_file(kind, conversation)) {
            match serde_json::from_slice::<Recent<Entry>>(&bytes) {
                Ok(recent) if recent.of == written => {
                    for key in recent.gone {
                        texts.recent.insert(key.clone());
                        texts.remove(&key);
                    }
                    for entry in recent.entries {
                        texts.insert(entry);
                    }
                }
                Ok(_) => {}
                Err(e) => log::warn!("what a chat's search index had lately is lost: {e}"),
            }
        }
        texts.written = Some(written);
        texts
    }

    /// Writes what changed: apart, or with the rest once it is much.
    fn save(&mut self, kind: Kind, omemo: &Omemo, conversation: &BareJid) -> Result<(), String> {
        let write =
            |name: String, json: &[u8]| omemo.write_file(&name, json).map_err(|e| e.to_string());
        if let Some(of) = self.written.clone()
            && self.recent.len() <= RECENT
        {
            let (kept, gone): (Vec<&String>, _) = self
                .recent
                .iter()
                .partition(|key| self.entries.contains_key(*key));
            let recent = Recent {
                of,
                gone: gone.into_iter().cloned().collect(),
                entries: kept.iter().map(|key| &self.entries[*key]).collect(),
            };
            let json = serde_json::to_vec(&recent).map_err(|e| e.to_string())?;
            return write(recent_file(kind, conversation), &json);
        }
        self.prune(KEPT);
        let mut entries: Vec<&Entry> = self.entries.values().collect();
        entries.sort_by_key(|e| e.when());
        let json = serde_json::to_vec(&entries).map_err(|e| e.to_string())?;
        write(file(kind, conversation), &json)?;
        self.written = Some(digest(&json));
        self.recent.clear();
        Ok(())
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
            entry.order = old.order;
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
        if entry.order == 0 {
            entry.order = self.order + 1;
        }
        self.order = self.order.max(entry.order);
        for id in &entry.ids {
            self.ids.entry(id.clone()).or_insert_with(|| key.clone());
        }
        self.recent.insert(key.clone());
        self.entries.insert(key, entry);
        true
    }

    fn remove(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.remove(key) else {
            return false;
        };
        self.recent.insert(key.to_owned());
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
        let mut by_age: Vec<((i64, u64), String)> = self
            .entries
            .iter()
            .map(|(key, e)| (e.when(), key.clone()))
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
            order: 0,
            body: message.body.clone(),
            emote: message.kind == MessageKind::Emote,
            spoiler: message.formatted.as_ref().is_some_and(Rich::has_spoilers),
            edited: message.edited,
            plain: !message.encrypted,
            deleted: message.kind == MessageKind::Redacted,
            thread: None,
        }
    }

    /// What to sort by, oldest first.
    fn when(&self) -> (i64, u64) {
        (self.at, self.order)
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
        message.encrypted = !self.plain;
        message.edited = self.edited;
        if self.emote {
            message.kind = MessageKind::Emote;
        }
        if self.deleted {
            message.kind = MessageKind::Redacted;
            message.body = "Message deleted".into();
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
            .or_insert_with(|| Texts::load(self.kind, omemo, conversation))
    }

    /// An index of the messages in threads.
    pub fn of_threads() -> Self {
        Self {
            kind: Kind::Threads,
            ..Self::default()
        }
    }

    /// Keeps a message in a thread as it shows now, or drops it once
    /// deleted, unless the thread starts with it.
    pub fn keep_in_thread(
        &mut self,
        omemo: &Omemo,
        conversation: &BareJid,
        message: &Message,
        known: Known,
        thread: InThread,
    ) {
        if matches!(message.state, MessageState::Sending | MessageState::Failed) {
            return;
        }
        let mut entry = Entry::new(message, known);
        let drop = entry.deleted && !thread.starts;
        entry.thread = Some(thread);
        // A file without a caption.
        if entry.body.is_empty() && !entry.deleted {
            entry.body = message.preview();
        }
        let texts = self.texts(omemo, conversation);
        let changed = match texts.find(&entry.ids, &entry.sender) {
            Some(key) if drop => texts.remove(&key),
            None if drop => false,
            _ => texts.insert(entry),
        };
        if changed {
            self.changed.insert(conversation.clone());
        }
    }

    /// The thread that a message known by `id` is in, or starts, if this
    /// conversation is loaded.
    pub fn thread_of(&self, conversation: &BareJid, id: &str) -> Option<&str> {
        let texts = self.conversations.get(conversation)?;
        let thread = texts.entries.get(texts.ids.get(id)?)?.thread.as_ref()?;
        Some(&thread.id)
    }

    /// What is kept of a thread, oldest first.
    pub fn thread(&mut self, omemo: &Omemo, conversation: &BareJid, thread: &str) -> Vec<Kept> {
        let mut kept: Vec<(&Entry, bool)> = self
            .texts(omemo, conversation)
            .entries
            .values()
            .filter_map(|entry| {
                let place = entry.thread.as_ref().filter(|place| place.id == thread)?;
                Some((entry, place.starts))
            })
            .collect();
        kept.sort_by_key(|(entry, starts)| (!starts, entry.when()));
        kept.into_iter()
            .map(|(entry, starts)| Kept {
                ids: entry.ids.clone(),
                message: entry.message(),
                starts,
            })
            .collect()
    }

    /// The threads kept of a conversation, each with the id of the first
    /// message kept of it.
    pub fn threads(&mut self, omemo: &Omemo, conversation: &BareJid) -> HashMap<String, String> {
        let mut first: HashMap<&str, (bool, (i64, u64), &str)> = HashMap::new();
        for (key, entry) in &self.texts(omemo, conversation).entries {
            let Some(place) = &entry.thread else { continue };
            let this = (!place.starts, entry.when(), key.as_str());
            let known = first.entry(&place.id).or_insert(this);
            *known = this.min(*known);
        }
        first
            .into_iter()
            .map(|(thread, (_, _, id))| (thread.to_owned(), id.to_owned()))
            .collect()
    }

    /// Keeps a message as it shows now, or drops it once deleted. Leaves
    /// alone what is not an encrypted message with a text, or was not sent.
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
            Change::Delete | Change::Moderate
                if match change {
                    Change::Delete => by_sender,
                    _ => by_room,
                } =>
            {
                if entry.thread.as_ref().is_some_and(|place| place.starts) {
                    entry.body.clear();
                    entry.deleted = true;
                    texts.recent.insert(key);
                    true
                } else {
                    texts.remove(&key)
                }
            }
            // What was encrypted is not corrected in the clear.
            Change::Correct(new) if by_sender && (new.encrypted || entry.plain) => {
                entry.body = new.body.clone();
                entry.emote = new.kind == MessageKind::Emote;
                entry.spoiler = new.formatted.as_ref().is_some_and(Rich::has_spoilers);
                entry.edited = true;
                texts.recent.insert(key);
                true
            }
            _ => false,
        };
        if changed {
            self.changed.insert(conversation.clone());
        }
    }

    /// The messages kept of `conversation` that hold every word of `query`,
    /// newest first.
    pub fn search(&mut self, omemo: &Omemo, conversation: &BareJid, query: &str) -> Vec<Message> {
        let mut found: Vec<&Entry> = self
            .texts(omemo, conversation)
            .entries
            .values()
            .filter(|e| caelum_core::matches_query(&e.body, query))
            .collect();
        found.sort_by_key(|e| std::cmp::Reverse(e.when()));
        found.into_iter().map(Entry::message).collect()
    }

    /// Writes the conversations that changed.
    pub fn save(&mut self, omemo: &Omemo) {
        for conversation in std::mem::take(&mut self.changed) {
            let Some(texts) = self.conversations.get_mut(&conversation) else {
                continue;
            };
            if let Err(e) = texts.save(self.kind, omemo, &conversation) {
                log::warn!("saving the index of a chat: {e}");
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
    fn a_new_message_does_not_rewrite_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let bo = BareJid::new(BO).unwrap();
        let omemo = Omemo::open(dir.path(), [7; 32]).unwrap();
        let mut index = Index::default();
        let keep = |index: &mut Index, id: &str, body: &str| {
            index.keep(&omemo, &bo, &said(id, BO, body, 1), Known::default());
        };
        let bodies = |omemo: &Omemo| found(&mut Index::default(), omemo, "said");
        keep(&mut index, "1", "said first");
        keep(&mut index, "2", "said second");
        index.save(&omemo);
        let all = std::fs::read(dir.path().join(file(Kind::Search, &bo))).unwrap();
        keep(&mut index, "3", "said third");
        index.change(&omemo, &bo, "1", BO, None, Change::Delete);
        index.save(&omemo);
        let new = said("x", BO, "said better", 5);
        index.change(&omemo, &bo, "2", BO, None, Change::Correct(&new));
        index.save(&omemo);
        assert_eq!(
            std::fs::read(dir.path().join(file(Kind::Search, &bo))).unwrap(),
            all
        );
        assert_eq!(bodies(&omemo), ["said better", "said third"]);

        // A session that goes on from there keeps the earlier changes.
        let mut index = Index::default();
        keep(&mut index, "4", "said fourth");
        index.save(&omemo);
        assert_eq!(bodies(&omemo), ["said better", "said fourth", "said third"]);

        // Once all is written again, what was written apart before, as a
        // crash leaves it, brings nothing back.
        let apart = std::fs::read(dir.path().join(recent_file(Kind::Search, &bo))).unwrap();
        index.change(&omemo, &bo, "3", BO, None, Change::Delete);
        for i in 0..RECENT {
            keep(&mut index, &format!("more-{i}"), "more");
        }
        index.save(&omemo);
        assert_ne!(
            std::fs::read(dir.path().join(file(Kind::Search, &bo))).unwrap(),
            all
        );
        std::fs::write(dir.path().join(recent_file(Kind::Search, &bo)), apart).unwrap();
        assert_eq!(bodies(&omemo), ["said better", "said fourth"]);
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

    #[test]
    fn what_was_sent_at_the_same_time_keeps_its_order() {
        let dir = tempfile::tempdir().unwrap();
        let bo = BareJid::new(BO).unwrap();
        let omemo = Omemo::open(dir.path(), [7; 32]).unwrap();
        // Written apart from the others, then with them.
        let count = RECENT + 50;
        let id = |i: usize| format!("{:x}-{i}", i * 7919 % 16);
        let ids: Vec<String> = (0..count).map(id).collect();
        for part in [0..1, 1..20, 20..count] {
            let mut index = Index::of_threads();
            for i in part.clone() {
                let thread = InThread {
                    id: "t".into(),
                    starts: false,
                };
                let message = said(&ids[i], BO, "said", 1);
                index.keep_in_thread(&omemo, &bo, &message, Known::default(), thread.clone());
                // One that changes stays where it is.
                let mut edited = said(&ids[0], BO, "edited", 1);
                edited.edited = i % 2 == 0;
                index.keep_in_thread(&omemo, &bo, &edited, Known::default(), thread);
            }
            index.save(&omemo);

            let mut index = Index::of_threads();
            let kept = index.thread(&omemo, &bo, "t").into_iter();
            let kept: Vec<String> = kept.map(|k| k.message.id).collect();
            assert_eq!(kept, ids[..part.end]);
            assert_eq!(index.threads(&omemo, &bo)["t"], ids[0]);
            let found = index.search(&omemo, &bo, "said").into_iter();
            let mut found: Vec<String> = found.map(|m| m.id).collect();
            found.reverse();
            assert_eq!(found, ids[1..part.end]);
        }
    }

    #[test]
    fn threads_are_kept_with_their_start() {
        let dir = tempfile::tempdir().unwrap();
        let bo = BareJid::new(BO).unwrap();
        let omemo = Omemo::open(dir.path(), [7; 32]).unwrap();
        let mut index = Index::of_threads();
        let keep = |index: &mut Index, id: &str, at: i64, starts: bool| {
            let mut message = said(id, BO, id, at);
            message.encrypted = false;
            let thread = InThread {
                id: "t".into(),
                starts,
            };
            index.keep_in_thread(&omemo, &bo, &message, Known::default(), thread);
        };
        keep(&mut index, "late", 3, false);
        keep(&mut index, "early", 2, false);
        // Sent at the same time as the answer to it.
        keep(&mut index, "start", 2, true);
        index.save(&omemo);

        let mut index = Index::of_threads();
        let bodies = |index: &mut Index| -> Vec<String> {
            let kept = index.thread(&omemo, &bo, "t").into_iter();
            kept.map(|k| k.message.body).collect()
        };
        assert_eq!(bodies(&mut index), ["start", "early", "late"]);
        assert_eq!(index.thread_of(&bo, "late"), Some("t"));
        assert_eq!(
            index.threads(&omemo, &bo),
            HashMap::from([("t".to_owned(), "start".to_owned())])
        );
        // Deleted, a reply goes, and the start leaves its place.
        for id in ["late", "start"] {
            index.change(&omemo, &bo, id, BO, None, Change::Delete);
        }
        let kept = index.thread(&omemo, &bo, "t");
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].message.kind, MessageKind::Redacted);
        assert!(!kept[0].message.body.contains("start"));
    }
}
