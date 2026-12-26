// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Sending messages, and acting on ones there are.

use anyhow::Result;
use caelum_core::{MessageCommand, Protocol};
use tokio_xmpp::jid::BareJid;

use crate::{Outgoing, Session};

impl Session {
    pub(super) async fn message_command(&mut self, command: MessageCommand) -> Result<()> {
        match command {
            MessageCommand::SendText {
                conversation,
                body,
                reply_to,
                mentions,
                thread,
            } => {
                let to = BareJid::new(&conversation.0)?;
                self.send_text(to, body, reply_to, thread, &mentions)
                    .await?;
            }
            // Its `geo:` address as text, as Conversations and others send
            // and show one.
            MessageCommand::SendLocation {
                conversation,
                location,
                thread,
                ..
            } => {
                let to = BareJid::new(&conversation.0)?;
                self.send_text(to, location.uri(), None, thread, &[])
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
                conversation,
                path,
                caption,
                reply_to,
                mentions,
                thread,
            } => {
                let file = Outgoing {
                    path,
                    caption,
                    reply_to,
                    thread,
                    mentions,
                    voice: None,
                };
                self.send_file(BareJid::new(&conversation.0)?, file).await?
            }
            // XMPP has no voice messages of its own: Conversations and the
            // like send a recording as an audio file, and show it with a
            // player.
            MessageCommand::SendVoice {
                conversation,
                path,
                duration_ms,
                waveform,
                thread,
            } => {
                let file = Outgoing {
                    thread,
                    voice: Some((duration_ms, waveform)),
                    ..Outgoing::new(path, String::new())
                };
                self.send_file(BareJid::new(&conversation.0)?, file).await?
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
            // Matrix polls.
            command @ (MessageCommand::StartLiveLocation { .. }
            | MessageCommand::StopLiveLocation(_)
            | MessageCommand::CreatePoll { .. }
            | MessageCommand::EditPoll { .. }
            | MessageCommand::VotePoll { .. }
            | MessageCommand::EndPoll { .. }) => caelum_core::unsupported(Protocol::Xmpp, &command),
            MessageCommand::SendSticker {
                conversation,
                pack,
                shortcode,
                thread,
            } => {
                self.send_sticker(BareJid::new(&conversation.0)?, &pack, &shortcode, thread)
                    .await?
            }
        }
        Ok(())
    }
}
