// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Signing in with the browser (OAuth 2.0, MSC3861) against a homeserver
//! that delegates sign-in to the Matrix Authentication Service.
//!
//! Live tests are ignored by default. Run against Synapse with MAS, where a user exists:
//! `CAELUM_TEST_OAUTH_HOMESERVER=http://localhost:8018 cargo test -p caelum-matrix --test oauth -- --ignored`.
//! `CAELUM_TEST_OAUTH_USER` and `CAELUM_TEST_OAUTH_PASSWORD` name the user
//! (default `oidcuser` and `anemo-test-password`). The refresh test waits
//! for the access token to expire, so give MAS a short
//! `experimental.access_token_ttl`, such as 60 seconds.
//! Synapse needs `experimental_features: {msc4108_enabled: true}` for
//! signing in other devices with a QR code.
//! The tests sign in several times within seconds, more than MAS's default
//! `rate_limiting.login` allows from one address: raise its `burst`.
//!
//! A cookie-keeping HTTP client plays the browser: it submits MAS's sign-in
//! and consent forms and follows the redirect back to Anemo.

// matrix-sdk's nested futures exceed the default limit.
#![recursion_limit = "256"]

mod common;

use std::path::Path;
use std::time::Duration;

use caelum_core::{
    AccountId, BackendCommand, BackendEvent, DeviceTrust, EncryptionCommand, EncryptionEvent,
    GrantAction, LoginGrant, LoginRequest, Protocol, RecoveryStatus, ResetAuth, RoomEvent,
    SignInQr, StartMode, Storage, secret_keys,
};

use common::{Anemo, STEP, login, read_qr};

/// Held by the tests that reset the encryption of the one user they share.
static IDENTITY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn homeserver() -> String {
    let _ = env_logger::builder().is_test(true).try_init();
    std::env::var("CAELUM_TEST_OAUTH_HOMESERVER")
        .expect("set CAELUM_TEST_OAUTH_HOMESERVER to a homeserver using MAS")
}

fn user() -> (String, String) {
    (
        std::env::var("CAELUM_TEST_OAUTH_USER").unwrap_or_else(|_| "oidcuser".into()),
        std::env::var("CAELUM_TEST_OAUTH_PASSWORD")
            .unwrap_or_else(|_| "anemo-test-password".into()),
    )
}

fn start(dir: &Path, account: AccountId, mode: StartMode) -> Anemo {
    Anemo::start(dir, account, mode, false)
}

fn sign_in(dir: &Path, request: LoginRequest) -> Anemo {
    let account = AccountId::generate(Protocol::Matrix);
    start(dir, account, StartMode::Login(request))
}

fn sign_in_with_browser(dir: &Path, server: &str, user: &str) -> Anemo {
    let browser = true;
    sign_in(
        dir,
        LoginRequest {
            browser,
            ..login(server, user)
        },
    )
}

fn sign_in_with_code(dir: &Path, server: &str) -> Anemo {
    let code = true;
    sign_in(
        dir,
        LoginRequest {
            code,
            ..login(server, "")
        },
    )
}

async fn synced(anemo: &Anemo) {
    anemo
        .expect("the room list", |e| {
            matches!(e, BackendEvent::Room(RoomEvent::ConversationsReset(_))).then_some(())
        })
        .await
}

#[tokio::test]
async fn invalid_or_cancelled_qr_sign_in_leaves_no_session() {
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId::generate(Protocol::Matrix);
        let app = start(
            dir.path(),
            id.clone(),
            StartMode::QrLogin(b"not a code".to_vec()),
        );
        if cancel {
            app.handle.send(BackendCommand::Shutdown);
        }
        let reason = app
            .expect("QR sign-in failure", |e| match e {
                BackendEvent::LoginFailed(reason) => Some(reason.clone()),
                _ => None,
            })
            .await;
        assert_eq!(reason.contains("cancelled"), cancel, "{reason}");
        assert!(!reason.contains("not a code"));
        app.task.await.unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        assert!(storage.load_accounts().is_empty());
        assert!(storage.secret(&id, secret_keys::MATRIX_SESSION).is_none());
    }
}

