// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The tags of system notifications, which name the conversation each is
//! about.

use crate::{AccountId, CallId, Conversation, ConversationId};

/// Keep two-part tags compatible with existing room notifications. A third
/// field carries the thread through Android process death as well as live taps.
pub fn notification_tag(
    account: &AccountId,
    conversation: &ConversationId,
    thread: Option<&str>,
) -> String {
    let mut tag = format!("{}\n{}", account.0, conversation.0);
    if let Some(root) = thread {
        tag.push('\n');
        tag.push_str(root);
    }
    tag
}

/// What of a conversation was read between two of its states, whose
/// notifications can go: `None` for its own timeline, the root of each
/// thread read. Reading one thread elsewhere can leave the rest unread.
pub fn read_between(old: &Conversation, new: &Conversation) -> Vec<Option<String>> {
    let main_unread = |c: &Conversation| c.unread > c.thread_unread.values().sum::<u64>();
    let mut read = Vec::new();
    if main_unread(old) && !main_unread(new) {
        read.push(None);
    }
    for root in old.thread_unread.keys() {
        if !new.thread_unread.contains_key(root) {
            read.push(Some(root.clone()));
        }
    }
    read
}

pub fn parse_notification_tag(tag: &str) -> Option<(AccountId, ConversationId, Option<String>)> {
    let mut fields = tag.splitn(3, '\n');
    let account = AccountId(fields.next()?.to_owned());
    let conversation = ConversationId(fields.next()?.to_owned());
    Some((account, conversation, fields.next().map(str::to_owned)))
}

/// What the notification about a call has in place of a thread.
const CALL: &str = "call/";

/// The part of a tag that says it is about a call.
pub fn call_thread(call: &CallId) -> String {
    format!("{CALL}{}", call.0)
}

/// The call that a tag with this for a thread is about.
pub fn called(thread: &str) -> Option<CallId> {
    thread.strip_prefix(CALL).map(|id| CallId(id.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_tags_name_their_conversation() {
        let account = AccountId("xmpp-1".into());
        let conversation = ConversationId("room@conference.example.org".into());
        let threaded = notification_tag(&account, &conversation, Some("$root:example.org"));
        assert_eq!(
            parse_notification_tag(&threaded),
            Some((
                account.clone(),
                conversation.clone(),
                Some("$root:example.org".into())
            ))
        );
        let tag = notification_tag(&account, &conversation, None);
        assert_eq!(
            parse_notification_tag(&tag),
            Some((account, conversation, None))
        );
        assert_eq!(parse_notification_tag("no separator"), None);
    }
}
