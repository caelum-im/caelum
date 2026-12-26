// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Resetting a lost recovery key. A device with the user's cross-signing
//! keys only rotates the key. Without them, the user's whole encryption
//! identity is reset: the server's key backup and secret storage go, new
//! cross-signing keys are uploaded once the user authorizes it (password,
//! or approval in the browser), and recovery is set up again.

use std::sync::Arc;

use caelum_core::{EncryptionEvent, EventSink, ResetAuth};
use matrix_sdk::Client;
use matrix_sdk::encryption::CrossSigningResetAuthType;
use matrix_sdk::encryption::recovery::RecoveryError;

use crate::{Session, recovery_error};

/// A reset of the user's encryption identity that waits for authorization.
pub(crate) struct PendingReset {
    handle: Arc<matrix_sdk::encryption::recovery::IdentityResetHandle>,
    /// What the user chose to unlock the new recovery with.
    passphrase: Option<String>,
}

impl Session {
    /// Starts or continues a reset; `password` answers `ResetNeeds`.
    pub(crate) async fn reset_recovery(
        &mut self,
        password: Option<String>,
        passphrase: Option<String>,
    ) {
        let events = self.ctx.events.clone();
        let client = self.client.clone();
        let keeps_identity = self.reset.is_none()
            && client
                .encryption()
                .cross_signing_status()
                .await
                .is_some_and(|status| status.is_complete());
        if keeps_identity {
            caelum_core::rt::spawn(async move {
                let recovery = client.encryption().recovery();
                let mut reset = recovery.reset_key();
                if let Some(passphrase) = &passphrase {
                    reset = reset.with_passphrase(passphrase);
                }
                match reset.await {
                    Ok(key) => events.send(EncryptionEvent::RecoveryKey(key)),
                    Err(e) => {
                        log::warn!("resetting the recovery key failed: {e:#}");
                        events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
                    }
                };
            });
            return;
        }
        let reset = match self.reset.take() {
            Some(reset) => reset,
            None => match client.encryption().recovery().reset_identity().await {
                Ok(Some(handle)) => PendingReset {
                    handle: Arc::new(handle),
                    passphrase,
                },
                // The server asked for no authorization.
                Ok(None) => {
                    caelum_core::rt::spawn(set_up(client, events, passphrase));
                    return;
                }
                Err(e) => {
                    log::warn!("resetting the encryption identity failed: {e:#}");
                    events.send(EncryptionEvent::RecoveryFailed(e.to_string()));
                    return;
                }
            },
        };
        match reset.handle.auth_type().clone() {
            CrossSigningResetAuthType::Uiaa(uiaa) => {
                let (Some(password), Some(user)) = (password, client.user_id()) else {
                    self.reset = Some(reset);
                    events.send(EncryptionEvent::ResetNeeds(ResetAuth::Password {
                        retry: false,
                    }));
                    return;
                };
                let auth = uiaa.as_password_auth_data(user.to_owned().into(), password);
                match reset.handle.reset(auth).await {
                    Ok(()) => {
                        caelum_core::rt::spawn(set_up(client, events, reset.passphrase));
                    }
                    // The server refused the password: the reset can go on
                    // with another.
                    Err(RecoveryError::Sdk(e)) if e.as_uiaa_response().is_some() => {
                        self.reset = Some(reset);
                        events.send(EncryptionEvent::ResetNeeds(ResetAuth::Password {
                            retry: true,
                        }));
                    }
                    Err(e) => {
                        log::warn!("authorizing the encryption reset failed: {e:#}");
                        events.send(EncryptionEvent::RecoveryFailed(e.to_string()));
                    }
                }
            }
            CrossSigningResetAuthType::OAuth(oauth) => {
                events.send(EncryptionEvent::ResetNeeds(ResetAuth::Approve(
                    oauth.approval_url.to_string(),
                )));
                // Waits for the approval, for up to two minutes.
                caelum_core::rt::spawn(async move {
                    match reset.handle.reset(oauth.as_auth_data()).await {
                        Ok(()) => set_up(client, events, reset.passphrase).await,
                        Err(e) => {
                            log::warn!("approving the encryption reset failed: {e:#}");
                            events.send(EncryptionEvent::RecoveryFailed(
                                "The reset was not approved in time. Try again.".into(),
                            ));
                        }
                    }
                });
            }
        }
    }
}

/// Sets up secret storage and the key backup, and sends the key for the user
/// to save. `passphrase` unlocks them too.
pub(crate) async fn set_up(client: Client, events: EventSink, passphrase: Option<String>) {
    let recovery = client.encryption().recovery();
    let mut enable = recovery.enable();
    if let Some(passphrase) = &passphrase {
        enable = enable.with_passphrase(passphrase);
    }
    match enable.await {
        Ok(key) => events.send(EncryptionEvent::RecoveryKey(key)),
        Err(e) => {
            log::warn!("setting up recovery failed: {e:#}");
            events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
        }
    };
}
