//! Sending messages, and acting on ones there are.

use anemo_core::{MessageCommand, Protocol};
use anyhow::Result;
use tokio_xmpp::jid::BareJid;

use crate::Session;

impl Session {
    pub(super) async fn message_command(&mut self, command: MessageCommand) -> Result<()> {
        match command {
            // Rooms see mentions by the nickname in the text.
            MessageCommand::SendText {
                conversation,
                body,
                reply_to,
                mentions: _,
                thread: _,
            } => {
                self.send_text(BareJid::new(&conversation.0)?, body, reply_to)
                    .await?;
            }
            MessageCommand::ToggleReaction {
                conversation,
                message_id,
                key,
            } => {
                self.toggle_reaction(BareJid::new(&conversation.0)?, message_id, key)
                    .await?
            }
            MessageCommand::SendFile {
                conversation, path, ..
            } => {
                self.send_file(BareJid::new(&conversation.0)?, path, None)
                    .await?
            }
            // XMPP has no voice messages of its own: Conversations and the
            // like send a recording as an audio file, and show it with a
            // player.
            MessageCommand::SendVoice {
                conversation,
                path,
                duration_ms,
                waveform,
                ..
            } => {
                self.send_file(
                    BareJid::new(&conversation.0)?,
                    path,
                    Some((duration_ms, waveform)),
                )
                .await?
            }
            MessageCommand::EditMessage {
                conversation,
                message_id,
                body,
            } => {
                self.edit_message(BareJid::new(&conversation.0)?, message_id, body)
                    .await?
            }
            MessageCommand::DeleteMessage {
                conversation,
                message_id,
            } => {
                self.delete_message(BareJid::new(&conversation.0)?, message_id)
                    .await?
            }
            MessageCommand::Forward {
                conversation,
                message_id,
                to,
            } => {
                self.forward(conversation, message_id, BareJid::new(&to.0)?)
                    .await?
            }
            // Matrix polls and spaces.
            command @ (MessageCommand::VotePoll { .. } | MessageCommand::EndPoll { .. }) => {
                anemo_core::unsupported(Protocol::Xmpp, &command)
            }
            command @ MessageCommand::SendSticker { .. } => {
                anemo_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }
}
