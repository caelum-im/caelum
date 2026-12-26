// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! MSC4108 sign-in with a QR code. Either device may show it: the new one,
//! for the one that is signed in to scan, or the other way round.
use std::{path::Path, pin::pin};

use anyhow::{Result, bail};
use caelum_core::{
    BackendCommand, BackendContext, BackendEvent, EventSink, GrantAction, GrantWays, LoginGrant,
    SignInQr,
};
use caelum_core::{EncryptionEvent, rt::JoinHandle};
use futures_util::StreamExt as _;
use matrix_sdk::authentication::oauth::qrcode::{
    CheckCodeSender, ContinuationMessageSender, GeneratedQrProgress, GrantLoginProgress,
    QRCodeGrantLoginError, QRCodeLoginError, SecureChannelError,
};
use matrix_sdk::reqwest::Url;
use matrix_sdk::{
    Client,
    authentication::oauth::qrcode::{
        LoginProgress, Msc4108IntentData, QrCodeData, QrCodeIntentData, QrProgress,
    },
};
use tokio::sync::mpsc;

use crate::{DEVICE_NAME, build_client, code_login};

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
    caelum_core::rt::spawn(async move {
        let ways = match client.oauth().check_qr_grant_login_support().await {
            Ok(support) => GrantWays {
                show: support.can_generate(),
                scan: support.can_scan(),
            },
            Err(e) => {
                log::info!("QR sign-in support: {e}");
                GrantWays {
                    show: true,
                    scan: true,
                }
            }
        };
        if ways != GrantWays::default() {
            events.send(EncryptionEvent::CanGrantLogin(ways));
        }
    });
}

/// Whether what goes to `url` is safe from others on the way: over HTTPS, or
/// within this machine.
fn is_secure(url: &Url) -> bool {
    url.scheme() == "https"
        || url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
}

/// The dark modules of a QR code with `data`, row by row, after its width.
fn modules(data: &QrCodeData) -> Result<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::new(data.to_bytes())?;
    let dark = |c: qrcode::Color| c.select(true, false);
    Ok((
        code.width(),
        code.to_colors().into_iter().map(dark).collect(),
    ))
}

/// The code of a device that is signed in, and its homeserver.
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
    if !is_secure(rendezvous_url)
        || !(server_name.parse().is_ok_and(|url| is_secure(&url))
            || <&matrix_sdk::ruma::ServerName>::try_from(server_name.as_str()).is_ok())
    {
        bail!("This sign-in code has an invalid or insecure server address.");
    }
    Ok((server_name.clone(), code))
}

/// The code of a device that wants to sign in.
fn decode_new_device(bytes: &[u8]) -> Result<QrCodeData> {
    let Ok(code) = QrCodeData::from_bytes(bytes) else {
        bail!("That is not a Matrix sign-in code. Scan the code your new device shows.");
    };
    let QrCodeIntentData::Msc4108 {
        data: Msc4108IntentData::Login,
        rendezvous_url,
    } = code.intent_data()
    else {
        bail!("That code is from a device that is signed in. Scan the code your new device shows.");
    };
    if !is_secure(rendezvous_url) {
        bail!("This sign-in code has an insecure server address.");
    }
    Ok(code)
}

/// What to tell the user about a failed sign-in, by either way.
fn login_error(error: QRCodeLoginError) -> anyhow::Error {
    // SDK errors can contain the rendezvous URL.
    let reason = match error {
        QRCodeLoginError::NotFound => "This code expired. Start again with a fresh code.",
        QRCodeLoginError::LoginFailure { .. } => {
            "The other device declined sign-in. Start again with a fresh code."
        }
        QRCodeLoginError::SecretImport(_) => {
            "Couldn’t transfer encryption keys. Try again on a verified device."
        }
        QRCodeLoginError::SecureChannel(SecureChannelError::InvalidCheckCode) => {
            "The digits didn’t match. Start again with a fresh code."
        }
        e => {
            log::warn!("QR sign-in: {e:?}");
            "QR sign-in failed. Check that your server supports QR sign-in and try a fresh code."
        }
    };
    anyhow::anyhow!(reason)
}

