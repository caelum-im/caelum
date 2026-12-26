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

use anyhow::{Context as _, Result};
use caelum_core::BackendCommand;

use crate::{Session, push};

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
            BackendCommand::Call(command) => self.calls.command(command),
            BackendCommand::SetPush(endpoint) => {
                let dir = self.ctx.storage.account_dir(&self.ctx.account)?;
                push::set_pusher(&self.client, &dir, endpoint).await?;
            }
            BackendCommand::Pushed(content) => {
                // This session is to notify, so also what no push told.
                if let Some((rooms, since)) = self.missed.woken() {
                    for room in rooms {
                        self.notify_missed(&room, since);
                    }
                }
                let Some((room, event)) = push::pushed_event(&content) else {
                    return Ok(());
                };
                let own = self.client.user_id().context("no user id")?.to_owned();
                // Fetching may wait for the sync; commands go on meanwhile.
                caelum_core::rt::spawn(push::notify_pushed(
                    self.client.clone(),
                    room,
                    event,
                    own,
                    self.notified.clone(),
                    self.notifier.clone(),
                ));
            }
            // Sliding sync has nothing to hold back: the app syncs only
            // while it runs, and push wakes it otherwise. The session's loop
            // holds back what it polls itself.
            BackendCommand::SetInForeground(_) => {}
            // The sign-in they were for is over.
            BackendCommand::SignInDigits(_) => {}
            BackendCommand::Logout | BackendCommand::Shutdown => unreachable!(),
        }
        Ok(())
    }
}
