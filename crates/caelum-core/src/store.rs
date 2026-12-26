// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! In-memory collections the UI keeps per account, with the merge rules every
//! backend relies on. Kept free of UI types so they can be unit tested.

use std::collections::HashMap;

use crate::model::{Conversation, ConversationId, Message, MessageState};

/// Messages of one conversation, ordered by timestamp, unique by id.
#[derive(Default, Debug, Clone)]
pub struct Timeline {
    messages: Vec<Message>,
    /// Whether the start of history was reached; no more "load older".
    pub at_start: bool,
    /// A "load older" request is in flight.
    pub loading_older: bool,
    /// Who is typing, by display name.
    pub typing: Vec<String>,
}

impl Timeline {
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Replaces the whole timeline. Backends that hold their own ordered view
    /// (Matrix) send this; order is kept as given.
    pub fn reset(&mut self, messages: Vec<Message>) {
        // A live update can arrive while pagination is still running.
        // Matrix reports completion separately, even for empty pages.
        self.messages = messages;
    }

    /// Inserts or replaces messages by id and keeps the list sorted by
    /// timestamp. Messages with equal timestamps keep arrival order. A
    /// receipt already applied survives a plain "sent" copy of the message,
    /// such as one from the archive.
    pub fn upsert(&mut self, incoming: impl IntoIterator<Item = Message>) {
        for mut message in incoming {
            if let Some(existing) = self.messages.iter_mut().find(|m| m.id == message.id) {
                if existing.state.is_receipt() && message.state == MessageState::Sent {
                    message.state = existing.state;
                }
                *existing = message;
                continue;
            }
            // Most messages arrive newest-last, so search from the back.
            let pos = self
                .messages
                .iter()
                .rposition(|m| m.timestamp_ms <= message.timestamp_ms)
                .map_or(0, |i| i + 1);
            self.messages.insert(pos, message);
        }
        self.loading_older = false;
    }

    /// Takes over what `other` knows of the receipts of messages in both, as
    /// those of a conversation and one of its threads.
    pub fn copy_receipts(&mut self, other: &Timeline) {
        let known: HashMap<&str, MessageState> = other
            .messages
            .iter()
            .filter(|m| m.own && m.state.is_receipt())
            .map(|m| (m.id.as_str(), m.state))
            .collect();
        for message in &mut self.messages {
            let state = known.get(message.id.as_str()).copied();
            if let Some(state) = state
                .filter(|_| matches!(message.state, MessageState::Sent | MessageState::Delivered))
            {
                message.state = state;
            }
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.messages.retain(|m| m.id != id);
    }

    /// Applies a recipient's receipt for the own message `id`: `Delivered`
    /// marks that message, `Read` it and every earlier own message. A state
    /// never moves backwards. Returns whether anything changed.
    pub fn apply_receipt(&mut self, id: &str, state: MessageState) -> bool {
        let Some(pos) = self.messages.iter().position(|m| m.id == id) else {
            return false;
        };
        let range = match state {
            MessageState::Read => 0..=pos,
            MessageState::Delivered => pos..=pos,
            _ => return false,
        };
        let mut changed = false;
        for message in &mut self.messages[range] {
            let upgrade = matches!(
                (message.state, state),
                (
                    MessageState::Sent,
                    MessageState::Delivered | MessageState::Read
                ) | (MessageState::Delivered, MessageState::Read)
            );
            if message.own && upgrade {
                message.state = state;
                changed = true;
            }
        }
        changed
    }
}

/// Conversations of one account, most recent activity first.
#[derive(Default, Debug, Clone)]
pub struct ConversationList {
    items: Vec<Conversation>,
    /// Where each conversation is in `items`.
    index: HashMap<ConversationId, usize>,
}

fn activity(conversation: &Conversation) -> i64 {
    conversation.last_activity_ms.unwrap_or(0)
}

impl ConversationList {
    pub fn items(&self) -> &[Conversation] {
        &self.items
    }

