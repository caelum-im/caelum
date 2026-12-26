// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Threads of replies to a message.

use anyhow::Result;
use caelum_core::ThreadCommand;
use tokio_xmpp::jid::BareJid;

use crate::Session;

impl Session {
    pub(super) async fn thread_command(&mut self, command: ThreadCommand) -> Result<()> {
        match command {
            ThreadCommand::ListThreads { conversation, more } => {
                self.list_threads(BareJid::new(&conversation.0)?, more)
                    .await?
            }
            ThreadCommand::CloseThreadList(conversation) => {
                self.close_thread_list(&BareJid::new(&conversation.0)?)
            }
            ThreadCommand::OpenThread { conversation, root } => {
                self.open_thread(BareJid::new(&conversation.0)?, root)
            }
            ThreadCommand::CloseThread(conversation) => {
                self.close_thread(&BareJid::new(&conversation.0)?)
            }
            ThreadCommand::LoadOlderInThread(conversation) => {
                self.load_older_in_thread(&BareJid::new(&conversation.0)?)
                    .await?
            }
            ThreadCommand::FollowThread {
                conversation,
                root,
                follow,
            } => self.follow_thread(BareJid::new(&conversation.0)?, root, follow),
        }
        Ok(())
    }
}
