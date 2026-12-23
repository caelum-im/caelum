//! Threads of replies to a message.

use anemo_core::{Protocol, ThreadCommand};
use anyhow::Result;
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
            // A thread's replies notify as the conversation's messages do.
            command @ ThreadCommand::FollowThread { .. } => {
                anemo_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }
}
