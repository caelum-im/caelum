//! Threads of replies to a message.

use anemo_core::{Protocol, ThreadCommand};
use anyhow::Result;

use crate::Session;

impl Session {
    pub(super) async fn thread_command(&mut self, command: ThreadCommand) -> Result<()> {
        match command {
            // No threads here (see `Features`).
            command @ (ThreadCommand::CloseThreadList(_)
            | ThreadCommand::ListThreads { .. }
            | ThreadCommand::OpenThread { .. }
            | ThreadCommand::CloseThread(_)
            | ThreadCommand::FollowThread { .. }
            | ThreadCommand::LoadOlderInThread(_)) => {
                anemo_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }
}
