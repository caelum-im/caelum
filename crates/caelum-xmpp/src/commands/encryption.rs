// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! End-to-end encryption: turning it on, trust, verification and recovery.

use anyhow::Result;
use caelum_core::{EncryptionCommand, Protocol};
use tokio_xmpp::jid::BareJid;

use crate::Session;

impl Session {
    pub(super) async fn encryption_command(&mut self, command: EncryptionCommand) -> Result<()> {
        match command {
            EncryptionCommand::SetEncryption {
                conversation,
                enabled,
            } => {
                self.set_encryption(BareJid::new(&conversation.0)?, enabled)
                    .await?
            }
            EncryptionCommand::SetKeyTrust {
                conversation,
                owner,
                device,
                trust,
            } => self.set_key_trust(BareJid::new(&conversation.0)?, &owner, &device, trust)?,
            // Matrix verification and recovery; OMEMO trust is per device.
            command @ (EncryptionCommand::Recover(_)
            | EncryptionCommand::EnableRecovery { .. }
            | EncryptionCommand::ResetRecovery { .. }
            | EncryptionCommand::ExportKeys { .. }
            | EncryptionCommand::ImportKeys { .. }
            | EncryptionCommand::StartVerification
            | EncryptionCommand::VerifyWithEmojis
            | EncryptionCommand::GrantLogin(_)
            | EncryptionCommand::ScannedQr(_)
            | EncryptionCommand::AcceptVerification
            | EncryptionCommand::ConfirmVerification(_)
            | EncryptionCommand::CancelVerification
            | EncryptionCommand::VerifyUser(_)
            | EncryptionCommand::WithdrawVerification(_)
            | EncryptionCommand::AcceptIdentity(_)) => {
                caelum_core::unsupported(Protocol::Xmpp, &command)
            }
        }
        Ok(())
    }
}