/// The value of attribute `name` in the tag `tag`, unescaped.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=\"");
    let at = tag
        .match_indices(&pattern)
        .map(|(i, _)| i)
        .find(|&i| tag[..i].ends_with(char::is_whitespace))?
        + pattern.len();
    let end = tag[at..].find('"')? + at;
    Some(
        tag[at..end]
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .replace("&#x2F;", "/")
            .replace("&#x3D;", "="),
    )
}

/// A form to submit: its action and the names and values of its hidden
/// inputs, then its named submit buttons.
type Form = (String, Vec<(String, String)>, Vec<(String, String)>);

/// The POST forms in `html`.
fn post_forms(html: &str) -> Vec<Form> {
    let mut forms = Vec::new();
    for (start, _) in html.match_indices("<form") {
        let open = html[start..].split('>').next().unwrap_or_default();
        if !open.to_ascii_lowercase().contains("post") {
            continue;
        }
        let Some(end) = html[start..].find("</form>").map(|end| end + start) else {
            continue;
        };
        let form = &html[start..end];
        let action = attribute(open, "action").unwrap_or_default();
        let (mut fields, mut buttons) = (Vec::new(), Vec::new());
        for (i, _) in form.match_indices('<') {
            let tag = form[i..].split('>').next().unwrap_or_default();
            let (Some(name), value) = (attribute(tag, "name"), attribute(tag, "value")) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let value = value.unwrap_or_default();
            if tag.starts_with("<input") && attribute(tag, "type").as_deref() == Some("hidden") {
                fields.push((name, value));
            } else if tag.starts_with("<button") {
                buttons.push((name, value));
            }
        }
        forms.push((action, fields, buttons));
    }
    forms
}

/// The first POST form in `html`: its action and the names and values of
/// its hidden inputs and of its first submit button.
fn post_form(html: &str) -> Option<(String, Vec<(String, String)>)> {
    let (action, mut fields, buttons) = post_forms(html).into_iter().next()?;
    fields.extend(buttons.into_iter().next());
    Some((action, fields))
}

/// Signs in on the MAS pages at `url` and consents, as a user would in the
/// browser, until the redirect reaches Anemo on 127.0.0.1.
async fn sign_in_on_the_web(url: &str, user: &str, password: &str) {
    let browser = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let mut response = browser.get(url).send().await.unwrap();
    let mut signed_in = false;
    for _ in 0..6 {
        let at = response.url().clone();
        if at.host_str() == Some("127.0.0.1") {
            assert!(response.status().is_success(), "Anemo answered {at}");
            return;
        }
        let html = response.text().await.unwrap();
        let (action, mut fields) = post_form(&html)
            .unwrap_or_else(|| panic!("no form at {at}:\n{}", &html[..html.len().min(4000)]));
        if !signed_in && html.contains("name=\"password\"") {
            fields.push(("username".into(), user.into()));
            fields.push(("password".into(), password.into()));
            signed_in = true;
        }
        let target = at.join(&action).unwrap();
        response = browser.post(target).form(&fields).send().await.unwrap();
    }
    panic!("the sign-in did not get back to Anemo");
}

/// Enters `code` on the sign-in service's page at `url`, as the user does
/// on another device, signs in on the way, and allows the new device or
/// declines it.
async fn enter_code_on_the_web(url: &str, code: &str, user: &str, password: &str, allow: bool) {
    let browser = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let mut response = browser.get(url).send().await.unwrap();
    let answer = if allow { "consent" } else { "reject" };
    let (mut entered, mut signed_in) = (false, false);
    for _ in 0..4 {
        let at = response.url().clone();
        let html = response.text().await.unwrap();
        let mut fields;
        let action;
        if !entered && html.contains("name=\"code\"") {
            (action, fields) = post_form(&html).expect("the code form");
            fields.push(("code".into(), code.into()));
            entered = true;
        } else if !signed_in && html.contains("name=\"password\"") {
            (action, fields) = post_form(&html).expect("the sign-in form");
            fields.push(("username".into(), user.into()));
            fields.push(("password".into(), password.into()));
            signed_in = true;
        } else if let Some((to, hidden, buttons)) = post_forms(&html)
            .into_iter()
            .find(|(_, _, buttons)| buttons.iter().any(|(_, value)| value == answer))
        {
            (action, fields) = (to, hidden);
            fields.extend(buttons.into_iter().filter(|(_, value)| value == answer));
            // MAS asks to confirm that the device is the user's own.
            if allow && html.contains("name=\"confirm_device\"") {
                fields.push(("confirm_device".into(), "on".into()));
            }
            let response = browser
                .post(at.join(&action).unwrap())
                .form(&fields)
                .send()
                .await
                .unwrap();
            assert!(
                response.status().is_success(),
                "{} at {}",
                response.status(),
                response.url()
            );
            return;
        } else {
            panic!(
                "no {answer} form at {at}:\n{}",
                &html[..html.len().min(4000)]
            );
        }
        response = browser
            .post(at.join(&action).unwrap())
            .form(&fields)
            .send()
            .await
            .unwrap();
    }
    panic!("the code was not taken");
}

