// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Threads (XEP-0201): messages that name the same thread.
//!
//! A thread has no first message of its own that all clients agree on, only
//! an id. Here it starts with the message its first one answers (XEP-0461),
//! where that is in no thread itself, as this client and others begin one;
//! else with its first message.
//!
//! Many clients put every message in some thread, a new one after each
//! pause, without anyone asking for it. So a thread's messages always show
//! in the conversation too, and in one-to-one chats only threads that
//! answer a message count as such, or those both sides wrote in, as this
//! client puts no message in one unasked.

use std::collections::HashMap;

#[cfg(test)]
use caelum_core::ThreadEntry;
use caelum_core::{Message, MessageKind, ThreadSummary};
use tokio_xmpp::jid::BareJid;

use super::{Conversation, Record, Timelines};
use crate::index::InThread;

/// The messages that name one thread.
#[derive(Default)]
pub(super) struct Thread {
    /// Each with when it was sent, oldest first.
    messages: Vec<(i64, String)>,
    /// The message it starts with, if it counts as a thread: its own first,
    /// or the one that answers.
    root: Option<String>,
    /// Whether the user wrote in it, and whether others did.
    own: bool,
    others: bool,
}

impl Timelines {
    /// The id of the thread that message `id` is in, or starts.
    pub fn thread_of(&self, conversation: &BareJid, id: &str) -> Option<&str> {
        let record = self.record(conversation, id)?;
        let conversation = self.conversations.get(conversation)?;
        conversation.thread_of(&record.message.id)
    }

    /// Whether [`Self::set_starts`] was called for this conversation.
    pub fn has_starts(&self, conversation: &BareJid) -> bool {
        self.conversations
            .get(conversation)
            .is_some_and(|c| c.starts.is_some())
    }

    /// Says what the threads known from before start with, so that they count
    /// as threads, and their messages lead there while it is not loaded.
    pub fn set_starts(&mut self, conversation: &BareJid, starts: HashMap<String, String>) {
        self.conversations
            .entry(conversation.clone())
            .or_default()
            .starts = Some(starts);
    }

    /// Where message `id` is in a thread that counts as one.
    pub fn place_in_thread(&self, conversation: &BareJid, id: &str) -> Option<InThread> {
        let record = self.record(conversation, id)?;
        let conversation = self.conversations.get(conversation)?;
        let thread = conversation.thread_of(&record.message.id)?;
        conversation.threads.get(thread)?.root.as_ref()?;
        Some(InThread {
            id: thread.to_owned(),
            starts: record.thread.is_none(),
        })
    }

