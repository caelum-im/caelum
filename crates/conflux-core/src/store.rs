//! In-memory collections the UI keeps per account, with the merge rules every
//! backend relies on. Kept free of UI types so they can be unit tested.

use std::collections::HashMap;

use crate::model::{Conversation, ConversationId, Message};

/// Messages of one conversation, ordered by timestamp, unique by id.
#[derive(Default, Debug, Clone)]
pub struct Timeline {
    messages: Vec<Message>,
    /// Whether the start of history was reached; no more "load older".
    pub at_start: bool,
    /// A "load older" request is in flight.
    pub loading_older: bool,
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
        self.messages = messages;
        self.loading_older = false;
    }

    /// Inserts or replaces messages by id and keeps the list sorted by
    /// timestamp. Messages with equal timestamps keep arrival order.
    pub fn upsert(&mut self, incoming: impl IntoIterator<Item = Message>) {
        for message in incoming {
            if let Some(existing) = self.messages.iter_mut().find(|m| m.id == message.id) {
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

    pub fn remove(&mut self, id: &str) {
        self.messages.retain(|m| m.id != id);
    }
}

/// Conversations of one account, most recent activity first.
#[derive(Default, Debug, Clone)]
pub struct ConversationList {
    items: Vec<Conversation>,
}

impl ConversationList {
    pub fn items(&self) -> &[Conversation] {
        &self.items
    }

    pub fn get(&self, id: &ConversationId) -> Option<&Conversation> {
        self.items.iter().find(|c| &c.id == id)
    }

    pub fn reset(&mut self, items: Vec<Conversation>) {
        self.items = items;
        self.sort();
    }

    pub fn upsert(&mut self, conversation: Conversation) {
        match self.items.iter_mut().find(|c| c.id == conversation.id) {
            Some(existing) => *existing = conversation,
            None => self.items.push(conversation),
        }
        self.sort();
    }

    pub fn remove(&mut self, id: &ConversationId) {
        self.items.retain(|c| &c.id != id);
    }

    fn sort(&mut self) {
        // Stable sort: equal activity keeps the backend's order.
        self.items.sort_by(|a, b| {
            b.last_activity_ms
                .unwrap_or(0)
                .cmp(&a.last_activity_ms.unwrap_or(0))
        });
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
    use crate::model::{ConversationKind, MessageState};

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
}