/// The page Anemo asks the UI to open.
async fn browser_page(anemo: &Anemo) -> String {
    anemo
        .expect("the sign-in page", |e| match e {
            BackendEvent::ContinueInBrowser(url) => Some(url.clone()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_OAUTH_HOMESERVER"]
async fn sign_in_with_the_browser_refresh_restore_and_log_out() {
    let hs = homeserver();
    let (user, password) = user();
    let dir = tempfile::tempdir().unwrap();

    // Only the homeserver is given; the server's page asks who signs in.
    let anemo = sign_in_with_browser(dir.path(), &hs, "");
    let url = browser_page(&anemo).await;
    assert!(url.contains("client_id="), "{url}");
    sign_in_on_the_web(&url, &user, &password).await;
    let user_id = anemo
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
            _ => None,
        })
        .await;
    assert!(user_id.starts_with(&format!("@{user}:")), "{user_id}");
    synced(&anemo).await;
    let storage = Storage::new(dir.path(), false).unwrap();
    let account = storage.load_accounts().pop().expect("the saved account");
    assert_eq!(account.user_id, user_id);
    let saved = || {
        let json = storage
            .secret(&account.id, secret_keys::MATRIX_SESSION)
            .expect("the saved session");
        let session: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            session["client_id"].is_string(),
            "an OAuth session: {session}"
        );
        session["refresh_token"].as_str().unwrap().to_owned()
    };
    let first = saved();

    // Outlive the access token, and a sync request waiting since before it ran
    // out: syncing refreshes it, and the new tokens are saved, as the old
    // refresh token is spent.
    let ttl: u64 = std::env::var("CAELUM_TEST_OAUTH_TOKEN_TTL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    tokio::time::sleep(Duration::from_secs(ttl + 35)).await;
    assert_ne!(saved(), first, "the refreshed tokens were not saved");
    anemo.stop().await;
    let restored = start(dir.path(), account.id.clone(), StartMode::Restore);
    restored
        .expect("restored", |e| match e {
            BackendEvent::LoggedIn { user_id: u } if *u == user_id => Some(()),
            _ => None,
        })
        .await;
    synced(&restored).await;

    restored.handle.send(BackendCommand::Logout);
    restored
        .expect("signed out", |e| {
            matches!(e, BackendEvent::LoggedOut).then_some(())
        })
        .await;
    assert!(storage.load_accounts().is_empty());
}

/// Another device approves this one: the user opens the page there,
/// enters the code shown here, signs in and allows the sign-in, or declines
/// it, or gives up here.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_OAUTH_HOMESERVER"]
async fn sign_in_with_a_code_entered_on_another_device() {
    let hs = homeserver();
    let (user, password) = user();
    for outcome in ["declined", "cancelled", "allowed"] {
        let dir = tempfile::tempdir().unwrap();
        let anemo = sign_in_with_code(dir.path(), &hs);
        let code = anemo
            .expect("the code", |e| match e {
                BackendEvent::SignInCode(code) => Some(code.clone()),
                _ => None,
            })
            .await;
        assert!(
            !code.code.is_empty() && code.url.starts_with("http"),
            "{code:?}"
        );
        match outcome {
            "cancelled" => anemo.handle.send(BackendCommand::Shutdown),
            _ => {
                enter_code_on_the_web(
                    &code.url,
                    &code.code,
                    &user,
                    &password,
                    outcome == "allowed",
                )
                .await
            }
        }
        let storage = Storage::new(dir.path(), false).unwrap();
        if outcome != "allowed" {
            let reason = anemo
                .expect("the refusal", |e| match e {
                    BackendEvent::LoginFailed(reason) => Some(reason.clone()),
                    _ => None,
                })
                .await;
            assert!(reason.contains(outcome), "{outcome}: {reason}");
            anemo.task.await.unwrap();
            assert!(storage.load_accounts().is_empty());
            continue;
        }
        let user_id = anemo
            .expect("signed in", |e| match e {
                BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
                _ => None,
            })
            .await;
        assert!(user_id.starts_with(&format!("@{user}:")), "{user_id}");
        // With MAS and the homeserver's secure channel, this device can show
        // a code that signs in another one.
        let (mut synced, mut can_grant) = (false, false);
        anemo
            .expect("the room list and the offer to sign in others", |e| {
                synced |= matches!(e, BackendEvent::Room(RoomEvent::ConversationsReset(_)));
                can_grant |= matches!(
                    e,
                    BackendEvent::Encryption(EncryptionEvent::CanGrantLogin(_))
                );
                (synced && can_grant).then_some(())
            })
            .await;
        let account = storage.load_accounts().pop().expect("the saved account");
        let session = storage
            .secret(&account.id, secret_keys::MATRIX_SESSION)
            .expect("the saved session");
        assert!(session.contains("client_id"), "an OAuth session");
        log_out(anemo).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_OAUTH_HOMESERVER"]
async fn a_full_user_id_is_passed_as_a_hint_and_cancelling_stops() {
    let hs = homeserver();
    let dir = tempfile::tempdir().unwrap();
    let anemo = sign_in_with_browser(dir.path(), &hs, "@someone:localhost");
    let url = browser_page(&anemo).await;
    let page = reqwest::Url::parse(&url).unwrap();
    let (_, redirect) = page
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .unwrap();
    let callback = reqwest::Url::parse(&redirect).unwrap();
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    assert!(callback.port().is_some(), "browser needs the listener port");
    assert!(
        url.contains("login_hint=mxid%3A%40someone%3Alocalhost"),
        "{url}"
    );

    // The user gives up: the UI drops the account.
    let Anemo {
        events,
        handle,
        task,
    } = anemo;
    drop(handle);
    let failed = tokio::time::timeout(STEP, async {
        loop {
            match events.recv().await {
                Ok((_, BackendEvent::LoginFailed(reason))) => return reason,
                Ok(_) => {}
                Err(_) => panic!("ended without a reason"),
            }
        }
    })
    .await
    .expect("still waiting for the browser");
    assert!(failed.contains("cancelled"), "{failed}");
    task.await.unwrap();
}

/// A device without the recovery key resets the encryption. The server asks
/// the user to approve that on its account page, and Anemo carries on
/// once they have.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_OAUTH_HOMESERVER"]
async fn resetting_the_encryption_is_approved_in_the_browser() {
    let _alone = IDENTITY.lock().await;
    let hs = homeserver();
    let (user, password) = user();
    let dir = tempfile::tempdir().unwrap();
    let anemo = unverified(dir.path(), &hs, &user, &password).await;
    reset_encryption(&anemo, &user, &password).await;
    log_out(anemo).await;
}

/// Signs `user` in on a device in `dir` that is not verified, as the account
/// has an encryption identity from another. The server lets the first one be
/// uploaded without approval, so a reset before that would not ask for any.
async fn unverified(dir: &Path, hs: &str, user: &str, password: &str) -> Anemo {
    let first_dir = tempfile::tempdir().unwrap();
    // Verified if it made the identity, unverified if there was one.
    let first = signed_in_once(first_dir.path(), hs, user, password, |trust| {
        trust != DeviceTrust::Unknown
    })
    .await;
    log_out(first).await;
    signed_in_once(dir, hs, user, password, |trust| {
        trust == DeviceTrust::Unverified
    })
    .await
}

/// Signs `user` in with the browser in `dir`, once the room list is synced
/// and the device's trust is as `wanted`, whichever comes first.
async fn signed_in_once(
    dir: &Path,
    hs: &str,
    user: &str,
    password: &str,
    wanted: impl Fn(DeviceTrust) -> bool,
) -> Anemo {
    let anemo = sign_in_with_browser(dir, hs, "");
    let url = browser_page(&anemo).await;
    sign_in_on_the_web(&url, user, password).await;
    let (mut synced, mut trusted) = (false, false);
    anemo
        .expect("the room list and the device's trust", |e| {
            match e {
                BackendEvent::Room(RoomEvent::ConversationsReset(_)) => synced = true,
                BackendEvent::Encryption(EncryptionEvent::Encryption(s)) => {
                    trusted = wanted(s.device)
                }
                _ => {}
            }
            (synced && trusted).then_some(())
        })
        .await;
    anemo
}

/// Resets the encryption, allowing it on the account page.
async fn reset_encryption(anemo: &Anemo, user: &str, password: &str) {
    anemo.handle.send(EncryptionCommand::ResetRecovery {
        password: None,
        passphrase: None,
    });
    let url = anemo
        .expect("the approval page", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(ResetAuth::Approve(url))) => {
                Some(url.clone())
            }
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(other)) => {
                panic!("asked for {other:?}")
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("resetting: {reason}")
            }
            _ => None,
        })
        .await;
    approve_on_the_web(&url, user, password).await;
    anemo
        .expect("a new recovery key", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(_)) => Some(()),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("resetting: {reason}")
            }
            _ => None,
        })
        .await;
    anemo
        .expect("this device verified", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Encryption(s))
                if s.device == DeviceTrust::Verified && s.recovery == RecoveryStatus::Enabled =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
}