    pub fn get(&self, id: &ConversationId) -> Option<&Conversation> {
        self.index.get(id).map(|&ix| &self.items[ix])
    }

    pub fn reset(&mut self, items: Vec<Conversation>) {
        self.items = items;
        // Stable sort: equal activity keeps the backend's order.
        self.items.sort_by_key(|c| std::cmp::Reverse(activity(c)));
        self.index.clear();
        for (ix, conversation) in self.items.iter().enumerate() {
            // Were one listed twice, the first would count.
            self.index.entry(conversation.id.clone()).or_insert(ix);
        }
    }

    /// Adds a conversation or replaces it, and moves it to its place. Among
    /// others with the same activity it stays on the side it came from.
    pub fn upsert(&mut self, conversation: Conversation) {
        let now = activity(&conversation);
        let from = match self.index.get(&conversation.id) {
            Some(&ix) => {
                self.items[ix] = conversation;
                ix
            }
            None => {
                self.index.insert(conversation.id.clone(), self.items.len());
                self.items.push(conversation);
                self.items.len() - 1
            }
        };
        let up = self.items[..from].partition_point(|c| activity(c) >= now);
        if up < from {
            self.items[up..=from].rotate_right(1);
            self.reindex(up, from + 1);
        } else {
            let down = self.items[from + 1..].partition_point(|c| activity(c) > now);
            self.items[from..=from + down].rotate_left(1);
            self.reindex(from, from + down + 1);
        }
    }

    pub fn remove(&mut self, id: &ConversationId) {
        if let Some(ix) = self.index.remove(id) {
            self.items.remove(ix);
            self.reindex(ix, self.items.len());
        }
    }

    /// Notes the new places of the conversations from `start` to `end`.
    fn reindex(&mut self, start: usize, end: usize) {
        for ix in start..end {
            if let Some(at) = self.index.get_mut(&self.items[ix].id) {
                *at = ix;
            }
        }
    }
}

/// All timelines of one account.
#[derive(Default, Debug)]
pub struct Timelines(HashMap<ConversationId, Timeline>);

impl Timelines {
    pub fn get(&self, id: &ConversationId) -> Option<&Timeline> {
        self.0.get(id)
    }

