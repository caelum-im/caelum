// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Opening, reading and filing conversations.

use anyhow::{Context as _, Result};
use caelum_core::{ConversationCommand, ConversationId, TimelineEvent};

use crate::error::SdkResult as _;
use crate::{Session, mark_notified_read, mention, notify, request_history, search};

impl Session {
    pub(super) async fn conversation_command(
        &mut self,
        command: ConversationCommand,
    ) -> Result<()> {
        match command {
            // An invited room has no timeline until the user joins.
            ConversationCommand::OpenConversation(id) if self.is_invite(&id) => {
                self.ctx.events.send(TimelineEvent::TimelineReset {
                    conversation: id.clone(),
                    messages: Vec::new(),
                });
                self.ctx
                    .events
                    .send(TimelineEvent::HistoryExhausted(id.clone()));
                self.open_invites.insert(id);
            }
            ConversationCommand::LoadOlder(id) | ConversationCommand::MarkRead(id)
                if self.is_invite(&id) => {}
            ConversationCommand::SetTyping { conversation, .. }
                if self.is_invite(&conversation) => {}
            ConversationCommand::OpenConversation(id) => self.open(id).await?,
            ConversationCommand::CloseConversation(id) => {
                self.stop_searching();
                self.open_invites.remove(&id);
                self.thread_list = None;
                self.close_thread(&id);
                if let Some(open) = self.timelines.remove(&id) {
                    open.abort();
                    self.update_subscriptions().await;
                }
            }
            ConversationCommand::AnswerInvite {
                conversation,
                accept,
            } => self.answer_invite(conversation, accept).await?,
            ConversationCommand::LeaveConversation(id) => self.leave_conversation(id).await?,
            ConversationCommand::Search {
                conversation,
                query,
            } => self.on_search(conversation, query).await?,
            ConversationCommand::SearchFurther {
                conversation,
                query,
                known,
            } => self.search_further(conversation, query, known)?,
            ConversationCommand::StopSearch(_) => self.stop_searching(),
            ConversationCommand::SetTyping {
                conversation,
                typing,
            } => {
                let room = self.room(&conversation)?;
                caelum_core::rt::spawn(async move {
                    if let Err(e) = room.typing_notice(typing).await {
                        log::debug!("typing notice: {e}");
                    }
                });
            }
            ConversationCommand::LoadOlder(id) => self.on_load_older(id).await?,
            ConversationCommand::MarkRead(id) => self.mark_read(id).await?,
            ConversationCommand::MarkNotificationRead {
                conversation,
                thread,
            } => {
                if self.is_invite(&conversation) {
                    return Ok(());
                }
                let timeline = self
                    .notified_timeline(&conversation, thread.as_deref())
                    .await?;
                let receipt = self.receipt_type();
                caelum_core::rt::spawn(async move {
                    if let Err(e) = mark_notified_read(&timeline, receipt).await {
                        log::warn!("mark as read from a notification: {e:#}");
                    }
                });
            }
            ConversationCommand::ReplyToNotification {
                conversation,
                thread,
                body,
            } => {
                self.reply_to_notification(conversation, thread, body)
                    .await?
            }
            ConversationCommand::SetNotify {
                conversation,
                level,
            } => {
                let room = self.room(&conversation)?;
                notify::set_level(&self.notify_settings, room.room_id(), level).await?;
            }
            ConversationCommand::SetMarkedUnread {
                conversation,
                unread,
            } => {
                self.room(&conversation)?
                    .set_unread_flag(unread)
                    .await
                    .into_anyhow()
                    .context("marking the room")?;
            }
            ConversationCommand::SetTag {
                conversation,
                tag,
                on,
            } => self.set_tag(&conversation, tag, on).await?,
        }
        Ok(())
    }

    async fn leave_conversation(&mut self, id: ConversationId) -> Result<()> {
        let room = self.room(&id)?;
        // A rejected leave must keep the current subscriptions alive.
        room.leave()
            .await
            .into_anyhow()
            .context("leaving the room")?;
        self.open_invites.remove(&id);
        self.thread_list = None;
        self.close_thread(&id);
        if let Some(open) = self.timelines.remove(&id) {
            open.abort();
            self.update_subscriptions().await;
        }
        Ok(())
    }

