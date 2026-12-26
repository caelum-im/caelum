// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Opening, reading and filing conversations.

use anyhow::Result;
use caelum_core::ConversationTag;
use caelum_core::{ConversationCommand, ConversationId, Protocol, TimelineEvent};
use tokio_xmpp::jid::BareJid;

use crate::Session;

impl Session {
    pub(super) async fn conversation_command(
        &mut self,
        command: ConversationCommand,
    ) -> Result<()> {
        match command {
            // An invitation has nothing to show until it is accepted.
            ConversationCommand::OpenConversation(id)
                if self.is_invitation(&BareJid::new(&id.0)?) =>
            {
                self.ctx.events.send(TimelineEvent::TimelineReset {
                    conversation: id.clone(),
                    messages: Vec::new(),
                });
                self.ctx.events.send(TimelineEvent::HistoryExhausted(id));
            }
            ConversationCommand::LoadOlder(id)
            | ConversationCommand::MarkRead(id)
            | ConversationCommand::MarkNotificationRead {
                conversation: id, ..
            } if self.is_invitation(&BareJid::new(&id.0)?) => {}
            ConversationCommand::OpenConversation(id) => self.open_conversation(id).await?,
            ConversationCommand::CloseConversation(id) => {
                if let Ok(jid) = BareJid::new(&id.0) {
                    self.open.remove(&jid);
                    self.close_thread(&jid);
                    self.close_thread_list(&jid);
                    self.threads_read(&jid);
                }
            }
            ConversationCommand::LoadOlder(id) => {
                let jid = BareJid::new(&id.0)?;
                let reachable = self.reachable(&jid);
                let history = self.history.entry(jid.clone()).or_default();
                if history.complete || !reachable {
                    self.show_older_kept(&jid);
                } else if !history.in_flight {
                    self.query_archive(jid).await?;
                }
            }
            ConversationCommand::SetTyping {
                conversation,
                typing,
            } => {
                self.set_own_typing(BareJid::new(&conversation.0)?, typing)
                    .await?
            }
            ConversationCommand::MarkRead(id) => {
                let jid = BareJid::new(&id.0)?;
                if !self.answers.roster_ready && self.unmarked.contains_key(&jid) {
                    self.answer_notification(jid, None).await?;
                } else {
                    self.mark_read(jid).await?;
                }
            }
            ConversationCommand::MarkNotificationRead { conversation, .. } => {
                self.answer_notification(BareJid::new(&conversation.0)?, None)
                    .await?;
            }
            // Notifications are of conversations, whichever thread a
            // message is in: the reply goes to the conversation.
            ConversationCommand::ReplyToNotification {
                conversation,
                thread: _,
                body,
            } => {
                let jid = BareJid::new(&conversation.0)?;
                self.answer_notification(jid, Some(body)).await?;
            }
            ConversationCommand::LeaveConversation(id) => {
                let room = BareJid::new(&id.0)?;
                if self.is_invitation(&room) {
                    return self.answer_invitation(room, false).await;
                }
                self.require_room(&room)?;
                self.leave_room(room.clone()).await?;
                self.forget_messages(&room);
            }
            ConversationCommand::SetNotify {
                conversation,
                level,
            } => self.set_notify(&conversation, level).await?,
            ConversationCommand::AnswerInvite {
                conversation,
                accept,
            } => {
                self.answer_invitation(BareJid::new(&conversation.0)?, accept)
                    .await?
            }
            ConversationCommand::Search {
                conversation,
                query,
            } => self.search(BareJid::new(&conversation.0)?, query).await?,
            ConversationCommand::SetTag {
                conversation,
                tag: ConversationTag::User(group),
                on,
            } => {
                self.set_group(&BareJid::new(&conversation.0)?, group, on)
                    .await?
            }
            command @ (ConversationCommand::SetMarkedUnread { .. }
            | ConversationCommand::SearchFurther { .. }
            | ConversationCommand::StopSearch(_)
            | ConversationCommand::SetTag { .. }) => {
                caelum_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }

    async fn open_conversation(&mut self, id: ConversationId) -> Result<()> {
        let jid = BareJid::new(&id.0)?;
        self.open.insert(jid.clone());
        if let Some(room) = self.rooms.get_mut(&jid) {
            room.unread = 0;
            room.mentions = 0;
        }
        if let Some(c) = self.roster.get_mut(&jid) {
            c.unread = 0;
        }
        self.show_kept(&jid);
        self.ask_archive(&jid).await?;
        self.conversation_opened(&jid).await?;
        self.send_details(&jid);
        Ok(())
    }
}