    /// The ids of the threads of a conversation that count as such.
    pub fn thread_ids(&self, conversation: &BareJid) -> Vec<String> {
        let threads = self.conversations.get(conversation).map(|c| &c.threads);
        threads
            .into_iter()
            .flatten()
            .filter(|(_, thread)| thread.root.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The loaded messages of a thread, by its id.
    pub fn messages_of_thread(&self, conversation: &BareJid, thread: &str) -> Vec<Message> {
        self.conversations
            .get(conversation)
            .and_then(|c| c.threads.get(thread))
            .and_then(|t| t.messages.first())
            .map(|(_, id)| self.thread(conversation, id))
            .unwrap_or_default()
    }

    /// The thread that message `id` is in, or starts, or would start, with
    /// its first message first.
    pub fn thread(&self, conversation: &BareJid, id: &str) -> Vec<Message> {
        let Some(record) = self.record(conversation, id) else {
            return Vec::new();
        };
        let conversation = &self.conversations[conversation];
        let id = &record.message.id;
        let Some(thread) = conversation
            .thread_of(id)
            .and_then(|thread| conversation.threads.get(thread))
        else {
            return vec![conversation.render(id)];
        };
        let answered = thread
            .root
            .as_ref()
            .filter(|root| !thread.messages.iter().any(|(_, id)| id == *root));
        let mut messages: Vec<Message> = answered
            .into_iter()
            .chain(thread.messages.iter().map(|(_, id)| id))
            .map(|id| conversation.render(id))
            .collect();
        // It answers the message right above it.
        if answered.is_some()
            && let Some(first) = messages.get_mut(1)
        {
            first.reply_to = None;
        }
        messages
    }

    /// Whether the start of the thread that message `id` is in is known for
    /// sure: the message that it answers, or one that starts none yet.
    pub fn thread_starts_here(&self, conversation: &BareJid, id: &str) -> bool {
        let Some(record) = self.record(conversation, id) else {
            return false;
        };
        let conversation = &self.conversations[conversation];
        let Some(thread) = conversation.thread_of(&record.message.id) else {
            return true;
        };
        let root = conversation
            .threads
            .get(thread)
            .and_then(|t| t.root.as_ref());
        root.is_some_and(|root| conversation.records[root].thread.is_none())
    }

    /// The loaded threads of a conversation, the one with the latest message
    /// first.
    #[cfg(test)]
    pub fn threads(&self, conversation: &BareJid) -> Vec<ThreadEntry> {
        let Some(conversation) = self.conversations.get(conversation) else {
            return Vec::new();
        };
        let mut threads: Vec<(i64, ThreadEntry)> = conversation
            .threads
            .values()
            .filter_map(|thread| {
                let root = &conversation.records.get(thread.root.as_ref()?)?.message;
                let entry = ThreadEntry {
                    root: root.id.clone(),
                    sender: root.sender_name.clone(),
                    body: root.preview(),
                    summary: conversation.summary(thread)?,
                    unread: 0,
                };
                Some((thread.messages.last()?.0, entry))
            })
            .collect();
        threads.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        threads.into_iter().map(|(_, entry)| entry).collect()
    }
}

impl Conversation {
    fn thread_of(&self, id: &str) -> Option<&str> {
        let own = self.records.get(id)?.thread.as_ref();
        own.or_else(|| self.roots.get(id)).map(String::as_str)
    }

    /// The message that starts the thread message `id` is in, if it is
    /// another.
    pub(super) fn start_of_thread(&self, id: &str) -> Option<&str> {
        let root = self.threads.get(self.thread_of(id)?)?.root.as_deref()?;
        (root != id).then_some(root)
    }

    /// Adds message `id`, sent `at`, to `thread`. Returns the messages to
    /// show again.
    pub(super) fn join_thread(&mut self, id: &str, thread: &str, at: i64) -> Vec<String> {
        let own = self.records[id].message.own;
        let joined = self.threads.entry(thread.to_owned()).or_default();
        joined.own |= own;
        joined.others |= !own;
        let place = joined.messages.partition_point(|(other, _)| *other <= at);
        joined.messages.insert(place, (at, id.to_owned()));
        self.settle_thread(thread)
    }

    /// Finds the message that `thread` starts with, which changes as older
    /// ones become known. Returns the messages to show again.
    pub(super) fn settle_thread(&mut self, id: &str) -> Vec<String> {
        let Some(thread) = self.threads.get(id) else {
            return Vec::new();
        };
        let Some((_, first)) = thread.messages.first() else {
            return Vec::new();
        };
        let first = &self.records[first].message;
        let answered = self.records[&first.id]
            .answers
            .as_ref()
            .and_then(|answers| self.records.get(self.ids.get(answers)?))
            .filter(|record| {
                record.thread.is_none()
                    && record.message.timestamp_ms <= first.timestamp_ms
                    // Another thread may have started there at the same time.
                    && self.roots.get(&record.message.id).is_none_or(|t| t == id)
            })
            .map(|record| record.message.id.clone());
        let counts = self
            .starts
            .as_ref()
            .is_some_and(|starts| starts.contains_key(id))
            || match self.group {
                true => thread.messages.len() > 1,
                false => thread.own && thread.others,
            };
        let root = answered.or_else(|| counts.then(|| first.id.clone()));
        let before = thread.root.clone();
        let mut again: Vec<String> = root.iter().cloned().collect();
        if before != root {
            match (&before, &root) {
                (Some(before), Some(_)) => {
                    again.push(before.clone());
                    again.push(first.id.clone());
                }
                // All of them tell that they are in a thread, or no longer.
                _ => again.extend(thread.messages.iter().map(|(_, id)| id.clone())),
            }
            if let Some(before) = before {
                self.roots.remove(&before);
            }
            if let Some(root) = &root {
                self.roots.insert(root.clone(), id.to_owned());
            }
            self.threads.get_mut(id).expect("known thread").root = root;
        }
        let mut seen = std::collections::HashSet::new();
        again.retain(|id| seen.insert(id.clone()));
        again
    }

    /// Has a message show the thread it starts, or that it is in one.
    pub(super) fn show_thread(&self, id: &str, record: &Record, message: &mut Message) {
        let Some(name) = self.thread_of(id) else {
            return;
        };
        let Some(thread) = self.threads.get(name) else {
            return;
        };
        // It starts with an earlier message, yet to be loaded.
        if let Some(start) = self.starts.as_ref().and_then(|starts| starts.get(name))
            && !self.ids.contains_key(start)
        {
            if record.message.kind != MessageKind::Redacted {
                message.in_thread = Some(start.clone());
            }
            return;
        }
        match &thread.root {
            Some(root) if root == id => message.thread = self.summary(thread),
            Some(root) if record.message.kind != MessageKind::Redacted => {
                message.in_thread = Some(root.clone());
            }
            _ => {}
        }
    }

    /// The replies in a thread, if there are any left.
    fn summary(&self, thread: &Thread) -> Option<ThreadSummary> {
        let replies = || {
            thread
                .messages
                .iter()
                .rev()
                .filter(|(_, id)| Some(id) != thread.root.as_ref())
                .filter_map(|(_, id)| Some(&self.records.get(id)?.message))
                .filter(|m| m.kind != MessageKind::Redacted)
        };
        let latest = replies().next()?;
        Some(ThreadSummary {
            replies: replies().count() as u32,
            latest: Some((latest.sender_name.clone(), latest.preview())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{Action, Parsed, ReplyRef};

    fn room() -> BareJid {
        BareJid::new("room@muc.example.org").unwrap()
    }

    fn said(id: &str, at: i64, thread: Option<&str>, answers: Option<&str>) -> Parsed {
        let mut message = Message::text(id, format!("{}/ann", room()), id, at);
        message.sender_name = "ann".into();
        Parsed {
            room_id: Some(format!("sid-{id}")),
            thread: thread.map(str::to_owned),
            reply: answers.map(|id| ReplyRef {
                id: format!("sid-{id}"),
                quote: None,
            }),
            ..Parsed::own(room(), true, message, Action::New)
        }
    }

    fn ids(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn a_thread_starts_with_the_message_its_first_one_answers() {
        let mut t = Timelines::default();
        t.apply(said("m1", 1, None, None));
        assert!(t.thread_starts_here(&room(), "m1"));
        assert_eq!(ids(&t.thread(&room(), "m1")), ["m1"]);
        t.apply(said("m2", 2, None, None));
        let out = t.apply(said("a", 3, Some("t"), Some("m1")));
        assert_eq!(ids(&out), ["a", "m1"]);
        assert_eq!(out[0].in_thread.as_deref(), Some("m1"));
        assert_eq!(out[1].thread.as_ref().unwrap().replies, 1);
        let out = t.apply(said("b", 4, Some("t"), None));
        assert_eq!(ids(&out), ["b", "m1"]);
        let summary = out[1].thread.clone().unwrap();
        assert_eq!(summary.replies, 2);
        assert_eq!(summary.latest, Some(("ann".into(), "b".into())));
        assert_eq!(t.thread_of(&room(), "m1"), Some("t"));
        assert_eq!(t.thread_of(&room(), "b"), Some("t"));
        assert_eq!(t.thread_of(&room(), "m2"), None);
        let thread = t.thread(&room(), "b");
        assert_eq!(ids(&thread), ["m1", "a", "b"]);
        assert_eq!(thread[1].reply_to, None);
        assert!(t.thread_starts_here(&room(), "b"));
        assert_eq!(t.threads(&room())[0].root, "m1");

        // Deleting a reply takes it out of the count.
        let deleted = Action::Retraction {
            target: "sid-b".into(),
        };
        let out = t.apply(Parsed {
            action: deleted,
            ..said("x", 5, None, None)
        });
        assert_eq!(ids(&out), ["b", "m1"]);
        assert_eq!(out[0].in_thread, None);
        assert_eq!(out[1].thread.as_ref().unwrap().replies, 1);
    }

    #[test]
    fn a_threads_start_moves_back_as_history_loads() {
        let mut t = Timelines::default();
        assert_eq!(t.apply(said("c", 30, Some("t"), None))[0].in_thread, None);
        let out = t.apply(said("b", 20, Some("t"), None));
        assert_eq!(ids(&out), ["b", "c"]);
        assert!(out[0].thread.is_some());
        assert_eq!(out[1].in_thread.as_deref(), Some("b"));
        assert!(!t.thread_starts_here(&room(), "c"));
        let out = t.apply(said("a", 10, Some("t"), Some("m")));
        assert_eq!(ids(&out), ["a", "b"]);
        assert!(out[0].thread.is_some());
        assert_eq!(out[1].thread, None);
        // The message it answers comes last.
        let out = t.apply(said("m", 5, None, None));
        assert_eq!(ids(&out), ["m", "a"]);
        assert_eq!(out[0].thread.as_ref().unwrap().replies, 3);
        assert!(t.thread_starts_here(&room(), "c"));
        assert_eq!(ids(&t.thread(&room(), "a")), ["m", "a", "b", "c"]);
    }

    #[test]
    fn threads_no_one_asked_for_do_not_show_in_direct_chats() {
        let mut t = Timelines::default();
        let direct = |parsed: Parsed| Parsed {
            group: false,
            ..parsed
        };
        t.apply(direct(said("a", 1, Some("t"), None)));
        let out = t.apply(direct(said("b", 2, Some("t"), Some("a"))));
        assert_eq!((out.len(), out[0].in_thread.clone()), (1, None));
        assert!(t.threads(&room()).is_empty());
        // A message in it is still one to answer in a thread, which is that.
        assert_eq!(ids(&t.thread(&room(), "b")), ["a", "b"]);
        t.apply(direct(said("m", 3, None, None)));
        t.apply(direct(said("c", 4, Some("u"), Some("m"))));
        assert_eq!(t.threads(&room()).len(), 1);
        // Until the user writes in one.
        let mut own = direct(said("d", 5, Some("t"), None));
        own.message.own = true;
        assert_eq!(ids(&t.apply(own)), ["d", "a", "b"]);
        assert_eq!(t.threads(&room())[0].root, "a");
    }

    #[test]
    fn a_thread_known_from_before_leads_to_its_start() {
        let mut t = Timelines::default();
        t.set_starts(&room(), HashMap::from([("t".into(), "sid-m".into())]));
        // Alone it would be no thread.
        let out = t.apply(said("c", 30, Some("t"), None));
        assert_eq!(out[0].in_thread.as_deref(), Some("sid-m"));
        assert_eq!(out[0].thread, None);
        assert_eq!(t.thread_ids(&room()), ["t"]);
        assert!(!t.thread_starts_here(&room(), "c"));
        t.apply(said("a", 10, Some("t"), Some("m")));
        let out = t.apply(said("m", 5, None, None));
        assert_eq!(out[0].thread.as_ref().unwrap().replies, 2);
        assert_eq!(
            t.get(&room(), "c").map(|_| t.thread(&room(), "c").len()),
            Some(3)
        );
    }
}