/// Signs in with a code shown here, on `client`'s homeserver: a device that
/// is signed in scans it, the user types the digits it shows, and approves
/// this device in its browser.
pub async fn sign_in_showing(client: &Client, ctx: &BackendContext) -> Result<()> {
    let oauth = client.oauth();
    match oauth.check_qr_login_support().await {
        Ok(support) if support.can_generate() => {}
        Ok(_) => bail!(
            "{} does not offer signing in with a QR code. Sign in another way.",
            client.homeserver()
        ),
        Err(e) => {
            log::warn!("QR sign-in support: {e}");
            bail!(
                "{} does not offer signing in with a QR code, or can’t be reached.",
                client.homeserver()
            );
        }
    }
    let registration = code_login::registration()?;
    let login = oauth.login_with_qr_code(Some(&registration)).generate();
    let mut progress = pin!(login.subscribe_to_progress());
    let mut login = login.into_future();
    let mut digits: Option<CheckCodeSender> = None;
    loop {
        tokio::select! {
            result = &mut login => {
                result.map_err(login_error)?;
                break;
            }
            command = ctx.commands.recv() => match command {
                Ok(BackendCommand::Shutdown | BackendCommand::Logout) | Err(_) => {
                    bail!("Sign-in cancelled.")
                }
                Ok(BackendCommand::SignInDigits(code)) => {
                    if let Some(sender) = digits.take() {
                        ctx.events.send(BackendEvent::SignInQr(SignInQr::Waiting));
                        sender.send(code).await?;
                    }
                }
                Ok(other) => log::debug!("ignoring {other:?} while signing in"),
            },
            Some(state) = progress.next() => {
                match state {
                    LoginProgress::Starting | LoginProgress::Done => {}
                    LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrReady(data)) => {
                        let (width, modules) = modules(&data)?;
                        ctx.events.send(BackendEvent::SignInQr(SignInQr::Show { width, modules }));
                    }
                    LoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrScanned(sender)) => {
                        digits = Some(sender);
                        ctx.events.send(BackendEvent::SignInQr(SignInQr::EnterDigits));
                    }
                    LoginProgress::WaitingForToken { user_code } => {
                        ctx.events.send(BackendEvent::Status(approve(&user_code)));
                    }
                    LoginProgress::SyncingSecrets => {
                        ctx.events.send(BackendEvent::Status(TRANSFERRING.into()));
                    }
                }
            }
        }
    }
    name_device(client).await;
    Ok(())
}

const TRANSFERRING: &str = "Transferring encryption keys…";

fn approve(user_code: &str) -> String {
    // Some sign-in services fill the code in on the page, others ask for it.
    format!(
        "Approve sign-in on your other device. If the page there asks for a code or shows one, \
         it is {user_code}."
    )
}

async fn name_device(client: &Client) {
    if let Some(device) = client.device_id() {
        let _ = client.rename_device(device, DEVICE_NAME).await;
    }
}

/// Signs in with the code a device that is signed in shows.
pub async fn sign_in(
    bytes: &[u8],
    dir: &Path,
    passphrase: &str,
    events: &EventSink,
) -> Result<Client> {
    let (server, code) = decode(bytes)?;
    let client = build_client(&server, dir, passphrase).await?;
    let oauth = client.oauth();
    let registration = code_login::registration()?;
    let login = oauth.login_with_qr_code(Some(&registration)).scan(&code);
    let mut progress = pin!(login.subscribe_to_progress());
    let mut login = login.into_future();
    loop {
        tokio::select! {
            result = &mut login => {
                result.map_err(login_error)?;
                break;
            }
            Some(state) = progress.next() => {
                let message = match state {
                    LoginProgress::Starting | LoginProgress::Done => continue,
                    LoginProgress::EstablishingSecureChannel(QrProgress { check_code }) =>
                        format!("Enter {check_code:02} on your other device to confirm this sign-in."),
                    LoginProgress::WaitingForToken { user_code } => approve(&user_code),
                    LoginProgress::SyncingSecrets => TRANSFERRING.into(),
                };
                events.send(BackendEvent::Status(message));
            }
        }
    }
    name_device(&client).await;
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
    /// Signs in another device with the code it shows, as `scanned` here,
    /// or with one this device shows.
    pub fn start(client: Client, events: EventSink, scanned: Option<Vec<u8>>) -> Self {
        let (replies, mut responses) = mpsc::channel(1);
        let task = caelum_core::rt::spawn(async move {
            let result = match scanned {
                Some(code) => grant_scanned(&client, &events, &mut responses, &code).await,
                None => grant_login(&client, &events, &mut responses).await,
            };
            let stage = match result {
                Ok(()) => LoginGrant::Done,
                Err(e) => LoginGrant::Failed(e.to_string()),
            };
            events.send(EncryptionEvent::LoginGrant(stage));
        });
        Self { task, replies }
    }

    pub fn respond(&self, action: GrantAction) {
        let _ = self.replies.try_send(action);
    }
}

/// The sign-in service's own address, whose pages the user may approve a new
/// device on, if it lets devices sign in with a code.
async fn sign_in_service(client: &Client) -> Result<Url> {
    match client.oauth().server_metadata().await {
        Ok(metadata) if metadata.device_authorization_endpoint.is_some() => Ok(metadata.issuer),
        _ => bail!("This server doesn’t offer QR sign-in."),
    }
}

/// What to tell the user when the other device could not be signed in.
fn grant_error(error: QRCodeGrantLoginError) -> anyhow::Error {
    let reason = match error {
        QRCodeGrantLoginError::InvalidCheckCode => {
            "The digits didn’t match. Start again with a new code."
        }
        QRCodeGrantLoginError::NotFound => "The code expired. Start again with a new code.",
        QRCodeGrantLoginError::LoginFailure { .. } => {
            "The new device stopped signing in. Start again with a new code."
        }
        e => {
            log::warn!("signing in another device: {e:?}");
            "Couldn’t sign in the other device. Check that your server supports QR sign-in and \
             try again."
        }
    };
    anyhow::anyhow!(reason)
}

