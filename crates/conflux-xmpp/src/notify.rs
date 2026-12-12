//! What notifies the user: new messages from others, room invitations and
//! contact requests, filtered by each conversation's notification level,
//! which this device keeps per account.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use conflux_core::{
    BackendEvent, ConversationId, Message, MessageKind, Notification, NotifyLevel, mentions,
};
use tokio_xmpp::jid::BareJid;

use crate::Session;

/// Messages older than this before the session started notify no one: they
/// arrived while the app was closed, and their chats show them as unread.
const CATCH_UP_GRACE_MS: i64 = 60_000;

impl Session {
    fn notify_path(&self) -> Option<PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-notifications.json"))
    }

    pub(crate) fn load_notify_levels(&mut self) {
        let saved: BTreeMap<String, NotifyLevel> = self
            .notify_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        self.notify_levels = saved
            .into_iter()
            .filter_map(|(jid, level)| Some((BareJid::new(&jid).ok()?, level)))
            .collect();
    }

    fn save_notify_levels(&self) {
        let saved: BTreeMap<String, NotifyLevel> = self
            .notify_levels
            .iter()
            .map(|(jid, level)| (jid.to_string(), *level))
            .collect();
        if let Some(path) = self.notify_path()
            && let Err(e) = serde_json::to_vec(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|b| std::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving notification settings: {e:#}");
        }
    }

    /// The level the user chose for a conversation.
    pub(crate) fn notify_level(&self, jid: &BareJid) -> NotifyLevel {
        self.notify_levels.get(jid).copied().unwrap_or_default()
    }

    /// The level in effect: the chosen one, or the default for its kind.
    fn effective_level(&self, jid: &BareJid, group: bool) -> NotifyLevel {
        match self.notify_level(jid) {
            NotifyLevel::Default => default_level(group, self.rooms.get(jid).map(|r| r.private)),
            chosen => chosen,
        }
    }

    pub(crate) fn set_notify(
        &mut self,
        conversation: &ConversationId,
        level: NotifyLevel,
    ) -> Result<()> {
        let jid = BareJid::new(&conversation.0)?;
        if level == NotifyLevel::Default {
            self.notify_levels.remove(&jid);
        } else {
            self.notify_levels.insert(jid.clone(), level);
        }
        self.save_notify_levels();
        if self.rooms.contains_key(&jid) || self.muc.invitations.contains_key(&jid) {
            self.update_room(&jid);
        } else if let Some(entry) = self.roster.get_mut(&jid) {
            entry.notify = level;
            let entry = entry.clone();
            self.ctx
                .events
                .send(BackendEvent::ConversationUpserted(entry));
        }
        Ok(())
    }

    /// Notifies about a new message from someone else, if its
    /// conversation's level asks for it.
    pub(crate) fn notify_message(&self, jid: &BareJid, group: bool, message: &Message) {
        // A push woke the app for messages that waited on the server: in a
        // stream left to it (group chats too), or offline. (Rooms send no
        // history on joining.)
        let waited = self.push.woken;
        if message.own || (message.timestamp_ms < self.started_ms - CATCH_UP_GRACE_MS && !waited) {
            return;
        }
        let text = match message.kind {
            MessageKind::Undecryptable => "Encrypted message".to_owned(),
            _ => message.preview(),
        };
        let mention = group
            && self
                .rooms
                .get(jid)
                .is_some_and(|room| mentions(&message.body, &room.nick));
        if !wanted(self.effective_level(jid, group), mention) {
            return;
        }
        let (title, sender) = if group {
            (
                self.room_conversation(jid).name,
                Some(message.sender_name.clone()),
            )
        } else {
            let name = self
                .roster
                .get(jid)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| jid.to_string());
            (name, None)
        };
        self.send_notification(Notification::new(
            ConversationId(jid.to_string()),
            title,
            sender,
            &text,
            mention,
        ));
    }

    /// Notifies about a new invitation to a room.
    pub(crate) fn notify_invitation(&self, room: &BareJid, inviter: &BareJid) {
        if self.notify_level(room) == NotifyLevel::Off {
            return;
        }
        let title = self.room_conversation(room).name;
        let inviter = self
            .roster
            .get(inviter)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| inviter.to_string());
        self.send_notification(Notification::new(
            ConversationId(room.to_string()),
            title,
            None,
            &format!("{inviter} invited you to this group chat"),
            false,
        ));
    }

    /// Notifies about someone asking to add the user as a contact.
    pub(crate) fn notify_contact_request(&self, jid: &BareJid) {
        if self.notify_level(jid) == NotifyLevel::Off {
            return;
        }
        let name = self
            .roster
            .get(jid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| jid.to_string());
        self.send_notification(Notification::new(
            ConversationId(jid.to_string()),
            name,
            None,
            "Wants to add you as a contact",
            false,
        ));
    }

    fn send_notification(&self, notification: Notification) {
        self.ctx.events.send(BackendEvent::Notify(notification));
    }
}

/// The level of a conversation left at its default: every message in
/// one-to-one chats and private group chats, where everyone is known, and
/// mentions in public ones, as Conversations does. `private` is `None` for
/// a room not joined.
fn default_level(group: bool, private: Option<bool>) -> NotifyLevel {
    if !group || private == Some(true) {
        NotifyLevel::All
    } else {
        NotifyLevel::Mentions
    }
}

/// Whether a message notifies at `level`.
fn wanted(level: NotifyLevel, mention: bool) -> bool {
    match level {
        NotifyLevel::All | NotifyLevel::Default => true,
        NotifyLevel::Mentions => mention,
        NotifyLevel::Off => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_rooms_notify_mentions_by_default() {
        assert_eq!(default_level(false, None), NotifyLevel::All);
        assert_eq!(default_level(true, Some(true)), NotifyLevel::All);
        assert_eq!(default_level(true, Some(false)), NotifyLevel::Mentions);
        assert_eq!(default_level(true, None), NotifyLevel::Mentions);
    }

    #[test]
    fn levels_filter_messages() {
        assert!(wanted(NotifyLevel::All, false));
        assert!(wanted(NotifyLevel::Mentions, true));
        assert!(!wanted(NotifyLevel::Mentions, false));
        assert!(!wanted(NotifyLevel::Off, true));
    }
}
