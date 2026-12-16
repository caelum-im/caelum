//! Signing in with the browser (OAuth 2.0, MSC3861) against a homeserver
//! that delegates sign-in to the Matrix Authentication Service.
//!
//! Live tests are ignored by default. Run against Synapse with MAS, where a user exists:
//! `CONFLUX_TEST_OAUTH_HOMESERVER=http://localhost:8018 cargo test -p conflux-matrix --test oauth -- --ignored`.
//! `CONFLUX_TEST_OAUTH_USER` and `CONFLUX_TEST_OAUTH_PASSWORD` name the user
//! (default `oidcuser` and `conflux-test-password`). The refresh test waits
//! for the access token to expire, so give MAS a short
//! `experimental.access_token_ttl`, such as 60 seconds.
//! The tests sign in several times within seconds, more than MAS's default
//! `rate_limiting.login` allows from one address: raise its `burst`.
//!
//! A cookie-keeping HTTP client plays the browser: it submits MAS's sign-in
//! and consent forms and follows the redirect back to Conflux.

// matrix-sdk's nested futures exceed the default limit.
#![recursion_limit = "256"]

use std::path::Path;
use std::time::Duration;

use async_channel::Receiver;
use conflux_core::{
    AccountHandle, AccountId, BackendCommand, BackendEvent, DeviceTrust, LoginRequest, Protocol,
    RecoveryStatus, ResetAuth, StartMode, Storage, account_channels, secret_keys,
};

const STEP: Duration = Duration::from_secs(60);

fn homeserver() -> String {
    let _ = env_logger::builder().is_test(true).try_init();
    std::env::var("CONFLUX_TEST_OAUTH_HOMESERVER")
        .expect("set CONFLUX_TEST_OAUTH_HOMESERVER to a homeserver using MAS")
}

fn user() -> (String, String) {
    (
        std::env::var("CONFLUX_TEST_OAUTH_USER").unwrap_or_else(|_| "oidcuser".into()),
        std::env::var("CONFLUX_TEST_OAUTH_PASSWORD")
            .unwrap_or_else(|_| "conflux-test-password".into()),
    )
}

/// A Conflux Matrix backend running one account.
struct Conflux {
    events: Receiver<(AccountId, BackendEvent)>,
    handle: AccountHandle,
    task: tokio::task::JoinHandle<()>,
}

impl Conflux {
    fn start(dir: &Path, account: AccountId, mode: StartMode) -> Self {
        let storage = Storage::new(dir, false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let (handle, ctx) = account_channels(account, mode, tx, storage);
        let task = tokio::spawn(conflux_matrix::run(ctx));
        Self {
            events,
            handle,
            task,
        }
    }

    fn sign_in_with_browser(dir: &Path, server: &str, user: &str) -> Self {
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Matrix,
            user: user.into(),
            server: server.into(),
            password: String::new(),
            browser: true,
            register: false,
            token: None,
        });
        Self::start(dir, AccountId::generate(Protocol::Matrix), mode)
    }

    /// Waits for the first event `want` accepts. Sign-in failures and errors
    /// fail the test unless `want` accepts them.
    async fn expect<T>(&self, what: &str, mut want: impl FnMut(&BackendEvent) -> Option<T>) -> T {
        let mut seen = Vec::new();
        let found = tokio::time::timeout(STEP, async {
            loop {
                let (_, event) = self.events.recv().await.expect("backend ended");
                if let Some(value) = want(&event) {
                    return value;
                }
                if let BackendEvent::LoginFailed(reason) | BackendEvent::Error(reason) = &event {
                    panic!("{what}: backend reported {reason:?}");
                }
                seen.push(format!("{event:?}").chars().take(300).collect::<String>());
            }
        })
        .await;
        match found {
            Ok(value) => value,
            Err(_) => panic!("timed out waiting for {what}; saw {seen:#?}"),
        }
    }

    async fn synced(&self) {
        self.expect("the room list", |e| {
            matches!(e, BackendEvent::ConversationsReset(_)).then_some(())
        })
        .await
    }

    async fn stop(self) {
        self.handle.send(BackendCommand::Shutdown);
        tokio::time::timeout(STEP, self.task)
            .await
            .expect("backend did not stop")
            .unwrap();
    }
}

