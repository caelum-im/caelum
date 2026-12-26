// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Signing in with a code entered on another device: the OAuth 2.0 device
//! authorization grant (RFC 8628), for when this device's browser can't come
//! back to Anemo, or it has none.
use anyhow::{Context as _, Result, bail};
use caelum_core::{BackendContext, BackendEvent, SignInCode};
use matrix_sdk::Client;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{ClientRegistrationData, DeviceCodeLoginError};
use matrix_sdk::ruma::serde::Raw;

use crate::error::SdkResult as _;
use crate::{CLIENT_URI, DEVICE_NAME, cancelled};

/// How Anemo registers with a sign-in service to sign in without coming back
/// from the browser: with a code shown here, or by scanning one.
pub(crate) fn registration() -> Result<ClientRegistrationData> {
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
    Ok(Raw::new(&metadata)?.into())
}

/// Has the UI show a code and the page to enter it on, and waits until the
/// user approves this device there, declines it, or cancels.
pub(crate) async fn sign_in(client: &Client, ctx: &BackendContext) -> Result<()> {
    let oauth = client.oauth();
    if let Err(e) = oauth.server_metadata().await {
        log::info!("no OAuth 2.0 server: {e}");
        bail!(
            "{} does not offer signing in with a code. Sign in with a password.",
            client.homeserver()
        );
    }
    let login = match oauth
        .login_with_device_code(None, Some(registration()?), None)
        .await
    {
        Err(DeviceCodeLoginError::NoDeviceAuthorizationEndpoint) => bail!(
            "{} does not offer signing in with a code. Sign in with the browser.",
            client.homeserver()
        ),
        other => other
            .into_anyhow()
            .context("registering with the sign-in service")?,
    };
    ctx.events.send(BackendEvent::SignInCode(SignInCode {
        url: login.verification_uri().to_string(),
        code: login.user_code().to_owned(),
        qr: login
            .verification_uri_complete()
            .and_then(|page| qr(page.as_str())),
    }));
    ctx.events
        .send(BackendEvent::Status("Waiting for the other device…".into()));
    let result = tokio::select! {
        result = login.finish() => result,
        () = cancelled(ctx) => bail!("Sign-in cancelled."),
    };
    match result {
        Err(DeviceCodeLoginError::AccessDenied) => bail!("Sign-in was declined."),
        Err(DeviceCodeLoginError::ExpiredToken) => {
            bail!("The code expired. Sign in again for a new one.")
        }
        other => other.into_anyhow().context("finishing the sign-in")?,
    }
    if let Some(device) = client.device_id()
        && let Err(e) = client.rename_device(device, DEVICE_NAME).await
    {
        log::warn!("naming this device: {e}");
    }
    Ok(())
}

/// The QR code of a page: its width in modules, then the dark modules row
/// by row.
fn qr(page: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::new(page)
        .map_err(|e| log::warn!("no QR code of the sign-in page: {e}"))
        .ok()?;
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c.select(true, false))
        .collect();
    Some((code.width(), modules))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_page_becomes_a_square_qr_code() {
        let (width, modules) = super::qr("https://auth.example.org/link?code=HJ7Q2WXK").unwrap();
        assert!(width >= 21);
        assert_eq!(modules.len(), width * width);
        // The finder pattern's corner is dark.
        assert!(modules[0]);
    }
}