    async fn on_search(&mut self, conversation: ConversationId, query: String) -> Result<()> {
        self.stop_searching();
        let room = self.room(&conversation)?;
        let own = self.client.user_id().context("no user id")?.to_owned();
        let events = self.ctx.events.clone();
        let retention = self.retention.borrow().clone();
        let note = self.history.borrow().note(room.room_id());
        let note = note.unwrap_or_else(|| self.index_reach.borrow().note().to_owned());
        caelum_core::rt::spawn(async move {
            let (messages, error) = match search::search(&room, &query, &own).await {
                Ok(mut messages) => {
                    retention.keep_current(&mut messages);
                    (messages, None)
                }
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            events.send(TimelineEvent::SearchResults {
                conversation,
                query,
                messages,
                note: Some(note),
                error,
            });
        });
        Ok(())
    }

    /// Goes on with a search through history this device may not hold.
    fn search_further(
        &mut self,
        conversation: ConversationId,
        query: String,
        known: Vec<String>,
    ) -> Result<()> {
        self.stop_searching();
        let room = self.room(&conversation)?;
        let own = self.client.user_id().context("no user id")?.to_owned();
        let events = self.ctx.events.clone();
        let retention = self.retention.clone();
        self.searching_further = Some(caelum_core::rt::spawn(async move {
            let mut last = search::Progress::default();
            let send = |progress: search::Progress, done, error| {
                let mut messages = progress.messages;
                retention.borrow().keep_current(&mut messages);
                events.send(TimelineEvent::SearchedFurther {
                    conversation: conversation.clone(),
                    query: query.clone(),
                    messages,
                    back_to_ms: progress.back_to_ms,
                    whole: progress.whole,
                    done,
                    error,
                });
            };
            let known = known.into_iter().collect();
            let searched = search::further(&room, &query, known, &own, |progress| {
                last = search::Progress {
                    messages: Vec::new(),
                    ..progress
                };
                send(progress, false, None);
            })
            .await;
            send(last, true, searched.err().map(|e| format!("{e:#}")));
        }));
        Ok(())
    }

    pub(crate) fn stop_searching(&mut self) {
        if let Some(searching) = self.searching_further.take() {
            searching.abort();
        }
    }

    async fn on_load_older(&mut self, id: ConversationId) -> Result<()> {
        if let Err(error) = self.open(id.clone()).await {
            self.ctx.events.send(TimelineEvent::HistoryPageFinished {
                conversation: id,
                thread: None,
                error: Some(format!("Opening history failed: {error:#}")),
            });
        } else if let Some(open) = self.timelines.get_mut(&id) {
            request_history(
                &mut open.history,
                open.timeline.clone(),
                self.ctx.events.clone(),
                id,
                None,
            );
        }
        Ok(())
    }

    async fn mark_read(&mut self, id: ConversationId) -> Result<()> {
        // A thread replaces the main timeline in the UI.
        let timeline = match self.threads.get(&id) {
            Some(open) => open.timeline.clone(),
            None => self.timeline(&id).await?,
        };
        let receipt = self.receipt_type();
        let room = self.room(&id).ok();
        caelum_core::rt::spawn(async move {
            if let Err(e) = timeline.mark_as_read(receipt).await {
                log::warn!("mark as read: {e}");
            }
            // With nothing new to send a receipt for, the mark the
            // user put on the room still goes.
            if let Some(room) = room.filter(|r| r.is_marked_unread())
                && let Err(e) = room.set_unread_flag(false).await
            {
                log::warn!("clearing the unread mark: {e}");
            }
        });
        Ok(())
    }

    async fn reply_to_notification(
        &mut self,
        conversation: ConversationId,
        thread: Option<String>,
        body: String,
    ) -> Result<()> {
        if self.is_invite(&conversation) {
            return Ok(());
        }
        let timeline = self
            .notified_timeline(&conversation, thread.as_deref())
            .await?;
        let events = self.ctx.events.clone();
        let receipt = self.receipt_type();
        caelum_core::rt::spawn(async move {
            // Read first, so the receipt goes on what was answered
            // rather than waiting for the reply's echo.
            if let Err(e) = mark_notified_read(&timeline, receipt).await {
                log::warn!("mark as read from a notification: {e:#}");
            }
            let content = mention::text_message(body, &[]).with_relation(None);
            if let Err(e) = timeline.send(content.into()).await {
                events.error(format!("Could not send your reply: {e}"));
            }
        });
        Ok(())
    }
}
