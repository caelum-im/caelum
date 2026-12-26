// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Threads of replies to a message.

use anyhow::Result;
use caelum_core::{ThreadCommand, TimelineEvent};

use crate::{Session, request_history, threads};

impl Session {
    pub(super) async fn thread_command(&mut self, command: ThreadCommand) -> Result<()> {
        match command {
            ThreadCommand::LoadOlderInThread(id) => {
                if let Some(open) = self.threads.get_mut(&id) {
                    request_history(
                        &mut open.history,
                        open.timeline.clone(),
                        self.ctx.events.clone(),
                        id,
                        Some(open.root.clone()),
                    );
                }
            }
            ThreadCommand::CloseThreadList(id) => {
                if self
                    .thread_list
                    .as_ref()
                    .is_some_and(|list| list.conversation == id)
                {
                    self.thread_list = None;
                }
            }
            ThreadCommand::ListThreads { conversation, more } => {
                if let Some(list) = &self.thread_list
                    && more
                    && list.conversation == conversation
                {
                    list.more();
                } else {
                    self.thread_list = Some(threads::List::start(
                        self.room(&conversation)?,
                        self.ctx.events.clone(),
                    ));
                }
            }
            ThreadCommand::OpenThread { conversation, root } => {
                self.thread_list = None;
                if let Err(error) = self.open_thread(conversation.clone(), root.clone()).await {
                    self.ctx.events.send(TimelineEvent::HistoryPageFinished {
                        conversation,
                        thread: Some(root),
                        error: Some(format!("Opening thread failed: {error:#}")),
                    });
                }
            }
            ThreadCommand::CloseThread(id) => self.close_thread(&id),
            ThreadCommand::FollowThread {
                conversation,
                root,
                follow,
            } => {
                let room = self.room(&conversation)?;
                threads::set_followed(&room, &root, follow).await?;
                self.ctx.events.send(TimelineEvent::ThreadFollowed {
                    conversation,
                    root,
                    followed: follow,
                });
            }
        }
        Ok(())
    }
}
