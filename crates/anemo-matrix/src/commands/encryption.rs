//! End-to-end encryption: turning it on, trust, verification and recovery.

use anemo_core::{EncryptionCommand, EncryptionEvent, Protocol};
use anyhow::{Result, anyhow, bail};
use matrix_sdk::encryption::verification::{
    QrVerificationData, ScanError, VerificationRequestState,
};
use matrix_sdk::ruma::UserId;

use crate::error::SdkResult as _;
use crate::{Session, crypto, qr_login, recovery_error};

impl Session {
    pub(super) async fn encryption_command(&mut self, command: EncryptionCommand) -> Result<()> {
        match command {
            EncryptionCommand::Recover(key) => {
                let client = self.client.clone();
                let events = self.ctx.events.clone();
                anemo_core::rt::spawn(async move {
                    match client.encryption().recovery().recover(key.trim()).await {
                        Ok(()) => events.send(EncryptionEvent::RecoveryUnlocked),
                        Err(e) => {
                            log::warn!("recovery failed: {e:#}");
                            events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
                        }
                    };
                });
            }
            EncryptionCommand::EnableRecovery => {
                let client = self.client.clone();
                let events = self.ctx.events.clone();
                anemo_core::rt::spawn(async move {
                    match client.encryption().recovery().enable().await {
                        Ok(key) => events.send(EncryptionEvent::RecoveryKey(key)),
                        Err(e) => {
                            log::warn!("enabling recovery failed: {e:#}");
                            events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
                        }
                    };
                });
            }
            EncryptionCommand::ExportKeys { path, passphrase } => {
                self.export_keys(path, passphrase)
            }
            EncryptionCommand::ImportKeys { path, passphrase } => {
                self.import_keys(path, passphrase)
            }
            EncryptionCommand::StartVerification => self.start_verification().await?,
            EncryptionCommand::VerifyUser(user) => self.verify_user(user).await?,
            EncryptionCommand::WithdrawVerification(user) => {
                let user = <&UserId>::try_from(user.as_str())
                    .map_err(|_| anyhow!("not a user ID: {user}"))?;
                if let Some(identity) = self.client.encryption().get_user_identity(user).await? {
                    identity.withdraw_verification().await?;
                }
            }
            EncryptionCommand::AcceptIdentity(user) => {
                let user = <&UserId>::try_from(user.as_str())
                    .map_err(|_| anyhow!("not a user ID: {user}"))?;
                // The room's identity stream then reports them pinned.
                if let Some(identity) = self.client.encryption().get_user_identity(user).await? {
                    identity.pin().await?;
                }
            }
            EncryptionCommand::VerifyWithEmojis => {
                if let Some(flow) = &self.verification {
                    crypto::start_sas(&flow.request).await;
                }
            }
            EncryptionCommand::ResetRecovery { password } => self.reset_recovery(password).await,
            EncryptionCommand::AcceptVerification => {
                if let Some(flow) = &self.verification {
                    flow.request
                        .accept_with_methods(crypto::methods(self.ctx.can_scan_qr))
                        .await
                        .into_anyhow()?;
                }
            }
            EncryptionCommand::GrantLogin(action) => match action {
                anemo_core::GrantAction::Start => {
                    self.grant = Some(qr_login::Grant::start(
                        self.client.clone(),
                        self.ctx.events.clone(),
                    ));
                }
                anemo_core::GrantAction::Cancel => self.grant = None,
                action => {
                    if let Some(grant) = &self.grant {
                        grant.respond(action);
                    }
                }
            },
            EncryptionCommand::ScannedQr(bytes) => self.scanned_qr(bytes).await?,
            EncryptionCommand::ConfirmVerification(matches) => {
                self.confirm_verification(matches).await?
            }
            EncryptionCommand::CancelVerification => {
                self.cancel_verification("Verification cancelled.").await;
            }
            // Device trust goes through verification instead.
            command @ EncryptionCommand::SetKeyTrust { .. } => {
                anemo_core::unsupported(Protocol::Matrix, &command)
            }
            // Encryption in a Matrix room cannot be turned off.
            EncryptionCommand::SetEncryption {
                conversation,
                enabled,
            } => {
                if enabled {
                    self.enable_encryption(&conversation).await?;
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    fn export_keys(&self, path: std::path::PathBuf, passphrase: String) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let encryption = client.encryption();
            let result = encryption
                .export_room_keys(path.clone(), &passphrase, |_| true)
                .await;
            events.send(EncryptionEvent::KeysExported(match result {
                Ok(()) => Ok(path),
                Err(e) => Err(format!("The keys could not be saved: {e}")),
            }));
        });
    }

    #[cfg(not(target_family = "wasm"))]
    fn import_keys(&self, path: std::path::PathBuf, passphrase: String) {
        use matrix_sdk::encryption::RoomKeyImportError::Export;
        use matrix_sdk_crypto::KeyExportError as E;

        let client = self.client.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let encryption = client.encryption();
            let result = encryption.import_room_keys(path, &passphrase).await;
            events.send(EncryptionEvent::KeysImported(match result {
                Ok(keys) => Ok(keys.imported_count),
                Err(Export(E::InvalidMac)) => {
                    Err("That is not the file's passphrase, or the file is damaged.".to_owned())
                }
                Err(Export(E::InvalidHeaders | E::Decode(_) | E::UnsupportedVersion)) => {
                    Err("That file has no message keys Anemo can read.".to_owned())
                }
                Err(e) => Err(format!("The keys could not be read: {e}")),
            }));
        });
    }

    /// The SDK reads and writes key files only outside the browser.
    #[cfg(target_family = "wasm")]
    fn export_keys(&self, _: std::path::PathBuf, _: String) {}
    #[cfg(target_family = "wasm")]
    fn import_keys(&self, _: std::path::PathBuf, _: String) {}

    async fn start_verification(&mut self) -> Result<()> {
        let encryption = self.client.encryption();
        let own = self
            .client
            .user_id()
            .ok_or_else(|| anyhow!("not signed in"))?;
        let identity = encryption.get_user_identity(own).await?.ok_or_else(|| {
            anyhow!("this account has no cross-signing identity yet; set up recovery first")
        })?;
        let request = identity
            .request_verification_with_methods(crypto::methods(self.ctx.can_scan_qr))
            .await
            .into_anyhow()?;
        self.follow(request).await;
        Ok(())
    }

    async fn verify_user(&mut self, user: String) -> Result<()> {
        let user =
            <&UserId>::try_from(user.as_str()).map_err(|_| anyhow!("not a user ID: {user}"))?;
        let identity = self
            .client
            .encryption()
            .request_user_identity(user)
            .await
            .into_anyhow()?
            .ok_or_else(|| anyhow!("{user} has not set up encryption keys to verify"))?;
        // Sent into the direct chat with them, which the SDK creates
        // if there is none.
        let request = identity
            .request_verification_with_methods(crypto::methods(self.ctx.can_scan_qr))
            .await
            .into_anyhow()?;
        self.follow(request).await;
        Ok(())
    }

    async fn scanned_qr(&mut self, bytes: Vec<u8>) -> Result<()> {
        let flow = self
            .verification
            .as_ref()
            .ok_or_else(|| anyhow!("no verification in progress"))?;
        let data = QrVerificationData::from_bytes(&bytes).map_err(|_| {
            anyhow!("That is not a verification code. Scan the code the other side shows.")
        })?;
        // The request moves on to the scanned code's verification,
        // which `crypto::drive` follows.
        match flow.request.scan_qr_code(data).await {
            Ok(Some(_)) => {}
            Ok(None) => bail!("This verification cannot take a scanned code now."),
            Err(matrix_sdk::Error::QrCodeScanError(e)) => match *e {
                // The keys in the code are not the ones this device
                // knows: what scanning is there to catch.
                ScanError::KeyMismatch { .. } => {
                    self.cancel_verification(
                        "The scanned code does not match the other side's keys, so \
                         nothing was verified.",
                    )
                    .await;
                }
                ScanError::FlowIdMismatch { .. } => bail!(
                    "That code is from another verification. Scan the code the other \
                     side shows now."
                ),
                e => bail!("That code cannot be used: {e}"),
            },
            Err(e) => return Err(e).into_anyhow(),
        }
        Ok(())
    }

    async fn confirm_verification(&mut self, matches: bool) -> Result<()> {
        let verification = self
            .verification
            .as_ref()
            .and_then(|flow| match flow.request.state() {
                VerificationRequestState::Transitioned { verification, .. } => Some(verification),
                _ => None,
            })
            .ok_or_else(|| anyhow!("no verification in progress"))?;
        if let Some(sas) = verification.clone().sas() {
            if matches {
                sas.confirm().await.into_anyhow()?;
            } else {
                sas.mismatch().await.into_anyhow()?;
            }
        } else if let Some(qr) = verification.qr() {
            // The other device scanned the code: confirm only if it
            // shows the scan worked.
            if matches {
                qr.confirm().await.into_anyhow()?;
            } else {
                qr.cancel().await.into_anyhow()?;
            }
        }
        Ok(())
    }
}
