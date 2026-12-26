// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the UI asks of the account, by the groups of [`BackendCommand`].

mod account;
mod conversation;
mod encryption;
mod media;
mod message;
mod room;
mod thread;

use anyhow::Result;
use caelum_core::{BackendCommand, Protocol};

use crate::Session;

impl Session {
    /// Each group's future is boxed, so that this one stays small enough for a
    /// worker thread's stack.
    pub(super) async fn handle(&mut self, command: BackendCommand) -> Result<()> {
        match command {
            BackendCommand::Conversation(command) => {
                Box::pin(self.conversation_command(command)).await?
            }
            BackendCommand::Message(command) => Box::pin(self.message_command(command)).await?,
            BackendCommand::Thread(command) => Box::pin(self.thread_command(command)).await?,
            BackendCommand::Media(command) => Box::pin(self.media_command(command)).await?,
            BackendCommand::Room(command) => Box::pin(self.room_command(command)).await?,
            BackendCommand::Encryption(command) => {
                Box::pin(self.encryption_command(command)).await?
            }
            BackendCommand::Account(command) => Box::pin(self.account_command(command)).await?,
            BackendCommand::Call(command) => Box::pin(self.call_command(command)).await?,
            BackendCommand::SetPush(endpoint) => self.set_push(endpoint).await,
            BackendCommand::SetInForeground(foreground) => {
                self.in_background = !foreground;
                // The tokio-xmpp stream tells the server again on every new
                // stream, where the server supports it.
                self.client.set_inactive(!foreground);
            }
            BackendCommand::Pushed(_) => {
                self.push.woken = true;
                // Run for a push: what is not urgent may wait.
                self.client.set_inactive(true);
            }
            command @ BackendCommand::SignInDigits(_) => {
                caelum_core::unsupported(Protocol::Xmpp, &command)
            }
            BackendCommand::Logout | BackendCommand::Shutdown => unreachable!(),
        }
        Ok(())
    }
}