/// Has the user approve the new device on the page at `uri`, which came from
/// that device: only the account's own sign-in service gets opened.
async fn approve_new_device(
    uri: Url,
    issuer: &Url,
    continuation: ContinuationMessageSender,
    events: &EventSink,
    responses: &mut mpsc::Receiver<GrantAction>,
) -> Result<()> {
    if !is_secure(&uri) || uri.origin() != issuer.origin() {
        continuation.cancel().await?;
        bail!("The approval page doesn’t match your sign-in server.");
    }
    events.send(EncryptionEvent::LoginGrant(LoginGrant::Approve(
        uri.to_string(),
    )));
    let Some(GrantAction::Approved) = responses.recv().await else {
        bail!("Sign-in cancelled.")
    };
    continuation.confirm().await?;
    Ok(())
}

async fn grant_login(
    client: &Client,
    events: &EventSink,
    responses: &mut mpsc::Receiver<GrantAction>,
) -> Result<()> {
    let issuer = sign_in_service(client).await?;
    let grant = client.oauth().grant_login_with_qr_code().generate();
    let mut progress = pin!(grant.subscribe_to_progress());
    let mut grant = grant.into_future();
    loop {
        tokio::select! {
            result = &mut grant => return result.map_err(grant_error),
            Some(state) = progress.next() => {
                let stage = match state {
                    GrantLoginProgress::Starting | GrantLoginProgress::Done => continue,
                    GrantLoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrReady(data)) => {
                        let (width, modules) = modules(&data)?;
                        LoginGrant::Show { width, modules }
                    }
                    GrantLoginProgress::EstablishingSecureChannel(GeneratedQrProgress::QrScanned(sender)) => {
                        events.send(EncryptionEvent::LoginGrant(LoginGrant::EnterCode));
                        let Some(GrantAction::Check(check)) = responses.recv().await else { bail!("Sign-in cancelled.") };
                        sender.send(check).await?;
                        LoginGrant::Waiting
                    }
                    GrantLoginProgress::WaitingForAuth { verification_uri, continuation_sender } => {
                        approve_new_device(verification_uri, &issuer, continuation_sender, events, responses).await?;
                        LoginGrant::Waiting
                    }
                    GrantLoginProgress::SyncingSecrets => LoginGrant::Transferring,
                };
                events.send(EncryptionEvent::LoginGrant(stage));
            }
        }
    }
}

/// Signs in the device whose code this one's camera read.
async fn grant_scanned(
    client: &Client,
    events: &EventSink,
    responses: &mut mpsc::Receiver<GrantAction>,
    code: &[u8],
) -> Result<()> {
    let code = decode_new_device(code)?;
    let issuer = sign_in_service(client).await?;
    let grant = client.oauth().grant_login_with_qr_code().scan(&code);
    let mut progress = pin!(grant.subscribe_to_progress());
    let mut grant = grant.into_future();
    loop {
        tokio::select! {
            result = &mut grant => return result.map_err(grant_error),
            Some(state) = progress.next() => {
                let stage = match state {
                    GrantLoginProgress::Starting | GrantLoginProgress::Done => continue,
                    GrantLoginProgress::EstablishingSecureChannel(QrProgress { check_code }) =>
                        LoginGrant::Digits(check_code),
                    GrantLoginProgress::WaitingForAuth { verification_uri, continuation_sender } => {
                        approve_new_device(verification_uri, &issuer, continuation_sender, events, responses).await?;
                        LoginGrant::Waiting
                    }
                    GrantLoginProgress::SyncingSecrets => LoginGrant::Transferring,
                };
                events.send(EncryptionEvent::LoginGrant(stage));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code of a device that wants to sign in, whose channel is at `url`.
    fn new_device(url: &str) -> Vec<u8> {
        let mut bytes = b"MATRIX\x02\x03".to_vec();
        bytes.extend([7; 32]);
        bytes.extend((url.len() as u16).to_be_bytes());
        bytes.extend(url.as_bytes());
        bytes
    }

    #[test]
    fn a_new_devices_code_needs_a_secure_channel() {
        assert!(decode_new_device(&new_device("https://example.org/rendezvous/1")).is_ok());
        assert!(decode_new_device(&new_device("http://example.org/rendezvous/1")).is_err());
        // Nobody else hears what stays on this machine.
        assert!(decode_new_device(&new_device("http://localhost/rendezvous/1")).is_ok());
    }

    #[test]
    fn only_accept_a_code_from_the_signed_in_device() {
        let mut bytes = b"MATRIX\x02\x04".to_vec();
        bytes.extend([7; 32]);
        for field in ["https://example.org/rendezvous/1", "example.org"] {
            bytes.extend((field.len() as u16).to_be_bytes());
            bytes.extend(field.as_bytes());
        }
        assert_eq!(decode(&bytes).unwrap().0, "example.org");
        assert!(decode_new_device(&bytes).is_err());
        bytes[7] = 3;
        assert!(decode(&bytes).is_err());
        assert!(decode(b"not a Matrix code").is_err());
        assert!(decode_new_device(b"not a Matrix code").is_err());
    }
}
