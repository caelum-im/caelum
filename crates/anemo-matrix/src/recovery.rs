//! Resetting a lost recovery key. A device with the user's cross-signing
//! keys only rotates the key. Without them, the user's whole encryption
//! identity is reset: the server's key backup and secret storage go, new
//! cross-signing keys are uploaded once the user authorizes it (password,
//! or approval in the browser), and recovery is set up again.

use std::sync::Arc;

use anemo_core::{EncryptionEvent, EventSink, ResetAuth};
use matrix_sdk::Client;
use matrix_sdk::encryption::CrossSigningResetAuthType;
use matrix_sdk::encryption::recovery::RecoveryError;

use crate::{Session, recovery_error};

impl Session {
    /// Starts or continues a reset; `password` answers `ResetNeeds`.
    pub(crate) async fn reset_recovery(&mut self, password: Option<String>) {
        let events = self.ctx.events.clone();
        let client = self.client.clone();
        let keeps_identity = self.reset.is_none()
            && client
                .encryption()
                .cross_signing_status()
                .await
                .is_some_and(|status| status.is_complete());
        if keeps_identity {
            anemo_core::rt::spawn(async move {
                match client.encryption().recovery().reset_key().await {
                    Ok(key) => events.send(EncryptionEvent::RecoveryKey(key)),
                    Err(e) => {
                        log::warn!("resetting the recovery key failed: {e:#}");
                        events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
                    }
                };
            });
            return;
        }
        let handle = match self.reset.take() {
            Some(handle) => handle,
            None => match client.encryption().recovery().reset_identity().await {
                Ok(Some(handle)) => Arc::new(handle),
                // The server asked for no authorization.
                Ok(None) => {
                    anemo_core::rt::spawn(set_up_again(client, events));
                    return;
                }
                Err(e) => {
                    log::warn!("resetting the encryption identity failed: {e:#}");
                    events.send(EncryptionEvent::RecoveryFailed(e.to_string()));
                    return;
                }
            },
        };
        match handle.auth_type().clone() {
            CrossSigningResetAuthType::Uiaa(uiaa) => {
                let (Some(password), Some(user)) = (password, client.user_id()) else {
                    self.reset = Some(handle);
                    events.send(EncryptionEvent::ResetNeeds(ResetAuth::Password {
                        retry: false,
                    }));
                    return;
                };
                let auth = uiaa.as_password_auth_data(user.to_owned().into(), password);
                match handle.reset(auth).await {
                    Ok(()) => {
                        anemo_core::rt::spawn(set_up_again(client, events));
                    }
                    // The server refused the password: the reset can go on
                    // with another.
                    Err(RecoveryError::Sdk(e)) if e.as_uiaa_response().is_some() => {
                        self.reset = Some(handle);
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
                anemo_core::rt::spawn(async move {
                    match handle.reset(oauth.as_auth_data()).await {
                        Ok(()) => set_up_again(client, events).await,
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

/// After an identity reset: new secret storage and backup, and the key for
/// the user to save.
async fn set_up_again(client: Client, events: EventSink) {
    match client.encryption().recovery().enable().await {
        Ok(key) => events.send(EncryptionEvent::RecoveryKey(key)),
        Err(e) => {
            log::warn!("setting up recovery after the reset failed: {e:#}");
            events.send(EncryptionEvent::RecoveryFailed(recovery_error(&e)))
        }
    };
}
