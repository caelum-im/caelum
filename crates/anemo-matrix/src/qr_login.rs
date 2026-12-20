//! MSC4108 sign-in on the scanning device and approval on the existing device.
use std::{path::Path, pin::pin};

use anemo_core::rt::JoinHandle;
use anemo_core::{BackendEvent, EventSink, GrantAction, LoginGrant};
use anyhow::{Result, bail};
use futures_util::StreamExt as _;
use matrix_sdk::authentication::oauth::qrcode::{
    GeneratedQrProgress, GrantLoginProgress, QRCodeGrantLoginError, QRCodeLoginError,
};
use matrix_sdk::{
    Client,
    authentication::oauth::{
        qrcode::{LoginProgress, Msc4108IntentData, QrCodeData, QrCodeIntentData, QrProgress},
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    },
    ruma::serde::Raw,
};
use tokio::sync::mpsc;

use crate::{CLIENT_URI, DEVICE_NAME, build_client};

/// Offers to sign in another device with a QR code where the account's
/// servers can: the account uses OAuth 2.0, its authorization server
/// lets a device sign in with a code, and the homeserver keeps the secure
/// channel this device's code opens. If the servers can't be asked now,
/// it is offered anyway, and an attempt tells what failed.
pub(crate) fn check_grant_support(client: &Client, events: &EventSink) {
    if client.oauth().full_session().is_none() {
        return;
    }
    let client = client.clone();
    let events = events.clone();
    anemo_core::rt::spawn(async move {
        let offer = match client.oauth().check_qr_grant_login_support().await {
            Ok(support) => support.can_generate(),
            Err(e) => {
                log::info!("QR sign-in support: {e}");
                true
            }
        };
        if offer {
            events.send(BackendEvent::CanGrantLogin);
        }
    });
}

fn decode(bytes: &[u8]) -> Result<(String, QrCodeData)> {
    let Ok(code) = QrCodeData::from_bytes(bytes) else {
        bail!("Scan a Matrix sign-in code from a device where you’re already signed in.");
    };
    let QrCodeIntentData::Msc4108 {
        data: Msc4108IntentData::Reciprocate { server_name },
        rendezvous_url,
    } = code.intent_data()
    else {
        bail!("Show the sign-in code on the device where you’re already signed in.");
    };
    if rendezvous_url.scheme() != "https"
        || !(server_name.starts_with("https://")
            || <&matrix_sdk::ruma::ServerName>::try_from(server_name.as_str()).is_ok())
    {
        bail!("This sign-in code has an invalid or insecure server address.");
    }
    Ok((server_name.clone(), code))
}

pub async fn sign_in(
    bytes: &[u8],
    dir: &Path,
    passphrase: &str,
    events: &EventSink,
) -> Result<Client> {
    let (server, code) = decode(bytes)?;
    let client = build_client(&server, dir, passphrase).await?;
    let oauth = client.oauth();
    // Tuwunel refuses a client without redirect URIs and the authorization
    // code grant, even one that only uses the device code grant.
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![
            OAuthGrantType::AuthorizationCode {
                redirect_uris: vec!["http://127.0.0.1/".parse()?],
            },
            OAuthGrantType::DeviceCode,
        ],
        Localized::new(CLIENT_URI.parse()?, []),
    );
    metadata.client_name = Some(Localized::new(DEVICE_NAME.to_owned(), []));
    let registration = Raw::new(&metadata)?.into();
    let login = oauth.login_with_qr_code(Some(&registration)).scan(&code);
    let mut progress = pin!(login.subscribe_to_progress());
    let mut login = login.into_future();
    loop {
        tokio::select! {
            result = &mut login => {
                // SDK errors can contain the rendezvous URL.
                match result {
                    Ok(()) => break,
                    Err(QRCodeLoginError::NotFound) => bail!("This code expired. Scan a fresh code."),
                    Err(QRCodeLoginError::LoginFailure { .. }) => bail!("The other device declined sign-in. Scan a fresh code to try again."),
                    Err(QRCodeLoginError::SecretImport(_)) => bail!("Couldn’t transfer encryption keys. Try again on a verified device."),
                    Err(e) => {
                        log::warn!("QR sign-in: {e:?}");
                        bail!("QR sign-in failed. Check that your server supports QR sign-in and scan a fresh code.");
                    }
                }
            }
            Some(state) = progress.next() => {
                let message = match state {
                    LoginProgress::Starting | LoginProgress::Done => continue,
                    LoginProgress::EstablishingSecureChannel(QrProgress { check_code }) =>
                        format!("Enter {check_code:02} on your other device to confirm this sign-in."),
                    LoginProgress::WaitingForToken { user_code } =>
                        format!("Approve sign-in on your other device. If asked, check that it shows {user_code}."),
                    LoginProgress::SyncingSecrets => "Transferring encryption keys…".into(),
                };
                events.send(BackendEvent::Status(message));
            }
        }
    }
    if let Some(device) = client.device_id() {
        let _ = client.rename_device(device, DEVICE_NAME).await;
    }
    Ok(client)
}

