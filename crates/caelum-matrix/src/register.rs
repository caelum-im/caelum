// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Creating an account on a homeserver (`/register` with user-interactive
//! authentication), and signing in through the older single sign-on
//! (`m.login.sso`) on servers without OAuth 2.0.

use crate::error::SdkResult as _;
use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{BackendContext, BackendEvent, LoginRequest};
use matrix_sdk::Client;
use matrix_sdk::ruma::api::client::account::register;
use matrix_sdk::ruma::api::client::session::get_login_types::v3::LoginType;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, Dummy, RegistrationToken, Terms, UiaaInfo};
use matrix_sdk::ruma::api::error::ErrorKind;

use crate::DEVICE_NAME;

/// The stages of user-interactive authentication Anemo completes itself.
const DUMMY: &str = "m.login.dummy";
const TOKEN: &str = "m.login.registration_token";
const TERMS: &str = "m.login.terms";

/// How many rounds of user-interactive authentication a registration may
/// take before Anemo gives up.
const MAX_STAGES: usize = 6;

/// Creates an account with the user name and password of `request`, and
/// signs in to it.
pub(crate) async fn register(client: &Client, request: &LoginRequest) -> Result<()> {
    let user = request.user.trim();
    let localpart = user
        .strip_prefix('@')
        .map(|rest| rest.split(':').next().unwrap_or(rest))
        .unwrap_or(user);
    if localpart.is_empty() {
        bail!("choose a user name");
    }
    if request.password.is_empty() {
        bail!("choose a password");
    }
    let mut register = register::v3::Request::new();
    register.username = Some(localpart.to_owned());
    register.password = Some(request.password.clone());
    register.initial_device_display_name = Some(DEVICE_NAME.to_owned());
    register.refresh_token = true;
    let token = request
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    for _ in 0..MAX_STAGES {
        match client.matrix_auth().register(register.clone()).await {
            Ok(_) => return Ok(()),
            Err(e) => {
                if let Some(info) = e.as_uiaa_response() {
                    register.auth = Some(next_stage(info, token)?);
                    continue;
                }
                return Err(match e.client_api_error_kind() {
                    Some(ErrorKind::UserInUse) => anyhow!("That user name is taken."),
                    Some(ErrorKind::InvalidUsername) => anyhow!(
                        "That user name cannot be used. Use lowercase letters, digits and \
                         . _ = - / only."
                    ),
                    Some(ErrorKind::WeakPassword) => {
                        anyhow!("The server finds that password too weak. Choose a longer one.")
                    }
                    Some(ErrorKind::Forbidden) | Some(ErrorKind::Unrecognized) => anyhow!(
                        "{} does not let new accounts be created here.",
                        client.homeserver()
                    ),
                    _ => anyhow!("{e}").context("creating the account"),
                });
            }
        }
    }
    bail!("The server kept asking for more steps; create the account on its website instead.")
}

/// The answer to the next stage of the first registration flow Anemo can
/// complete.
fn next_stage(info: &UiaaInfo, token: Option<&str>) -> Result<AuthData> {
    if let Some(error) = &info.auth_error {
        if error.kind == ErrorKind::Forbidden && token.is_some() {
            bail!("The server did not accept that registration token.");
        }
        bail!(
            "The server refused a step of the registration: {}",
            error.message
        );
    }
    let can = |stage: &str| match stage {
        DUMMY | TERMS => true,
        TOKEN => token.is_some(),
        _ => false,
    };
    let flow = info
        .flows
        .iter()
        .find(|flow| flow.stages.iter().all(|s| can(s.as_str())));
    let Some(flow) = flow else {
        let wants_token = info
            .flows
            .iter()
            .any(|flow| flow.stages.iter().any(|s| s.as_str() == TOKEN));
        if wants_token {
            bail!(
                "This server needs a registration token to create an account. Enter the one you were given."
            );
        }
        bail!(
            "This server asks for something Anemo cannot offer, such as an email address or a \
             captcha. Create the account on the server's website, then sign in here."
        );
    };
    let stage = flow
        .stages
        .iter()
        .find(|stage| !info.completed.contains(stage))
        .ok_or_else(|| anyhow!("the server asked for no further step but did not finish"))?;
    let session = info.session.clone();
    Ok(match stage.as_str() {
        TOKEN => {
            let mut auth = RegistrationToken::new(token.unwrap_or_default().to_owned());
            auth.session = session;
            AuthData::RegistrationToken(auth)
        }
        // Creating the account accepts the server's terms, as its sign-up
        // form says.
        TERMS => {
            let mut auth = Terms::new();
            auth.session = session;
            AuthData::Terms(auth)
        }
        _ => {
            let mut auth = Dummy::new();
            auth.session = session;
            AuthData::Dummy(auth)
        }
    })
}