/// A device that is signed in signs in another with a QR code, which either
/// of them shows, and passes on the encryption keys.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_OAUTH_HOMESERVER"]
async fn a_qr_code_on_either_device_signs_in_the_new_one() {
    let _alone = IDENTITY.lock().await;
    let hs = homeserver();
    let (user, password) = user();
    let dir = tempfile::tempdir().unwrap();
    let old = unverified(dir.path(), &hs, &user, &password).await;
    reset_encryption(&old, &user, &password).await;

    // The new device shows the code, and asks for the digits.
    for right_digits in [false, true] {
        let new_dir = tempfile::tempdir().unwrap();
        let new = sign_in(
            new_dir.path(),
            LoginRequest {
                qr: true,
                ..login(&hs, "")
            },
        );
        let code = new
            .expect("the new device's code", |e| match e {
                BackendEvent::SignInQr(SignInQr::Show { width, modules }) => {
                    Some(read_qr(*width, modules))
                }
                _ => None,
            })
            .await;
        old.handle
            .send(EncryptionCommand::GrantLogin(GrantAction::Scanned(code)));
        let digits = grant_step(&old, "the digits", |stage| match stage {
            LoginGrant::Digits(digits) => Some(*digits),
            _ => None,
        })
        .await;
        new.expect("the digits asked for", |e| {
            matches!(e, BackendEvent::SignInQr(SignInQr::EnterDigits)).then_some(())
        })
        .await;
        if !right_digits {
            new.handle
                .send(BackendCommand::SignInDigits((digits + 1) % 100));
            let reason = new
                .expect("the wrong digits refused", |e| match e {
                    BackendEvent::LoginFailed(reason) => Some(reason.clone()),
                    _ => None,
                })
                .await;
            assert!(reason.contains("digits"), "{reason}");
            old.handle
                .send(EncryptionCommand::GrantLogin(GrantAction::Cancel));
            continue;
        }
        new.handle.send(BackendCommand::SignInDigits(digits));
        allow_new_device(&old, &new, &user, &password).await;
        verified(&new).await;
        log_out(new).await;
    }

    // The old device shows it, and asks for the digits.
    old.handle
        .send(EncryptionCommand::GrantLogin(GrantAction::Start));
    let code = grant_step(&old, "the old device's code", |stage| match stage {
        LoginGrant::Show { width, modules } => Some(read_qr(*width, modules)),
        _ => None,
    })
    .await;
    let new_dir = tempfile::tempdir().unwrap();
    let account = AccountId::generate(Protocol::Matrix);
    let new = start(new_dir.path(), account, StartMode::QrLogin(code));
    let digits = new
        .expect("the digits", |e| match e {
            BackendEvent::Status(text) => text
                .strip_prefix("Enter ")
                .and_then(|text| text.get(..2)?.parse().ok()),
            _ => None,
        })
        .await;
    grant_step(&old, "the digits asked for", |stage| {
        (*stage == LoginGrant::EnterCode).then_some(())
    })
    .await;
    old.handle
        .send(EncryptionCommand::GrantLogin(GrantAction::Check(digits)));
    allow_new_device(&old, &new, &user, &password).await;
    verified(&new).await;
    log_out(new).await;
    log_out(old).await;
}