/// The existing device holds this task only while the user has the dialog open.
pub struct Grant {
    task: JoinHandle<()>,
    replies: mpsc::Sender<GrantAction>,
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Grant {
    pub fn start(client: Client, events: EventSink) -> Self {
        let (replies, mut responses) = mpsc::channel(1);
        let task = anemo_core::rt::spawn(async move {
            let result = grant_login(&client, &events, &mut responses).await;
            let stage = match result {
                Ok(()) => LoginGrant::Done,
                Err(e) => LoginGrant::Failed(e.to_string()),
            };
            events.send(BackendEvent::LoginGrant(stage));
        });
        Self { task, replies }
    }

    pub fn respond(&self, action: GrantAction) {
        let _ = self.replies.try_send(action);
    }
}

async fn grant_login(
    client: &Client,
    events: &EventSink,
    responses: &mut mpsc::Receiver<GrantAction>,
) -> Result<()> {
    let oauth = client.oauth();
    let Ok(metadata) = oauth.server_metadata().await else {
        bail!("This server doesn’t offer QR sign-in.");
    };
    if metadata.device_authorization_endpoint.is_none() {
        bail!("This server doesn’t offer QR sign-in.");
    }
    let grant = oauth.grant_login_with_qr_code().generate();
    let mut progress = pin!(grant.subscribe_to_progress());
    let mut grant = grant.into_future();
    loop {
        tokio::select! {
            result = &mut grant => return match result {
                Ok(()) => Ok(()),
                Err(QRCodeGrantLoginError::InvalidCheckCode) => bail!("The digits didn’t match. Start again with a new code."),
                Err(QRCodeGrantLoginError::NotFound) => bail!("The code expired. Start again with a new code."),
                Err(_) => bail!("Couldn’t sign in the other device. Check that your server supports QR sign-in and try again."),
            },
            Some(state) = progress.next() => {
                let stage = match state {
                    GrantLoginProgress::Starting | GrantLoginProgress::Done => continue,
                    GrantLoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrReady(data)) => {
                        let code = qrcode::QrCode::new(data.to_bytes())?;
                        LoginGrant::Show {
                            width: code.width(),
                            modules: code.to_colors().into_iter().map(|c| c.select(true, false)).collect(),
                        }
                    }
                    GrantLoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrScanned(sender)) => {
                        events.send(BackendEvent::LoginGrant(LoginGrant::EnterCode));
                        let Some(GrantAction::Check(check)) = responses.recv().await else { bail!("Sign-in cancelled.") };
                        sender.send(check).await?;
                        LoginGrant::Waiting
                    }
                    GrantLoginProgress::WaitingForAuth { verification_uri, continuation_sender } => {
                        // This URL came from the scanning device. Only offer the
                        // account's own authorization server to the browser.
                        if verification_uri.scheme() != "https" || verification_uri.origin() != metadata.issuer.origin() {
                            continuation_sender.cancel().await?;
                            bail!("The approval page doesn’t match your sign-in server.");
                        }
                        events.send(BackendEvent::LoginGrant(LoginGrant::Approve(verification_uri.to_string())));
                        let Some(GrantAction::Approved) = responses.recv().await else { bail!("Sign-in cancelled.") };
                        continuation_sender.confirm().await?;
                        LoginGrant::Waiting
                    }
                    GrantLoginProgress::SyncingSecrets => LoginGrant::Transferring,
                };
                events.send(BackendEvent::LoginGrant(stage));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_a_code_from_the_signed_in_device() {
        let mut bytes = b"MATRIX\x02\x04".to_vec();
        bytes.extend([7; 32]);
        for field in ["https://example.org/rendezvous/1", "example.org"] {
            bytes.extend((field.len() as u16).to_be_bytes());
            bytes.extend(field.as_bytes());
        }
        assert_eq!(decode(&bytes).unwrap().0, "example.org");
        bytes[7] = 3;
        assert!(decode(&bytes).is_err());
        assert!(decode(b"not a Matrix code").is_err());
    }
}