    pub fn entry(&mut self, id: ConversationId) -> &mut Timeline {
        self.0.entry(id).or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ConversationKind;

    fn msg(id: &str, ts: i64) -> Message {
        Message::text(id, "@a:example.org", id, ts)
    }

    fn ids(t: &Timeline) -> Vec<&str> {
        t.messages().iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn upsert_sorts_by_timestamp() {
        let mut t = Timeline::default();
        t.upsert([msg("b", 20), msg("a", 10), msg("c", 30)]);
        assert_eq!(ids(&t), ["a", "b", "c"]);
    }

    #[test]
    fn a_thread_shows_the_receipts_of_its_conversation() {
        let own = |id: &str, ts| Message {
            own: true,
            ..msg(id, ts)
        };
        let mut conversation = Timeline::default();
        conversation.upsert([own("a", 1), msg("b", 2), own("c", 3)]);
        let mut thread = Timeline::default();
        thread.reset(vec![own("a", 1), own("c", 3)]);
        // Of a message that is not in the thread.
        conversation.apply_receipt("b", MessageState::Read);
        thread.copy_receipts(&conversation);
        let states: Vec<_> = thread.messages().iter().map(|m| m.state).collect();
        assert_eq!(states, [MessageState::Read, MessageState::Sent]);
    }

    #[test]
    fn upsert_prepends_older_history() {
        let mut t = Timeline::default();
        t.upsert([msg("new", 100)]);
        t.upsert([msg("old1", 1), msg("old2", 2)]);
        assert_eq!(ids(&t), ["old1", "old2", "new"]);
    }

    #[test]
    fn upsert_replaces_by_id() {
        let mut t = Timeline::default();
        let mut echo = msg("x", 5);
        echo.state = MessageState::Sending;
        t.upsert([echo]);
        let mut sent = msg("x", 5);
        sent.body = "edited".into();
        t.upsert([sent]);
        assert_eq!(t.len(), 1);
        assert_eq!(t.messages()[0].state, MessageState::Sent);
        assert_eq!(t.messages()[0].body, "edited");
    }

    #[test]
    fn equal_timestamps_keep_arrival_order() {
        let mut t = Timeline::default();
        t.upsert([msg("1", 7), msg("2", 7), msg("3", 7)]);
        assert_eq!(ids(&t), ["1", "2", "3"]);
    }

    #[test]
    fn upsert_clears_loading_flag() {
        let mut t = Timeline {
            loading_older: true,
            ..Default::default()
        };
        t.upsert([]);
        assert!(!t.loading_older);
    }

    fn own(id: &str, ts: i64) -> Message {
        let mut m = msg(id, ts);
        m.own = true;
        m
    }

    fn states(t: &Timeline) -> Vec<MessageState> {
        t.messages().iter().map(|m| m.state).collect()
    }

    #[test]
    fn read_receipt_covers_earlier_own_messages() {
        let mut t = Timeline::default();
        t.upsert([own("a", 1), msg("theirs", 2), own("b", 3), own("c", 4)]);
        assert!(t.apply_receipt("a", MessageState::Delivered));
        assert!(t.apply_receipt("b", MessageState::Read));
        use MessageState::*;
        assert_eq!(states(&t), [Read, Sent, Read, Sent]);
        // Never backwards, and unknown ids change nothing.
        assert!(!t.apply_receipt("b", Delivered));
        assert!(!t.apply_receipt("missing", Read));
        assert_eq!(states(&t), [Read, Sent, Read, Sent]);
    }

    #[test]
    fn archive_copy_keeps_the_receipt() {
        let mut t = Timeline::default();
        t.upsert([own("a", 1)]);
        t.apply_receipt("a", MessageState::Read);
        t.upsert([own("a", 1)]);
        assert_eq!(t.messages()[0].state, MessageState::Read);
        let mut failed = own("a", 1);
        failed.state = MessageState::Failed;
        t.upsert([failed]);
        assert_eq!(t.messages()[0].state, MessageState::Failed);
    }

    #[test]
    fn conversations_sort_by_recent_activity() {
        let mut list = ConversationList::default();
        let mut a = Conversation::new("a", "A", ConversationKind::Direct);
        a.last_activity_ms = Some(10);
        let mut b = Conversation::new("b", "B", ConversationKind::Group);
        b.last_activity_ms = Some(20);
        list.reset(vec![a.clone(), b]);
        assert_eq!(list.items()[0].id.0, "b");
        a.last_activity_ms = Some(30);
        list.upsert(a);
        assert_eq!(list.items()[0].id.0, "a");
        assert_eq!(list.items().len(), 2);
    }

    #[test]
    fn conversations_are_found_wherever_they_move() {
        let mut list = ConversationList::default();
        let mut expected: Vec<Conversation> = Vec::new();
        // The list has to agree with replacing in place and sorting stably.
        for step in 0..400i64 {
            let name = (step * 7 % 23).to_string();
            if step % 11 == 10 {
                let id = ConversationId(name);
                list.remove(&id);
                expected.retain(|c| c.id != id);
            } else {
                let mut c = Conversation::new(name.clone(), name, ConversationKind::Group);
                c.last_activity_ms = (step % 5 != 0).then_some(step * 13 % 9);
                match expected.iter_mut().find(|e| e.id == c.id) {
                    Some(old) => *old = c.clone(),
                    None => expected.push(c.clone()),
                }
                expected.sort_by_key(|c| std::cmp::Reverse(activity(c)));
                list.upsert(c);
            }
            let ids = |all: &[Conversation]| all.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
            assert_eq!(ids(list.items()), ids(&expected), "step {step}");
            for c in &expected {
                assert_eq!(list.get(&c.id).map(|c| &c.id), Some(&c.id));
            }
        }
        assert!(list.get(&ConversationId("gone".into())).is_none());
    }
}