async fn grant_step<T>(
    anemo: &Anemo,
    what: &str,
    mut want: impl FnMut(&LoginGrant) -> Option<T>,
) -> T {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Encryption(EncryptionEvent::LoginGrant(LoginGrant::Failed(reason))) => {
                panic!("{what}: {reason}")
            }
            BackendEvent::Encryption(EncryptionEvent::LoginGrant(stage)) => want(stage),
            _ => None,
        })
        .await
}

/// Allows the new device on the page `old` opens, and waits until it is
/// signed in.
async fn allow_new_device(old: &Anemo, new: &Anemo, user: &str, password: &str) {
    let url = grant_step(old, "the approval page", |stage| match stage {
        LoginGrant::Approve(url) => Some(url.clone()),
        _ => None,
    })
    .await;
    let code = new
        .expect("the code for the page", |e| match e {
            BackendEvent::Status(text) => text
                .split_once("it is ")
                .map(|(_, code)| code.trim_end_matches('.').to_owned()),
            _ => None,
        })
        .await;
    enter_code_on_the_web(&url, &code, user, password, true).await;
    old.handle
        .send(EncryptionCommand::GrantLogin(GrantAction::Approved));
    grant_step(old, "the new device signed in", |stage| {
        (*stage == LoginGrant::Done).then_some(())
    })
    .await;
}