/// Whether the server offers the older single sign-on.
pub(crate) async fn offers_sso(client: &Client) -> bool {
    match client.matrix_auth().get_login_types().await {
        Ok(types) => types
            .flows
            .iter()
            .any(|flow| matches!(flow, LoginType::Sso(_))),
        Err(e) => {
            log::info!("login types: {e}");
            false
        }
    }
}

/// Signs in through the server's single sign-on page: the browser comes
/// back to `redirect_uri` with a login token, which `redirected` yields as
/// the query of that address.
pub(crate) async fn sign_in_with_sso(
    client: &Client,
    ctx: &BackendContext,
    redirect_uri: &str,
    redirected: impl std::future::Future<Output = Option<String>>,
) -> Result<()> {
    let url = client
        .matrix_auth()
        .get_sso_login_url(redirect_uri, None)
        .await
        .into_anyhow()
        .context("asking the server for its sign-in page")?;
    ctx.events.send(BackendEvent::ContinueInBrowser(url));
    ctx.events
        .send(BackendEvent::Status("Continue in your browser…".into()));
    let query = tokio::select! {
        query = redirected => query,
        () = crate::cancelled(ctx) => None,
    };
    let query = query.ok_or_else(|| anyhow!("Sign-in cancelled."))?;
    let token = login_token(&query)
        .ok_or_else(|| anyhow!("The sign-in page did not hand over a sign-in."))?;
    ctx.events.send(BackendEvent::Status("Signing in…".into()));
    client
        .matrix_auth()
        .login_token(&token)
        .initial_device_display_name(DEVICE_NAME)
        .request_refresh_token()
        .await
        .into_anyhow()
        .context("finishing the sign-in")?;
    Ok(())
}

/// The `loginToken` of a redirect's query string.
fn login_token(query: &str) -> Option<String> {
    let url = matrix_sdk::reqwest::Url::parse(&format!(
        "http://localhost/?{}",
        query.trim_start_matches('?')
    ))
    .ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "loginToken")
        .map(|(_, value)| value.into_owned())
        .filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::api::client::uiaa::{AuthFlow, AuthType};

    fn info(flows: &[&[&str]], completed: &[&str]) -> UiaaInfo {
        let mut info = UiaaInfo::new(
            flows
                .iter()
                .map(|stages| AuthFlow::new(stages.iter().map(|s| AuthType::from(*s)).collect()))
                .collect(),
        );
        info.completed = completed.iter().map(|s| AuthType::from(*s)).collect();
        info.session = Some("sess".into());
        info
    }

    #[test]
    fn registration_takes_the_first_flow_it_can_finish() {
        let flows: &[&[&str]] = &[&["m.login.email.identity"], &[TOKEN, DUMMY], &[DUMMY]];
        let AuthData::Dummy(auth) = next_stage(&info(flows, &[]), None).unwrap() else {
            panic!("without a token, the dummy flow");
        };
        assert_eq!(auth.session.as_deref(), Some("sess"));
        let AuthData::RegistrationToken(auth) = next_stage(&info(flows, &[]), Some("t")).unwrap()
        else {
            panic!("with a token, the token flow first");
        };
        assert_eq!(auth.token, "t");
        assert!(matches!(
            next_stage(&info(flows, &[TOKEN]), Some("t")).unwrap(),
            AuthData::Dummy(_)
        ));
    }

    #[test]
    fn registration_says_what_it_cannot_do() {
        let token_only: &[&[&str]] = &[&[TOKEN]];
        let error = next_stage(&info(token_only, &[]), None).unwrap_err();
        assert!(error.to_string().contains("registration token"));
        let email: &[&[&str]] = &[&["m.login.email.identity"]];
        let error = next_stage(&info(email, &[]), None).unwrap_err();
        assert!(error.to_string().contains("website"));
    }

    #[test]
    fn sso_redirects_carry_a_login_token() {
        assert_eq!(
            login_token("loginToken=abc%2Bd&x=1").as_deref(),
            Some("abc+d")
        );
        assert_eq!(login_token("?error=denied"), None);
    }
}