#[tokio::test]
async fn invalid_or_cancelled_qr_sign_in_leaves_no_session() {
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId::generate(Protocol::Matrix);
        let app = Conflux::start(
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

/// The first POST form in `html`: its action and the names and values of
/// its hidden inputs and of its first submit button.
fn post_form(html: &str) -> Option<(String, Vec<(String, String)>)> {
    let start = html.match_indices("<form").map(|(i, _)| i).find(|&i| {
        html[i..]
            .split('>')
            .next()
            .is_some_and(|t| t.to_ascii_lowercase().contains("post"))
    })?;
    let end = html[start..].find("</form>")? + start;
    let form = &html[start..end];
    let action = attribute(form.split('>').next()?, "action").unwrap_or_default();
    let mut fields = Vec::new();
    let mut button = None;
    for (i, _) in form.match_indices('<') {
        let tag = form[i..].split('>').next().unwrap_or_default();
        let (Some(name), value) = (attribute(tag, "name"), attribute(tag, "value")) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if tag.starts_with("<input") && attribute(tag, "type").as_deref() == Some("hidden") {
            fields.push((name, value.unwrap_or_default()));
        } else if tag.starts_with("<button") && button.is_none() {
            button = Some((name, value.unwrap_or_default()));
        }
    }
    fields.extend(button);
    Some((action, fields))
}

/// Signs in on the MAS pages at `url` and consents, as a user would in the
/// browser, until the redirect reaches Conflux on 127.0.0.1.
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
            assert!(response.status().is_success(), "Conflux answered {at}");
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
    panic!("the sign-in did not get back to Conflux");
}

/// The page Conflux asks the UI to open.
async fn browser_page(conflux: &Conflux) -> String {
    conflux
        .expect("the sign-in page", |e| match e {
            BackendEvent::ContinueInBrowser(url) => Some(url.clone()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_OAUTH_HOMESERVER"]
async fn sign_in_with_the_browser_refresh_restore_and_log_out() {
    let hs = homeserver();
    let (user, password) = user();
    let dir = tempfile::tempdir().unwrap();

    // Only the homeserver is given; the server's page asks who signs in.
    let conflux = Conflux::sign_in_with_browser(dir.path(), &hs, "");
    let url = browser_page(&conflux).await;
    assert!(url.contains("client_id="), "{url}");
    sign_in_on_the_web(&url, &user, &password).await;
    let user_id = conflux
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
            _ => None,
        })
        .await;
    assert!(user_id.starts_with(&format!("@{user}:")), "{user_id}");
    conflux.synced().await;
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

    // Outlive the access token: syncing refreshes it, and the new tokens are
    // saved, as the old refresh token is spent.
    let ttl: u64 = std::env::var("CONFLUX_TEST_OAUTH_TOKEN_TTL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    tokio::time::sleep(Duration::from_secs(ttl + 15)).await;
    assert_ne!(saved(), first, "the refreshed tokens were not saved");
    conflux.stop().await;
    let restored = Conflux::start(dir.path(), account.id.clone(), StartMode::Restore);
    restored
        .expect("restored", |e| match e {
            BackendEvent::LoggedIn { user_id: u } if *u == user_id => Some(()),
            _ => None,
        })
        .await;
    restored.synced().await;

    restored.handle.send(BackendCommand::Logout);
    restored
        .expect("signed out", |e| {
            matches!(e, BackendEvent::LoggedOut).then_some(())
        })
        .await;
    assert!(storage.load_accounts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_OAUTH_HOMESERVER"]
async fn a_full_user_id_is_passed_as_a_hint_and_cancelling_stops() {
    let hs = homeserver();
    let dir = tempfile::tempdir().unwrap();
    let conflux = Conflux::sign_in_with_browser(dir.path(), &hs, "@someone:localhost");
    let url = browser_page(&conflux).await;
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
    let Conflux {
        events,
        handle,
        task,
    } = conflux;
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
/// the user to approve that on its account page, and Conflux carries on
/// once they have.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_OAUTH_HOMESERVER"]
async fn resetting_the_encryption_is_approved_in_the_browser() {
    let hs = homeserver();
    let (user, password) = user();
    // A first device gives the account an encryption identity, if it has
    // none yet, so the next one starts unverified.
    let first_dir = tempfile::tempdir().unwrap();
    let first = signed_in(first_dir.path(), &hs, &user, &password).await;
    log_out(first).await;

    let dir = tempfile::tempdir().unwrap();
    let conflux = signed_in(dir.path(), &hs, &user, &password).await;
    conflux
        .expect("an unverified device", |e| match e {
            BackendEvent::Encryption(s) if s.device == DeviceTrust::Unverified => Some(()),
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::ResetRecovery { password: None });
    let url = conflux
        .expect("the approval page", |e| match e {
            BackendEvent::ResetNeeds(ResetAuth::Approve(url)) => Some(url.clone()),
            BackendEvent::ResetNeeds(other) => panic!("asked for {other:?}"),
            BackendEvent::RecoveryFailed(reason) => panic!("resetting: {reason}"),
            _ => None,
        })
        .await;
    approve_on_the_web(&url, &user, &password).await;
    conflux
        .expect("a new recovery key", |e| match e {
            BackendEvent::RecoveryKey(_) => Some(()),
            BackendEvent::RecoveryFailed(reason) => panic!("resetting: {reason}"),
            _ => None,
        })
        .await;
    conflux
        .expect("this device verified", |e| match e {
            BackendEvent::Encryption(s)
                if s.device == DeviceTrust::Verified && s.recovery == RecoveryStatus::Enabled =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    log_out(conflux).await;
}

/// Signs `user` in with the browser in `dir`, once the room list is synced.
async fn signed_in(dir: &Path, hs: &str, user: &str, password: &str) -> Conflux {
    let conflux = Conflux::sign_in_with_browser(dir, hs, "");
    let url = browser_page(&conflux).await;
    sign_in_on_the_web(&url, user, password).await;
    conflux.synced().await;
    conflux
}

async fn log_out(conflux: Conflux) {
    conflux.handle.send(BackendCommand::Logout);
    conflux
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
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn a_server_without_oauth_says_to_use_a_password() {
    let _ = env_logger::builder().is_test(true).try_init();
    let hs = std::env::var("CONFLUX_TEST_HOMESERVER")
        .expect("set CONFLUX_TEST_HOMESERVER to a homeserver without MAS");
    let dir = tempfile::tempdir().unwrap();
    let conflux = Conflux::sign_in_with_browser(dir.path(), &hs, "");
    let reason = conflux
        .expect("the refusal", |e| match e {
            BackendEvent::LoginFailed(reason) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(reason.contains("password"), "{reason}");
}