async fn verified(anemo: &Anemo) {
    anemo
        .expect("the encryption keys passed on", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Encryption(s))
                if s.device == DeviceTrust::Verified =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
}

async fn log_out(anemo: Anemo) {
    anemo.handle.send(BackendCommand::Logout);
    anemo
        .expect("signed out", |e| {
            matches!(e, BackendEvent::LoggedOut).then_some(())
        })
        .await;
}

/// Opens the account page at `url`, signing in on the way, and allows the
/// reset as the page's button does: through MAS's GraphQL API, with the
/// browser's session.
async fn approve_on_the_web(url: &str, user: &str, password: &str) {
    let browser = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let mut response = browser.get(url).send().await.unwrap();
    for _ in 0..4 {
        let at = response.url().clone();
        let html = response.text().await.unwrap();
        let Some((action, mut fields)) = post_form(&html) else {
            break;
        };
        if html.contains("name=\"password\"") {
            fields.push(("username".into(), user.into()));
            fields.push(("password".into(), password.into()));
        }
        response = browser
            .post(at.join(&action).unwrap())
            .form(&fields)
            .send()
            .await
            .unwrap();
    }
    let graphql = reqwest::Url::parse(url).unwrap().join("/graphql").unwrap();
    let ask = |body: serde_json::Value| {
        let request = browser.post(graphql.clone()).json(&body);
        async move {
            let answer: serde_json::Value = request.send().await.unwrap().json().await.unwrap();
            assert!(answer["errors"].is_null(), "{answer}");
            answer
        }
    };
    let viewer = ask(serde_json::json!({
        "query": "query { viewer { __typename ... on User { id } } }"
    }))
    .await;
    let id = viewer["data"]["viewer"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("not signed in on the account page: {viewer}"))
        .to_owned();
    ask(serde_json::json!({
        "query": "mutation ($id: ID!) { allowUserCrossSigningReset(input: { userId: $id }) { user { id } } }",
        "variables": { "id": id },
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_server_without_oauth_says_to_use_a_password() {
    let _ = env_logger::builder().is_test(true).try_init();
    let hs = std::env::var("CAELUM_TEST_HOMESERVER")
        .expect("set CAELUM_TEST_HOMESERVER to a homeserver without MAS");
    for code in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let request = LoginRequest {
            browser: !code,
            code,
            ..login(&hs, "")
        };
        let anemo = sign_in(dir.path(), request);
        let reason = anemo
            .expect("the refusal", |e| match e {
                BackendEvent::LoginFailed(reason) => Some(reason.clone()),
                _ => None,
            })
            .await;
        assert!(reason.contains("password"), "{reason}");
    }
}
