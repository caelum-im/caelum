// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The messages of the timeline being shown, and the list they scroll in.

use std::collections::HashMap;

use caelum_core::Message;
use gpui::{FollowMode, ListState};
use web_time::Instant;

/// What the list shows, kept beside its scroll position so that a change
/// only touches the rows it is about.
pub(super) struct MessageList {
    pub list: ListState,
    /// The messages the list currently shows, to compute splices.
    pub shown: Vec<Message>,
    /// The first message that was unread when the conversation opened,
    /// which a "New messages" line stands above.
    pub unread_marker: Option<String>,
    /// How many messages were unread when the conversation opened, until
    /// its messages load and the marker can be placed.
    unread_pending: Option<u64>,
    /// The user scrolled up from the newest messages.
    pub away_from_end: bool,
    /// Messages from others that arrived while scrolled up.
    pub missed: usize,
    /// Messages that arrived while the conversation was open, and when.
    pub arrived: HashMap<String, Instant>,
}

impl MessageList {
    pub fn new(list: ListState) -> Self {
        Self {
            list,
            shown: Vec::new(),
            unread_marker: None,
            unread_pending: None,
            away_from_end: false,
            missed: 0,
            arrived: HashMap::new(),
        }
    }

    /// Empties the list, for another timeline to fill.
    pub fn clear(&mut self) {
        self.shown.clear();
        self.list.reset(0);
    }

    /// Empties the list for a conversation with this many unread messages.
    pub fn start(&mut self, unread: u64) {
        self.clear();
        self.unread_marker = None;
        self.unread_pending = (unread > 0).then_some(unread);
        self.away_from_end = false;
        self.missed = 0;
    }

    /// The shown message with this id.
    pub fn find(&self, id: &str) -> Option<&Message> {
        self.shown.iter().find(|m| m.id == id)
    }

    /// Brings the list in line with `messages` by splicing only the range
    /// that changed, so the scroll position survives history loads.
    pub fn sync(&mut self, messages: Vec<Message>, now: Instant) {
        let (start, end_old, end_new) = changed_range(&self.shown, &messages);
        if start != end_old || start != end_new {
            self.list.splice(start..end_old, end_new - start);
        }
        // Messages added at the end of the open conversation arrive with a
        // little motion; a first load or older history just appears.
        self.arrived
            .retain(|_, at| now.saturating_duration_since(*at) < crate::motion::ARRIVE);
        if !self.shown.is_empty() && start == self.shown.len() && end_old == start {
            let added = &messages[start..end_new];
            self.arrived
                .extend(added.iter().map(|m| (m.id.clone(), now)));
            if self.away_from_end {
                self.missed += added.iter().filter(|m| !m.own).count();
            }
        }
        self.shown = messages;
        self.place_unread_marker();
    }

    /// Puts the "New messages" line above the first of the messages that
    /// were unread when the conversation opened, once they have loaded.
    fn place_unread_marker(&mut self) {
        if self.shown.is_empty() {
            return;
        }
        if let Some(unread) = self.unread_pending.take() {
            self.unread_marker = first_unread(&self.shown, unread).map(|m| m.id.clone());
        }
    }

    /// Scrolls to the newest message and follows new ones again.
    pub fn jump_to_end(&mut self) {
        self.list.scroll_to_end();
        self.list.set_follow_mode(FollowMode::Tail);
        self.away_from_end = false;
        self.missed = 0;
    }

    /// Measures again the rows of the messages that `changed`, whose height
    /// may be another now. Returns whether there were any.
    pub fn remeasure(&mut self, changed: impl Fn(&Message) -> bool) -> bool {
        let mut any = false;
        for (ix, _) in self.shown.iter().enumerate().filter(|(_, m)| changed(m)) {
            self.list.splice(ix..ix + 1, 1);
            any = true;
        }
        any
    }
}

/// The first of the newest `unread` messages. Something the user sent is
/// a sign that they saw what came before it.
fn first_unread(messages: &[Message], unread: u64) -> Option<&Message> {
    messages
        .iter()
        .rev()
        .take_while(|m| !m.own)
        .take(unread.try_into().unwrap_or(usize::MAX))
        .last()
}

/// The range that differs between two message lists: returns
/// `(start, old_end, new_end)` where `old[start..old_end]` was replaced by
/// `new[start..new_end]`.
fn changed_range(old: &[Message], new: &[Message]) -> (usize, usize, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, old.len() - suffix, new.len() - suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str) -> Message {
        Message::text(id, "s", id, 0)
    }

    #[test]
    fn unread_starts_after_the_users_own() {
        let mut own = m("own");
        own.own = true;
        let messages = [m("a"), own, m("b"), m("c")];
        let first = |unread| first_unread(&messages, unread).map(|m| m.id.as_str());
        assert_eq!(first(1), Some("c"));
        assert_eq!(first(2), Some("b"));
        assert_eq!(first(9), Some("b"));
        assert!(first_unread(&messages[..2], 1).is_none());
    }

    #[test]
    fn changed_range_finds_prepend_append_and_edit() {
        let old = vec![m("a"), m("b")];
        assert_eq!(changed_range(&old, &[m("x"), m("a"), m("b")]), (0, 0, 1));
        assert_eq!(changed_range(&old, &[m("a"), m("b"), m("c")]), (2, 2, 3));
        let mut edited = m("b");
        edited.body = "changed".into();
        assert_eq!(changed_range(&old, &[m("a"), edited]), (1, 2, 2));
        assert_eq!(changed_range(&old, &old), (2, 2, 2));
        assert_eq!(changed_range(&[], &[m("a")]), (0, 0, 1));
        assert_eq!(changed_range(&[m("a"), m("a")], &[m("a")]), (1, 2, 1));
    }
}
