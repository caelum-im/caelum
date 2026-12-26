// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What notifies the user: new messages from others, room invitations and
//! contact requests, filtered by each conversation's notification level,
//! which this device keeps per account. Those of rooms are in their
//! bookmarks too (see `notify_sync`), and contacts' in a private node (see
//! `contact_notify`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use caelum_core::{ConversationId, Message, MessageKind, Notification, NotifyLevel, RoomEvent};
use tokio_xmpp::jid::BareJid;

use crate::Session;

/// Messages older than this before the session started notify no one: they
/// arrived while the app was closed, and their chats show them as unread.
const CATCH_UP_GRACE_MS: i64 = 60_000;

/// An Android action can start a fresh session after the push worker exits.
/// Keep only routing metadata and the receipt ID, never the message body.
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq)]
struct Target {
    marker: Option<String>,
    group: bool,
    encrypted: bool,
}

#[derive(Default)]
pub(crate) struct Answers {
    targets: BTreeMap<String, Target>,
    pub(crate) roster_ready: bool,
    pending: Vec<(BareJid, Option<String>)>,
}

impl Session {
    fn answers_path(&self) -> Option<PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-notified.json"))
    }

    pub(crate) fn load_answers(&mut self) {
        if let Some(bytes) = self
            .answers_path()
            .and_then(|path| caelum_core::fs::read(path).ok())
            && let Ok(targets) = serde_json::from_slice(&bytes)
        {
            self.answers.targets = targets;
            for (address, target) in &self.answers.targets {
                if let Some(marker) = &target.marker
                    && let Ok(jid) = BareJid::new(address)
                {
                    self.unmarked.insert(jid, marker.clone());
                }
            }
        }
    }

    fn save_answers(&self) {
        if let Some(path) = self.answers_path() {
            let partial = path.with_extension("partial");
            if let Err(e) = serde_json::to_vec(&self.answers.targets)
                .map_err(std::io::Error::other)
                .and_then(|bytes| caelum_core::fs::write(&partial, bytes))
                .and_then(|()| caelum_core::fs::rename(partial, path))
            {
                log::warn!("saving notification targets: {e}");
            }
        }
    }

    pub(crate) fn forget_answer(&mut self, jid: &BareJid) {
        if self.answers.targets.remove(jid.as_str()).is_some() {
            self.save_answers();
        }
    }

    pub(crate) async fn answer_notification(
        &mut self,
        jid: BareJid,
        reply: Option<String>,
    ) -> Result<()> {
        if self.is_invitation(&jid) {
            anyhow::bail!("Join the room before replying.");
        }
        // Stream setup opens OMEMO and requests the roster. A displayed
        // marker must wait until we know who may see our presence.
        if !self.answers.roster_ready
            || (reply.is_some()
                && self
                    .rooms
                    .get(&jid)
                    .is_some_and(|r| !r.joined || !r.info_ready))
        {
            self.answers.pending.push((jid, reply));
            return Ok(());
        }
        if let Some(body) = reply {
            self.require_encryption_state()?;
            let target = self
                .answers
                .targets
                .get(jid.as_str())
                .ok_or_else(|| anyhow::anyhow!("This notification is no longer active."))?;
            anyhow::ensure!(
                target.group == self.rooms.contains_key(&jid),
                "The conversation has changed."
            );
            anyhow::ensure!(
                !target.encrypted || self.encryption_enabled(&jid),
                "Cannot reply until encryption is available."
            );
            self.send_text(jid.clone(), body, None, None, &[]).await?;
        }
        self.mark_read(jid).await
    }

    pub(crate) async fn flush_answers(&mut self) {
        for (jid, reply) in std::mem::take(&mut self.answers.pending) {
            if let Err(error) = self.answer_notification(jid, reply).await {
                self.ctx.events.error(format!("{error:#}"));
            }
        }
    }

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
            .and_then(|p| caelum_core::fs::read(p).ok())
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
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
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

    /// The level in effect for the messages of a thread: following it asks
    /// for all of them, and no longer following it for mentions only. A
    /// conversation that is off stays so.
    pub(crate) fn thread_level(
        &self,
        jid: &BareJid,
        group: bool,
        thread: Option<&str>,
    ) -> NotifyLevel {
        let level = self.effective_level(jid, group);
        let follows = thread.and_then(|thread| self.follows(jid, thread));
        match (level, follows) {
            (NotifyLevel::Off, _) | (_, None) => level,
            (_, Some(true)) => NotifyLevel::All,
            (_, Some(false)) => NotifyLevel::Mentions,
        }
    }

    pub(crate) async fn set_notify(
        &mut self,
        conversation: &ConversationId,
        level: NotifyLevel,
    ) -> Result<()> {
        let jid = BareJid::new(&conversation.0)?;
        self.keep_notify_level(&jid, level);
        if let Some(room) = self.rooms.get_mut(&jid) {
            room.notify_changed = true;
            let bookmarked = room.bookmarked;
            self.save_rooms();
            if bookmarked {
                self.publish_bookmark(&jid, true).await?;
            }
        } else if !self.is_invitation(&jid) {
            self.contact_notify_changed(&jid).await?;
        }
        Ok(())
    }

    /// Takes over the level another client set for a conversation.
    pub(crate) fn notify_synced(&mut self, jid: &BareJid, level: NotifyLevel) {
        if self.notify_level(jid) != level {
            self.keep_notify_level(jid, level);
        }
    }

    /// Keeps a conversation's level on this device and shows it.
    fn keep_notify_level(&mut self, jid: &BareJid, level: NotifyLevel) {
        if level == NotifyLevel::Default {
            self.notify_levels.remove(jid);
        } else {
            self.notify_levels.insert(jid.clone(), level);
        }
        self.save_notify_levels();
        if self.rooms.contains_key(jid) || self.muc.invitations.contains_key(jid) {
            self.update_room(jid);
        } else if let Some(entry) = self.roster.get_mut(jid) {
            entry.notify = level;
            let entry = entry.clone();
            self.ctx.events.send(RoomEvent::ConversationUpserted(entry));
        }
    }

    /// Notifies about a new message from someone else, if its
    /// conversation's level, or what the user chose for its `thread`, asks
    /// for it. `mention` says whether it mentions the user.
    pub(crate) async fn notify_message(
        &mut self,
        jid: &BareJid,
        group: bool,
        message: &Message,
        thread: Option<&str>,
        mention: bool,
    ) -> Result<()> {
        // A push woke the app for messages that waited on the server: in a
        // stream left to it (group chats too), or offline. (Rooms send no
        // history on joining.)
        let waited = self.push.woken;
        if message.own || (message.timestamp_ms < self.started_ms - CATCH_UP_GRACE_MS && !waited) {
            return Ok(());
        }
        let text = match message.kind {
            MessageKind::Undecryptable => "Encrypted message".to_owned(),
            // An action, under its sender's name.
            MessageKind::Emote => format!("* {}", message.open_text()),
            _ => message.preview(),
        };
        if !wanted(self.thread_level(jid, group, thread), mention)
            || thread.is_some_and(|thread| self.reads_thread(jid, thread))
        {
            return Ok(());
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
        let target = Target {
            marker: self.unmarked.get(jid).cloned(),
            group,
            encrypted: self.encryption_enabled(jid) || message.encrypted,
        };
        if self.answers.targets.get(jid.as_str()) != Some(&target) {
            self.answers.targets.insert(jid.to_string(), target);
            self.save_answers();
        }
        let avatar = message
            .sender_avatar
            .clone()
            .or_else(|| self.avatar_of(jid));
        self.send_notification(
            Notification::new(
                ConversationId(jid.to_string()),
                title,
                sender,
                &text,
                mention,
            )
            .with_avatar(avatar),
        )
        .await
    }

    /// Notifies about a new invitation to a room.
    pub(crate) async fn notify_invitation(
        &mut self,
        room: &BareJid,
        inviter: &BareJid,
    ) -> Result<()> {
        if self.notify_level(room) == NotifyLevel::Off {
            return Ok(());
        }
        self.forget_answer(room);
        let title = self.room_conversation(room).name;
        let avatar = self.avatar_of(inviter).or_else(|| self.avatar_of(room));
        let inviter = self
            .roster
            .get(inviter)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| inviter.to_string());
        self.send_notification(
            Notification::new(
                ConversationId(room.to_string()),
                title,
                None,
                &format!("{inviter} invited you to this group chat"),
                false,
            )
            .with_avatar(avatar)
            .open_only(),
        )
        .await
    }

    /// Notifies about someone asking to add the user as a contact.
    pub(crate) async fn notify_contact_request(&mut self, jid: &BareJid) -> Result<()> {
        if self.notify_level(jid) == NotifyLevel::Off {
            return Ok(());
        }
        let name = self
            .roster
            .get(jid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| jid.to_string());
        self.send_notification(
            Notification::new(
                ConversationId(jid.to_string()),
                name,
                None,
                "Wants to add you as a contact",
                false,
            )
            .with_avatar(self.avatar_of(jid))
            .open_only(),
        )
        .await
    }

    async fn send_notification(&mut self, notification: Notification) -> Result<()> {
        let picture = match notification.avatar.clone() {
            Some(hash) => Some(self.picture(hash).await?),
            None => None,
        };
        self.notifications.send(notification, picture);
        Ok(())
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
