// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The email addresses and phone numbers linked to the account (third-party
//! identifiers, `/account/3pid`): listing, adding and removing them. The
//! server sends a message to a new one, which the user confirms by opening
//! its link or typing its code, and then asks for the password.

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use caelum_core::{AccountEvent, AddressKind, AddressStep, LinkedAddress};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::thirdparty::Medium;
use matrix_sdk::ruma::{ClientSecret, OwnedClientSecret, OwnedSessionId, UInt};

use crate::Session;
use crate::account::account_error;
use crate::error::SdkResult as _;

/// The country a phone number is read as being in where it does not say. It
/// always does, as Anemo sends it with the country's code.
const COUNTRY: &str = "US";

/// An address the server sent a message to.
pub(crate) struct Adding {
    address: LinkedAddress,
    secret: OwnedClientSecret,
    session: OwnedSessionId,
    /// Where the code in the message goes, if it has one.
    submit_url: Option<String>,
}

fn medium(kind: AddressKind) -> Medium {
    match kind {
        AddressKind::Email => Medium::Email,
        AddressKind::Phone => Medium::Msisdn,
    }
}

impl Session {
    fn address_step(&self, step: AddressStep) {
        self.ctx.events.send(AccountEvent::AddressStep(step));
    }

    /// Answers `ListAddresses`.
    pub(crate) fn list_addresses(&self) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            let found = client.account().get_3pids().await;
            let addresses = found
                .map(|response| {
                    let known = response.threepids.into_iter().filter_map(|id| {
                        let kind = match id.medium {
                            Medium::Email => AddressKind::Email,
                            Medium::Msisdn => AddressKind::Phone,
                            _ => return None,
                        };
                        let address = id.address;
                        Some(LinkedAddress { kind, address })
                    });
                    known.collect()
                })
                .map_err(|e| e.to_string());
            events.send(AccountEvent::Addresses(addresses));
        });
    }

    /// Has the server send a message to an address to link.
    pub(crate) async fn add_address(&mut self, address: LinkedAddress) {
        self.adding_address = None;
        let account = self.client.account();
        let secret = ClientSecret::new();
        let attempt = UInt::from(1u32);
        let sent = match address.kind {
            AddressKind::Email => account
                .request_3pid_email_token(&secret, &address.address, attempt)
                .await
                // The email holds a link, which needs no code from here.
                .map(|response| (response.sid, None)),
            AddressKind::Phone => account
                .request_3pid_msisdn_token(&secret, COUNTRY, &address.shown(), attempt)
                .await
                .map(|response| (response.sid, response.submit_url)),
        };
        match sent {
            Ok((session, submit_url)) => {
                self.address_step(AddressStep::Confirm {
                    address: address.clone(),
                    code: submit_url.is_some(),
                });
                self.adding_address = Some(Adding {
                    address,
                    secret,
                    session,
                    submit_url,
                });
            }
            Err(e) => {
                let reason = match e.client_api_error_kind() {
                    Some(ErrorKind::ThreepidInUse) => {
                        "Another account on your server has this address.".to_owned()
                    }
                    Some(ErrorKind::ThreepidDenied | ErrorKind::ThreepidMediumNotSupported) => {
                        "Your server does not take this address.".to_owned()
                    }
                    _ => format!("Your server could not send a message there: {e}"),
                };
                self.address_step(AddressStep::Failed(reason));
            }
        }
    }

    /// Links the address once the user confirmed the message sent to it.
    pub(crate) async fn confirm_address(&mut self, code: Option<String>, password: &str) {
        let Some(adding) = &mut self.adding_address else {
            return;
        };
        if let (Some(url), Some(code)) = (&adding.submit_url, code) {
            match submit_code(&self.client, url, adding, code.trim()).await {
                // A code works once, and the password may be wrong yet.
                Ok(true) => adding.submit_url = None,
                Ok(false) => {
                    self.address_step(AddressStep::Failed("That is not the code.".into()));
                    return;
                }
                Err(e) => {
                    self.address_step(AddressStep::Failed(format!(
                        "The code could not be checked: {e:#}"
                    )));
                    return;
                }
            }
        }
        let auth = self.password_auth(password);
        let Some(adding) = &self.adding_address else {
            return;
        };
        let added = self
            .client
            .account()
            .add_3pid(&adding.secret, &adding.session, Some(auth))
            .await;
        match added {
            Ok(_) => {
                self.adding_address = None;
                self.address_step(AddressStep::Done);
                self.list_addresses();
            }
            Err(e) => {
                let unconfirmed = matches!(
                    e.client_api_error_kind(),
                    Some(ErrorKind::ThreepidAuthFailed)
                );
                let reason = match (unconfirmed, adding.address.kind) {
                    (true, AddressKind::Email) => {
                        "Open the link in the email first, then try again.".to_owned()
                    }
                    (true, AddressKind::Phone) => "Your number is not confirmed yet.".to_owned(),
                    (false, _) => account_error(&e, "add the address"),
                };
                self.address_step(AddressStep::Failed(reason));
            }
        }
    }

    pub(crate) fn cancel_address(&mut self) {
        self.adding_address = None;
        self.address_step(AddressStep::Done);
    }

    pub(crate) async fn remove_address(&self, address: LinkedAddress) -> Result<()> {
        self.client
            .account()
            .delete_3pid(&address.address, medium(address.kind), None)
            .await
            .into_anyhow()
            .with_context(|| format!("removing {}", address.shown()))?;
        self.list_addresses();
        Ok(())
    }
}

/// Hands the code of a message to where the server said, and returns whether
/// it was right.
async fn submit_code(
    client: &matrix_sdk::Client,
    url: &str,
    adding: &Adding,
    code: &str,
) -> Result<bool> {
    #[derive(serde::Deserialize)]
    struct Answer {
        success: bool,
    }
    let body = serde_json::json!({
        "sid": adding.session,
        "client_secret": adding.secret,
        "token": code,
    });
    let response = client
        .http_client()
        .raw()
        .post(url)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    let status = response.status();
    // A wrong code may come as an error, too.
    if status.is_client_error() {
        return Ok(false);
    }
    if !status.is_success() {
        return Err(anyhow!("the server answered {status}"));
    }
    Ok(serde_json::from_slice::<Answer>(&response.bytes().await?)?.success)
}
