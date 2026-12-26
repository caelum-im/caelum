// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Recovery, device verification, history, reactions, replies, threads,
//! typing, read receipts, invitations, requests to join, direct chats, room
//! list previews, files and their thumbnails, forwarding and notifications
//! against a real homeserver.
//!
//! These tests need a homeserver with open registration, so they are ignored
//! by default. Run them against one with
//! `CAELUM_TEST_HOMESERVER=http://localhost:8008 cargo test -p caelum-matrix --test e2ee -- --ignored`.
//! A plain matrix-sdk client plays the user's other device.

// matrix-sdk's nested futures exceed the default limit.
#![recursion_limit = "256"]

mod common;

use std::collections::HashMap;
use std::time::Duration;

use caelum_core::{
    AccountCommand, AccountEvent, AccountId, Alert, AttachmentKind, BackendCommand, BackendEvent,
    ConversationCommand, ConversationId, DeviceTrust, EncryptionCommand, EncryptionEvent,
    IdentityChange, IdentityTrust, ImagePack, LoginRequest, MediaCommand, MediaEvent, Message,
    MessageCommand, MessageKind, MessageState, Notification, NotifyAbout, NotifyDefaults,
    NotifyLevel, PackChange, Protocol, PushEndpoint, Reaction, RecoveryStatus, ResetAuth,
    RoomCommand, RoomEvent, StartMode, ThreadCommand, TimelineEvent, VerificationPeer,
    VerificationStage,
};
use common::{STEP, login, read_qr};
use futures_util::StreamExt as _;
use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::encryption::CrossSigningResetAuthType;
use matrix_sdk::encryption::EncryptionSettings;
use matrix_sdk::encryption::verification::{
    QrVerificationData, QrVerificationState, SasState, SasVerification, VerificationRequest,
    VerificationRequestState,
};
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::api::client::account::register;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::api::client::room::create_room;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, Dummy};
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::receipt::ReceiptThread;
use matrix_sdk::ruma::events::relation::Thread;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, RoomMessageEventContent};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use tokio::sync::mpsc;

const PASSWORD: &str = "anemo-test-password";

fn homeserver() -> String {
    let _ = env_logger::builder().is_test(true).try_init();
    std::env::var("CAELUM_TEST_HOMESERVER")
        .expect("set CAELUM_TEST_HOMESERVER to a homeserver with open registration")
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}{nanos:x}")
}

async fn register(hs: &str, user: &str) {
    let client = Client::builder().homeserver_url(hs).build().await.unwrap();
    let mut request = register::v3::Request::new();
    request.username = Some(user.into());
    request.password = Some(PASSWORD.into());
    request.auth = Some(AuthData::Dummy(Dummy::new()));
    request.inhibit_login = true;
    client.matrix_auth().register(request).await.unwrap();
}

/// The user's other client: signed in, syncing, and forwarding the
/// verification requests it receives.
struct OtherDevice {
    client: Client,
    requests: mpsc::UnboundedReceiver<VerificationRequest>,
}

impl OtherDevice {
    async fn sign_in(hs: &str, user: &str) -> Self {
        let client = Client::builder()
            .homeserver_url(hs)
            .with_encryption_settings(EncryptionSettings {
                auto_enable_cross_signing: true,
                ..Default::default()
            })
            .build()
            .await
            .unwrap();
        client
            .matrix_auth()
            .login_username(user, PASSWORD)
            .initial_device_display_name("Other device")
            .await
            .unwrap();
        client
            .encryption()
            .wait_for_e2ee_initialization_tasks()
            .await;
        let (tx, requests) = mpsc::unbounded_channel();
        client.add_event_handler(
            move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let tx = tx.clone();
                async move {
                    if let Some(request) = client
                        .encryption()
                        .get_verification_request(&event.sender, &event.content.transaction_id)
                        .await
                    {
                        let _ = tx.send(request);
                    }
                }
            },
        );
        let syncing = client.clone();
        tokio::spawn(async move {
            let _ = syncing.sync(SyncSettings::default()).await;
        });
        Self { client, requests }
    }
}

/// Plays the other device's side of an emoji verification and returns the
/// emojis it showed. With `starts` it starts the emoji exchange as soon as the
/// request is ready, whichever side sent it; without, it waits for Anemo
/// to start, like a client waiting for its user to pick a method.
async fn other_side(request: VerificationRequest, starts: bool) -> Vec<String> {
    // The request can report `Done` before the emoji loop sees it, so the
    // emojis are kept outside that loop.
    let emojis = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut changes = request.changes();
    let mut state = request.state();
    loop {
        log::debug!("other device request: {state:?}");
        match state {
            VerificationRequestState::Requested { .. } => request.accept().await.unwrap(),
            VerificationRequestState::Ready { .. } if starts => {
                request.start_sas().await.unwrap();
            }
            VerificationRequestState::Transitioned { verification, .. } => {
                let sas = verification.sas().expect("emoji verification");
                // A simultaneous start replaces the exchange; follow the new one.
                tokio::select! {
                    () = other_side_sas(sas, emojis.clone()) => return emojis.lock().unwrap().clone(),
                    next = changes.next() => {
                        state = next.expect("request changes");
                        continue;
                    }
                }
            }
            VerificationRequestState::Done if !emojis.lock().unwrap().is_empty() => {
                return emojis.lock().unwrap().clone();
            }
            VerificationRequestState::Done | VerificationRequestState::Cancelled(_) => {
                panic!("request ended early: {state:?}")
            }
            _ => {}
        }
        state = changes.next().await.expect("request changes");
    }
}

async fn other_side_sas(
    sas: SasVerification,
    emojis: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    let mut changes = sas.changes();
    let mut state = sas.state();
    loop {
        log::debug!("other device sas: {state:?}");
        match state {
            SasState::Started { .. } => sas.accept().await.unwrap(),
            SasState::KeysExchanged { .. } => {
                *emojis.lock().unwrap() = sas
                    .emoji()
                    .expect("emojis")
                    .iter()
                    .map(|e| e.symbol.to_owned())
                    .collect();
                sas.confirm().await.unwrap();
            }
            SasState::Done { .. } => return,
            SasState::Cancelled(info) => panic!("emoji verification cancelled: {info:?}"),
            _ => {}
        }
        state = changes.next().await.expect("sas changes");
    }
}

/// A backend running one account in a temporary data dir.
struct Anemo {
    backend: common::Anemo,
    dir: tempfile::TempDir,
}

impl std::ops::Deref for Anemo {
    type Target = common::Anemo;

    fn deref(&self) -> &common::Anemo {
        &self.backend
    }
}

impl Anemo {
    fn sign_in(hs: &str, user: &str) -> Self {
        Self::sign_in_as(login(hs, user), false)
    }

    /// Signs in on a device with a camera, which can scan QR codes.
    fn sign_in_with_camera(hs: &str, user: &str) -> Self {
        Self::sign_in_as(login(hs, user), true)
    }

    /// Creates `user`'s account on `hs` from Anemo's sign-in form.
    fn register_new(hs: &str, user: &str) -> Self {
        let register = true;
        Self::sign_in_as(
            LoginRequest {
                register,
                ..login(hs, user)
            },
            false,
        )
    }

    fn sign_in_as(request: LoginRequest, can_scan_qr: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mode = StartMode::Login(LoginRequest {
            password: PASSWORD.into(),
            ..request
        });
        let account = AccountId::generate(Protocol::Matrix);
        let backend = common::Anemo::start(dir.path(), account, mode, can_scan_qr);
        Self { backend, dir }
    }

    async fn expect_trust(&self, device: DeviceTrust, recovery: RecoveryStatus) {
        self.expect(&format!("{device:?} / {recovery:?}"), |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Encryption(s))
                if s.device == device && s.recovery == recovery =>
            {
                Some(())
            }
            _ => None,
        })
        .await
    }

    async fn stage(
        &self,
        what: &str,
        want: impl Fn(&VerificationStage) -> bool,
    ) -> VerificationStage {
        self.expect(what, |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Verification(stage)) if want(stage) => {
                Some(stage.clone())
            }
            BackendEvent::Encryption(EncryptionEvent::Verification(
                VerificationStage::Cancelled(reason),
            )) => {
                panic!("{what}: verification cancelled: {reason}")
            }
            _ => None,
        })
        .await
    }

    async fn stop(self) {
        self.backend.stop().await;
    }

    /// Stops the backend but keeps its data, to start it again with
    /// [`Anemo::restore`].
    async fn stop_keeping_data(self) -> (tempfile::TempDir, AccountId) {
        let account = self.handle.account.clone();
        self.backend.stop().await;
        (self.dir, account)
    }

    /// Starts an account stopped with [`Anemo::stop_keeping_data`] again,
    /// as the app does after a restart.
    fn restore(dir: tempfile::TempDir, account: AccountId) -> Self {
        let backend = common::Anemo::start(dir.path(), account, StartMode::Restore, false);
        Self { backend, dir }
    }
}

fn emoji_symbols(stage: &VerificationStage) -> Vec<String> {
    match stage {
        VerificationStage::Compare { emojis, .. } => {
            emojis.iter().map(|e| e.symbol.clone()).collect()
        }
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn recovery_key_verifies_a_new_device() {
    let hs = homeserver();
    let user = unique("recover");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let key = other.client.encryption().recovery().enable().await.unwrap();

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;

    anemo
        .handle
        .send(EncryptionCommand::Recover("not the key".into()));
    let failure = anemo
        .expect("wrong key rejected", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                Some(reason.clone())
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked) => {
                panic!("a wrong key unlocked recovery")
            }
            _ => None,
        })
        .await;
    assert!(failure.contains("not correct"), "{failure}");

    anemo.handle.send(EncryptionCommand::Recover(key));
    anemo
        .expect("recovery unlocked", |e| {
            matches!(
                e,
                BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked)
            )
            .then_some(())
        })
        .await;
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn this_device_asks_another_to_verify_it() {
    outgoing_verification(false).await;
}

/// Both devices start the emoji exchange at once; the protocol picks one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn this_device_asks_and_both_start() {
    outgoing_verification(true).await;
}

async fn outgoing_verification(other_starts: bool) {
    let hs = homeserver();
    let user = unique("outgoing");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    anemo.handle.send(EncryptionCommand::StartVerification);
    anemo
        .stage("waiting", |s| *s == VerificationStage::Waiting)
        .await;

    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    let other_side = tokio::spawn(other_side(request, other_starts));

    let compare = anemo
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    anemo
        .handle
        .send(EncryptionCommand::ConfirmVerification(true));
    anemo.stage("done", |s| *s == VerificationStage::Done).await;
    let theirs = tokio::time::timeout(STEP, other_side)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(emoji_symbols(&compare), theirs);
    assert_eq!(theirs.len(), 7);
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn another_device_asks_to_verify_this_one() {
    incoming_verification(true).await;
}

/// The requesting device waits after the request is accepted, so Anemo
/// starts the emoji exchange itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn another_device_asks_but_leaves_the_start_to_this_one() {
    incoming_verification(false).await;
}

async fn incoming_verification(other_starts: bool) {
    let hs = homeserver();
    let user = unique("incoming");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;

    let own = other.client.user_id().unwrap().to_owned();
    let identity = other
        .client
        .encryption()
        .get_user_identity(&own)
        .await
        .unwrap()
        .expect("own identity");
    let request = identity.request_verification().await.unwrap();
    let other_side = tokio::spawn(other_side(request, other_starts));

    let incoming = anemo
        .stage("incoming request", |s| {
            matches!(s, VerificationStage::Incoming { .. })
        })
        .await;
    assert_eq!(
        incoming,
        VerificationStage::Incoming {
            device: "Other device".into()
        }
    );
    anemo.handle.send(EncryptionCommand::AcceptVerification);
    let compare = anemo
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    anemo
        .handle
        .send(EncryptionCommand::ConfirmVerification(true));
    anemo.stage("done", |s| *s == VerificationStage::Done).await;
    let theirs = tokio::time::timeout(STEP, other_side)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(emoji_symbols(&compare), theirs);
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn recovery_set_up_here_unlocks_a_second_device() {
    let hs = homeserver();
    let user = unique("setup");
    register(&hs, &user).await;

    // The first sign-in creates the cross-signing identity, so this device
    // starts verified, with recovery not yet set up.
    let first = Anemo::sign_in(&hs, &user);
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    first
        .handle
        .send(EncryptionCommand::EnableRecovery { passphrase: None });
    let key = first
        .expect("new recovery key", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(key)) => Some(key.clone()),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("enabling recovery: {reason}")
            }
            _ => None,
        })
        .await;
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    first.stop().await;

    let second = Anemo::sign_in(&hs, &user);
    second
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    second.handle.send(EncryptionCommand::Recover(key));
    second
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn mismatched_emojis_cancel_the_verification() {
    let hs = homeserver();
    let user = unique("mismatch");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    anemo.handle.send(EncryptionCommand::StartVerification);
    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    // The other side panics when the flow is cancelled; that is expected.
    let _other_side = tokio::spawn(other_side(request, false));

    anemo
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    anemo
        .handle
        .send(EncryptionCommand::ConfirmVerification(false));
    let reason = anemo
        .expect("cancellation", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Verification(
                VerificationStage::Cancelled(reason),
            )) => Some(reason.clone()),
            BackendEvent::Encryption(EncryptionEvent::Verification(VerificationStage::Done)) => {
                panic!("mismatched emojis verified the device")
            }
            _ => None,
        })
        .await;
    assert!(reason.contains("did not match"), "{reason}");
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn an_account_without_rooms_finishes_syncing() {
    let hs = homeserver();
    let user = unique("empty");
    register(&hs, &user).await;
    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect("syncing", |e| match e {
            BackendEvent::Status(s) if s == "Syncing…" => Some(()),
            _ => None,
        })
        .await;
    anemo
        .expect("the end of syncing", |e| match e {
            BackendEvent::Status(s) if s.is_empty() => Some(()),
            BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                assert!(list.is_empty(), "a new account has no rooms");
                None
            }
            _ => None,
        })
        .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "creates 201 rooms on CAELUM_TEST_HOMESERVER"]
async fn room_list_includes_rooms_beyond_the_first_two_hundred() {
    let hs = homeserver();
    let user = unique("rooms");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    for _ in 0..201 {
        other.client.create_room(Default::default()).await.unwrap();
    }
    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect("all 201 rooms", |event| match event {
            BackendEvent::Room(RoomEvent::ConversationsReset(list)) if list.len() == 201 => {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_room_without_messages_reaches_the_start_of_history() {
    let hs = homeserver();
    let user = unique("history");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let room = other
        .client
        .create_room(Default::default())
        .await
        .unwrap()
        .room_id()
        .to_owned();
    let id = ConversationId(room.to_string());

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect("the room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationsReset(list))
                if list.iter().any(|c| c.id == id) =>
            {
                Some(())
            }
            BackendEvent::Room(RoomEvent::ConversationUpserted(c)) if c.id == id => Some(()),
            _ => None,
        })
        .await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));
    anemo
        .handle
        .send(ConversationCommand::LoadOlder(id.clone()));
    anemo
        .expect("start of history", |e| match e {
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(c)) if *c == id => Some(()),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) if *conversation == id => {
                assert!(messages.is_empty(), "the room has no messages");
                None
            }
            _ => None,
        })
        .await;
    anemo.stop().await;
}

/// Waits for a timeline of `room` whose messages `want` accepts.
async fn expect_timeline<T>(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[Message]) -> Option<T>,
) -> T {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) if conversation == room => want(messages),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn reactions_replies_typing_and_read_receipts() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());

    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    room.send(RoomMessageEventContent::text_plain("hello"))
        .await
        .unwrap();
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));
    let hello = expect_timeline(&anemo, "hello", &id, |messages| {
        messages
            .iter()
            .find(|m| m.body == "hello")
            .map(|m| m.id.clone())
    })
    .await;

    anemo.handle.send(MessageCommand::ToggleReaction {
        conversation: id.clone(),
        message_id: hello.clone(),
        key: "👍".into(),
    });
    expect_timeline(&anemo, "own reaction", &id, |messages| {
        let message = messages.iter().find(|m| m.id == hello)?;
        (message.reactions
            == [Reaction {
                key: "👍".into(),
                count: 1,
                own: true,
            }])
        .then_some(())
    })
    .await;

    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "hi back".into(),
        reply_to: Some(hello.clone()),
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&anemo, "the reply, sent", &id, |messages| {
        let reply = messages.iter().find(|m| m.body == "hi back")?;
        let quoted = reply.reply_to.as_ref()?;
        assert_eq!(quoted.body, "hello");
        (reply.state == MessageState::Sent).then_some(())
    })
    .await;

    // The friend sees the reply as one, and the reaction.
    let reply_event = tokio::time::timeout(STEP, async {
        loop {
            let options = MessagesOptions::backward();
            let chunk = room.messages(options).await.unwrap().chunk;
            let reply = chunk.iter().find_map(|event| {
                let raw = event.raw().deserialize().ok()?;
                let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                    SyncMessageLikeEvent::Original(message),
                )) = raw
                else {
                    return None;
                };
                let in_reply_to =
                    matches!(message.content.relates_to, Some(Relation::Reply { .. }));
                (message.content.body() == "hi back" && in_reply_to)
                    .then(|| message.event_id.clone())
            });
            if let Some(reply) = reply {
                break reply;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the friend never received the reply");

    room.typing_notice(true).await.unwrap();
    anemo
        .expect("friend typing", |e| match e {
            BackendEvent::Timeline(TimelineEvent::Typing {
                conversation,
                users,
            }) if *conversation == id => {
                (users.len() == 1 && users[0].contains(&friend)).then_some(())
            }
            _ => None,
        })
        .await;

    room.send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, reply_event)
        .await
        .unwrap();
    expect_timeline(&anemo, "the reply, read", &id, |messages| {
        let reply = messages.iter().find(|m| m.body == "hi back")?;
        (reply.state == MessageState::Read).then_some(())
    })
    .await;
    anemo.stop().await;
}

/// Waits for the open thread's timeline, as `expect_timeline` does.
async fn expect_thread<T>(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[Message]) -> Option<T>,
) -> T {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Timeline(TimelineEvent::ThreadReset {
                conversation,
                messages,
                ..
            }) if conversation == room => want(messages),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn threads_keep_their_replies_apart() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());

    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    let root_event = room
        .send(RoomMessageEventContent::text_plain("a topic"))
        .await
        .unwrap()
        .response
        .event_id;
    let mut in_thread =
        RoomMessageEventContent::text_plain("first reply").add_mentions(Mentions::with_user_ids([
            my_id.as_str().try_into().unwrap(),
        ]));
    in_thread.relates_to = Some(Relation::Thread(Thread::plain(
        root_event.clone(),
        root_event.clone(),
    )));
    room.send(in_thread).await.unwrap();
    let mut notified = false;
    let mut counted = false;
    anemo
        .expect("a counted and notified thread reply", |event| {
            match event {
                BackendEvent::Notify(n) if n.text == "first reply" => {
                    assert_eq!(n.thread.as_deref(), Some(root_event.as_str()));
                    notified = true;
                }
                BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                    counted |= list.iter().any(|c| {
                        c.id == id
                            && c.unread >= 1
                            && c.thread_unread.get(root_event.as_str()) == Some(&1)
                    });
                }
                _ => {}
            }
            (notified && counted).then_some(())
        })
        .await;

    let (dir, account) = anemo.stop_keeping_data().await;
    let anemo = Anemo::restore(dir, account);
    anemo
        .expect("unread thread after restart", |event| match event {
            BackendEvent::Room(RoomEvent::ConversationsReset(list))
                if list.iter().any(|c| {
                    c.id == id && c.thread_unread.get(root_event.as_str()) == Some(&1)
                }) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.handle.send(ThreadCommand::ListThreads {
        conversation: id.clone(),
        more: false,
    });
    anemo
        .expect("a list including the topic", |e| match e {
            BackendEvent::Timeline(TimelineEvent::ThreadList { entries, error, .. }) => {
                assert!(error.is_none(), "{error:?}");
                assert_eq!(entries[0].root, root_event.as_str());
                assert_eq!(entries[0].body, "a topic");
                assert_eq!(entries[0].summary.replies, 1);
                Some(())
            }
            _ => None,
        })
        .await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));

    // The room's timeline shows the thread on its first message, not the
    // reply.
    let root = expect_timeline(&anemo, "the thread's summary", &id, |messages| {
        assert!(messages.iter().all(|m| m.body != "first reply"));
        let root = messages.iter().find(|m| m.body == "a topic")?;
        let thread = root.thread.as_ref()?;
        (thread.replies == 1
            && thread
                .latest
                .as_ref()
                .is_some_and(|(_, line)| line == "first reply"))
        .then(|| root.event_id.clone().unwrap())
    })
    .await;

    anemo.handle.send(ConversationCommand::MarkRead(id.clone()));
    anemo
        .expect(
            "reading the room leaves replies unread",
            |event| match event {
                BackendEvent::Room(RoomEvent::ConversationsReset(list))
                    if list.iter().any(|c| {
                        c.id == id
                            && c.unread == 1
                            && c.thread_unread.get(root_event.as_str()) == Some(&1)
                    }) =>
                {
                    Some(())
                }
                _ => None,
            },
        )
        .await;
    anemo.handle.send(ThreadCommand::OpenThread {
        conversation: id.clone(),
        root: root.clone(),
    });
    anemo
        .handle
        .send(ThreadCommand::LoadOlderInThread(id.clone()));
    let first_reply = expect_thread(&anemo, "the thread", &id, |messages| {
        let bodies: Vec<&str> = messages.iter().map(|m| m.body.as_str()).collect();
        (bodies == ["a topic", "first reply"]).then(|| messages[1].id.clone())
    })
    .await;

    room.send(RoomMessageEventContent::text_plain("unseen in the room"))
        .await
        .unwrap();
    expect_timeline(&anemo, "the new room message", &id, |messages| {
        messages
            .iter()
            .any(|m| m.body == "unseen in the room")
            .then_some(())
    })
    .await;
    anemo.handle.send(ConversationCommand::MarkRead(id.clone()));
    anemo
        .expect("reading the thread leaves the room unread", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationsReset(list))
                if list
                    .iter()
                    .any(|c| c.id == id && c.unread == 1 && c.thread_unread.is_empty()) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;

    // Sending in the thread, and reacting to a message there.
    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "my reply".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: Some(root.clone()),
    });
    anemo.handle.send(MessageCommand::ToggleReaction {
        conversation: id.clone(),
        message_id: first_reply.clone(),
        key: "👀".into(),
    });
    expect_thread(&anemo, "the reply and reaction", &id, |messages| {
        let mine = messages.iter().find(|m| m.body == "my reply")?;
        let reacted = messages.iter().find(|m| m.id == first_reply)?;
        (mine.state == MessageState::Sent && reacted.reactions.len() == 1).then_some(())
    })
    .await;
    expect_timeline(&anemo, "two replies", &id, |messages| {
        assert!(messages.iter().all(|m| m.body != "my reply"));
        let root = messages.iter().find(|m| m.body == "a topic")?;
        (root.thread.as_ref()?.replies == 2).then_some(())
    })
    .await;

    // The friend gets it as a reply in the thread.
    tokio::time::timeout(STEP, async {
        loop {
            let chunk = room
                .messages(MessagesOptions::backward())
                .await
                .unwrap()
                .chunk;
            let threaded = chunk.iter().any(|event| {
                let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                    SyncMessageLikeEvent::Original(message),
                ))) = event.raw().deserialize()
                else {
                    return false;
                };
                message.content.body() == "my reply"
                    && matches!(
                        &message.content.relates_to,
                        Some(Relation::Thread(thread)) if thread.event_id == root_event
                    )
            });
            if threaded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the friend never got the reply in the thread");

    anemo.handle.send(ThreadCommand::CloseThread(id.clone()));
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn edit_and_delete_own_messages() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());

    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));
    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "teh typo".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let typo = expect_timeline(&anemo, "the message, sent", &id, |messages| {
        let m = messages.iter().find(|m| m.body == "teh typo")?;
        (m.state == MessageState::Sent).then(|| m.id.clone())
    })
    .await;

    anemo.handle.send(MessageCommand::EditMessage {
        conversation: id.clone(),
        message_id: typo.clone(),
        body: "the typo, fixed".into(),
    });
    expect_timeline(&anemo, "the edit", &id, |messages| {
        let m = messages.iter().find(|m| m.id == typo)?;
        (m.body == "the typo, fixed" && m.edited).then_some(())
    })
    .await;

    // The friend receives a replacement event.
    find_in_room(&room, "the friend never saw the edit", |message| {
        matches!(message.content.relates_to, Some(Relation::Replacement(_)))
    })
    .await;

    anemo.handle.send(MessageCommand::DeleteMessage {
        conversation: id.clone(),
        message_id: typo.clone(),
    });
    expect_timeline(&anemo, "the deletion", &id, |messages| {
        let m = messages.iter().find(|m| m.id == typo)?;
        (m.kind == MessageKind::Redacted).then_some(())
    })
    .await;

    // On the server the original is now redacted.
    tokio::time::timeout(STEP, async {
        loop {
            let chunk = room
                .messages(MessagesOptions::backward())
                .await
                .unwrap()
                .chunk;
            let redacted = chunk.iter().any(|event| {
                matches!(
                    event.raw().deserialize(),
                    Ok(AnySyncTimelineEvent::MessageLike(
                        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Redacted(_))
                    ))
                )
            });
            if redacted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the message was never redacted on the server");
}

/// Waits until the room list shows `id` with the time of its latest event
/// and a line about it naming `who` and ending with `ending`. People go by
/// display name, or by user ID on servers that set none.
async fn expect_preview(anemo: &Anemo, id: &ConversationId, who: &str, ending: &str) {
    anemo
        .expect(
            &format!("a preview naming {who}, ending {ending:?}"),
            |e| match e {
                BackendEvent::Room(RoomEvent::ConversationsReset(list)) => list
                    .iter()
                    .find(|c| &c.id == id)
                    .filter(|c| c.last_activity_ms.is_some())
                    .and_then(|c| c.last_message.as_deref())
                    .filter(|m| m.contains(who) && m.ends_with(ending))
                    .map(|_| ()),
                _ => None,
            },
        )
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn the_room_list_shows_each_rooms_latest_message() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());

    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_preview(&anemo, &id, &me, " joined").await;

    // A group room names who wrote it.
    room.send(RoomMessageEventContent::text_plain("hello there"))
        .await
        .unwrap();
    expect_preview(&anemo, &id, &friend, ": hello there").await;

    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));
    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "hi back".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let mine = expect_timeline(&anemo, "the message, sent", &id, |messages| {
        let m = messages.iter().find(|m| m.body == "hi back")?;
        (m.state == MessageState::Sent).then(|| m.id.clone())
    })
    .await;
    expect_preview(&anemo, &id, &me, ": hi back").await;

    anemo.handle.send(MessageCommand::EditMessage {
        conversation: id.clone(),
        message_id: mine,
        body: "hi back, edited".into(),
    });
    expect_preview(&anemo, &id, &me, ": hi back, edited").await;
    anemo.stop().await;
}

/// Waits until a message in the room's recent history matches.
async fn find_in_room(
    room: &matrix_sdk::Room,
    what: &str,
    want: impl Fn(
        &matrix_sdk::ruma::events::OriginalSyncMessageLikeEvent<RoomMessageEventContent>,
    ) -> bool,
) {
    tokio::time::timeout(STEP, async {
        loop {
            let chunk = room
                .messages(MessagesOptions::backward())
                .await
                .unwrap()
                .chunk;
            let found = chunk.iter().any(|event| {
                matches!(
                    event.raw().deserialize(),
                    Ok(AnySyncTimelineEvent::MessageLike(
                        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(m))
                    )) if want(&m)
                )
            });
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn rooms_shared_with_someone_are_listed() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let server = other.client.user_id().unwrap().server_name().to_owned();
    let my_id = format!("@{me}:{server}");
    let friend_id = format!("@{friend}:{server}");
    let anemo = Anemo::sign_in(&hs, &me);

    // Nothing shared yet.
    anemo
        .handle
        .send(AccountCommand::ListMutualRooms(friend_id.clone()));
    let rooms = anemo
        .expect("no rooms in common", |e| match e {
            BackendEvent::Account(AccountEvent::MutualRooms { user, rooms })
                if *user == friend_id =>
            {
                Some(rooms.clone())
            }
            _ => None,
        })
        .await;
    assert_eq!(rooms, Some(Vec::new()));

    let mut create = create_room::v3::Request::new();
    create.name = Some("Garden".into());
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let room_id = ConversationId(room.room_id().to_string());
    anemo.handle.send(RoomCommand::Join(room_id.0.clone()));
    assert_eq!(anemo.ready("joined the garden").await, room_id);

    anemo
        .handle
        .send(AccountCommand::ListMutualRooms(friend_id.clone()));
    let rooms = anemo
        .expect("the garden in common", |e| match e {
            BackendEvent::Account(AccountEvent::MutualRooms { user, rooms })
                if *user == friend_id =>
            {
                Some(rooms.clone())
            }
            _ => None,
        })
        .await;
    assert_eq!(rooms, Some(vec![room_id]));
    anemo.stop().await;
}

/// The latest event of the friend's view of `room` that `find` accepts.
async fn friend_sees<T>(
    room: &matrix_sdk::Room,
    what: &str,
    mut find: impl FnMut(AnySyncMessageLikeEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(STEP, async {
        loop {
            let chunk = room
                .messages(MessagesOptions::backward())
                .await
                .unwrap()
                .chunk;
            let found = chunk
                .iter()
                .find_map(|event| match event.raw().deserialize() {
                    Ok(AnySyncTimelineEvent::MessageLike(event)) => find(event),
                    _ => None,
                });
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the friend never saw {what}"))
}

/// A room's image pack offers its pictures as custom emoji, written as
/// `:shortcode:`, reacted with and shown alone, and as stickers.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn custom_emoji_and_stickers_from_the_rooms_pack() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let blob = other
        .client
        .media()
        .upload(&mime::IMAGE_PNG, PNG.to_vec(), None)
        .await
        .unwrap()
        .content_uri
        .to_string();
    room.send_state_event_raw(
        "m.room.image_pack",
        "",
        serde_json::json!({
            "pack": { "display_name": "Blobs" },
            "images": {
                "blob": {
                    "url": blob,
                    "body": "a blob",
                    "info": { "w": 1, "h": 1, "mimetype": "image/png", "size": PNG.len() },
                },
            },
        }),
    )
    .await
    .unwrap();
    let id = ConversationId(room.room_id().to_string());
    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    assert_eq!(anemo.ready("joined the room").await, id);
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));

    // The pack arrives with the room's state.
    let mut packs = Vec::new();
    for _ in 0..40 {
        anemo.handle.send(MediaCommand::ListImagePacks(id.clone()));
        packs = anemo
            .expect("the room's packs", |e| match e {
                BackendEvent::Media(MediaEvent::ImagePacks {
                    conversation,
                    packs,
                    can_create: false,
                }) if *conversation == id => Some(packs.clone()),
                _ => None,
            })
            .await;
        if !packs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let [pack] = packs.as_slice() else {
        panic!("one pack: {packs:?}");
    };
    assert_eq!(pack.name, "Blobs");
    // The room is the friend's.
    assert_eq!((pack.can_edit, pack.everywhere), (false, Some(false)));
    assert_eq!(
        pack.images,
        [caelum_core::PackImage {
            shortcode: "blob".into(),
            body: "a blob".into(),
            key: blob.clone(),
            emoticon: true,
            sticker: true,
        }]
    );
    anemo.handle.send(MediaCommand::FetchImage(blob.clone()));
    anemo
        .expect("the blob's picture", |e| match e {
            BackendEvent::Media(MediaEvent::Avatar { key, result }) if *key == blob => {
                assert!(
                    result.as_ref().is_ok_and(|bytes| !bytes.is_empty()),
                    "{result:?}"
                );
                Some(())
            }
            _ => None,
        })
        .await;

    // Written as its shortcode, the emoji goes as its picture.
    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "nice :blob: at 10:30".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let html = friend_sees(&room, "the custom emoji", |event| match event {
        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(m))
            if m.content.body() == "nice :blob: at 10:30" =>
        {
            match m.content.msgtype {
                MessageType::Text(text) => Some(text.formatted.unwrap().body),
                _ => None,
            }
        }
        _ => None,
    })
    .await;
    assert!(
        html.contains(&format!(
            "<img data-mx-emoticon src=\"{blob}\" alt=\":blob:\""
        )),
        "{html}"
    );

    // The friend's custom emoji alone shows as its picture.
    room.send(RoomMessageEventContent::text_html(
        ":blob:",
        format!("<img data-mx-emoticon src=\"{blob}\" alt=\":blob:\" height=\"32\">"),
    ))
    .await
    .unwrap();
    let alone = expect_timeline(&anemo, "the friend's custom emoji", &id, |messages| {
        let m = messages.iter().find(|m| !m.own && m.body == ":blob:")?;
        let shown: Vec<(String, String)> = m
            .formatted
            .as_ref()?
            .only_emoticons()?
            .into_iter()
            .map(|(key, text)| (key.to_owned(), text.to_owned()))
            .collect();
        Some((m.id.clone(), shown))
    })
    .await;
    assert_eq!(alone.1, [(blob.clone(), ":blob:".to_owned())]);

    // Reacting with it.
    anemo.handle.send(MessageCommand::ToggleReaction {
        conversation: id.clone(),
        message_id: alone.0.clone(),
        key: blob.clone(),
    });
    let reacted = friend_sees(&room, "the reaction", |event| match event {
        AnySyncMessageLikeEvent::Reaction(SyncMessageLikeEvent::Original(r)) => {
            Some(r.content.relates_to.key)
        }
        _ => None,
    })
    .await;
    assert_eq!(reacted, blob);

    // And sending it as a sticker.
    anemo.handle.send(MessageCommand::SendSticker {
        conversation: id.clone(),
        pack: pack.id.clone(),
        shortcode: "blob".into(),
        thread: None,
    });
    let (body, url, width) = friend_sees(&room, "the sticker", |event| match event {
        AnySyncMessageLikeEvent::Sticker(SyncMessageLikeEvent::Original(sticker)) => {
            let url = match sticker.content.source {
                matrix_sdk::ruma::events::sticker::StickerMediaSource::Plain(url) => {
                    url.to_string()
                }
                _ => String::new(),
            };
            Some((sticker.content.body, url, sticker.content.info.width))
        }
        _ => None,
    })
    .await;
    assert_eq!((body.as_str(), url.as_str()), ("a blob", blob.as_str()));
    assert_eq!(width, Some(1u32.into()));
    expect_timeline(&anemo, "the sticker, sent", &id, |messages| {
        messages
            .iter()
            .find(|m| m.own && m.attachment.as_ref().is_some_and(|a| a.sticker))
            .map(|_| ())
    })
    .await;
    anemo.stop().await;
}

/// A shared place shows as one, as does the one someone shares live, and
/// the user's own goes as others read it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn places_are_shared() {
    use matrix_sdk::ruma::events::location::AssetType;
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut request = create_room::v3::Request::new();
    request.invite = vec![my_id.as_str().try_into().unwrap()];
    request.preset = Some(create_room::v3::RoomPreset::PrivateChat);
    let room = other.client.create_room(request).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    assert_eq!(anemo.ready("joined the room").await, id);
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));

    room.send_raw(
        "m.room.message",
        serde_json::json!({
            "msgtype": "m.location",
            "body": "Location: the gate at geo:52.5163,13.3777;u=20",
            "geo_uri": "geo:52.5163,13.3777;u=20",
            "org.matrix.msc3488.location": {
                "uri": "geo:52.5163,13.3777;u=20",
                "description": "the gate",
            },
        }),
    )
    .await
    .unwrap();
    let place = expect_timeline(&anemo, "the friend's place", &id, |messages| {
        messages.iter().find(|m| !m.own)?.place()
    })
    .await;
    assert_eq!(place.uri(), "geo:52.5163,13.3777;u=20");
    assert_eq!(place.preview(), "Location: the gate");
    assert_eq!(place.live_until, None);

    anemo.handle.send(MessageCommand::SendLocation {
        conversation: id.clone(),
        location: caelum_core::Location {
            description: Some("lunch".into()),
            ..caelum_core::Location::new(48.2, 16.37).unwrap()
        },
        own: false,
        thread: None,
    });
    let sent = friend_sees(&room, "the user's place", |event| match event {
        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(m)) => {
            match m.content.msgtype {
                MessageType::Location(place) if place.geo_uri == "geo:48.2,16.37" => Some(place),
                _ => None,
            }
        }
        _ => None,
    })
    .await;
    assert_eq!(sent.body, "Location: lunch (geo:48.2,16.37)");
    assert_eq!(sent.asset_type(), AssetType::Pin);

    // The friend shares where they go, then stops.
    room.start_live_location_share(600_000, None).await.unwrap();
    let live = |place: caelum_core::Location| place.live_until.map(|until| (place, until));
    // Their device has to hear of its own start first.
    for _ in 0..40 {
        if room
            .send_location_beacon("geo:1,2".to_owned())
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (place, until) = expect_timeline(&anemo, "the friend, live", &id, |messages| {
        messages.iter().filter_map(|m| m.place()).find_map(live)
    })
    .await;
    assert_eq!(place.uri(), "geo:1,2");
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    assert!(until > now + 500_000, "{until}");
    room.send_location_beacon("geo:1,3".to_owned())
        .await
        .unwrap();
    expect_timeline(&anemo, "the friend, further on", &id, |messages| {
        let (place, _) = messages.iter().filter_map(|m| m.place()).find_map(live)?;
        (place.uri() == "geo:1,3").then_some(())
    })
    .await;
    room.stop_live_location_share().await.unwrap();
    expect_timeline(&anemo, "the friend, no longer", &id, |messages| {
        let (_, until) = messages.iter().filter_map(|m| m.place()).find_map(live)?;
        (until == 0).then_some(())
    })
    .await;
    anemo.stop().await;
}

/// The user shares where they go: the friend sees it start, move and stop,
/// also over a restart, and the device is followed only meanwhile.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn the_user_shares_where_they_go() {
    use caelum_core::{Following, LiveShare, Location};
    use matrix_sdk::ruma::events::StateEventType;
    use matrix_sdk::ruma::events::beacon_info::BeaconInfoEventContent;
    use std::sync::{Arc, Mutex};
    type Places = async_channel::Sender<Result<Location, String>>;

    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut request = create_room::v3::Request::new();
    request.invite = vec![my_id.as_str().try_into().unwrap()];
    request.preset = Some(create_room::v3::RoomPreset::PrivateChat);
    let room = other.client.create_room(request).await.unwrap();
    let id = ConversationId(room.room_id().to_string());

    // A device that is where the test says, while it is followed.
    let device: Arc<Mutex<Option<Places>>> = Arc::default();
    let follower: caelum_core::LocationFollower = {
        let device = device.clone();
        Arc::new(move || {
            let (sender, places) = async_channel::unbounded();
            sender
                .try_send(Ok(Location::new(52.5, 13.4).unwrap()))
                .unwrap();
            *device.lock().unwrap() = Some(sender);
            let device = device.clone();
            Following::new(places, move || *device.lock().unwrap() = None)
        })
    };
    let start = |dir: tempfile::TempDir, account, mode| {
        let backend = common::Anemo::start_with(dir.path(), account, mode, |ctx| {
            ctx.follow_location = Some(follower.clone())
        });
        Anemo { backend, dir }
    };
    let shares = |event: &BackendEvent| match event {
        BackendEvent::Timeline(TimelineEvent::LiveShares(shares)) => Some(shares.clone()),
        _ => None,
    };
    let running = |event: &BackendEvent| match &shares(event)?[..] {
        [
            LiveShare {
                conversation,
                until_ms: Some(until),
            },
        ] if *conversation == id => Some(*until),
        _ => None,
    };
    let sign_in = StartMode::Login(LoginRequest {
        password: PASSWORD.into(),
        ..login(&hs, &me)
    });
    let account = AccountId::generate(Protocol::Matrix);
    let anemo = start(tempfile::tempdir().unwrap(), account, sign_in);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    assert_eq!(anemo.ready("joined the room").await, id);
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));

    let share = || MessageCommand::StartLiveLocation {
        conversation: id.clone(),
        duration_ms: 600_000,
    };
    // Members may not, unless the room lets them.
    anemo.handle.send(share());
    let refused = anemo
        .expect("why not", |e| match e {
            BackendEvent::Error(problem) => Some(problem.clone()),
            _ => None,
        })
        .await;
    assert!(refused.contains("permissions"), "{refused}");
    assert!(device.lock().unwrap().is_none());
    // The room's creator needs no level of their own.
    let levels = serde_json::json!({
        "events": { "org.matrix.msc3672.beacon_info": 0 },
    });
    room.send_state_event_raw("m.room.power_levels", "", levels)
        .await
        .unwrap();
    // Their device has to hear of that.
    let until = tokio::time::timeout(STEP, async {
        loop {
            anemo.handle.send(share());
            let begun = anemo
                .expect("the share, or why not", |e| match e {
                    BackendEvent::Error(_) => Some(None),
                    e => running(e).map(Some),
                })
                .await;
            if let Some(until) = begun {
                return until;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the room lets the user share");
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    assert!((now + 500_000..now + 610_000).contains(&until), "{until}");

    let place = async |what: &str, uri: &str| {
        friend_sees(&room, what, |event| match event {
            AnySyncMessageLikeEvent::Beacon(SyncMessageLikeEvent::Original(beacon)) => {
                (beacon.content.location.uri == uri).then_some(beacon.content.relates_to.event_id)
            }
            _ => None,
        })
        .await
    };
    let info = async || {
        let content = room
            .client()
            .send(
                matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::Request::new(
                    room.room_id().to_owned(),
                    StateEventType::BeaconInfo,
                    my_id.clone(),
                ),
            )
            .await
            .unwrap()
            .into_content();
        content
            .deserialize_as_unchecked::<BeaconInfoEventContent>()
            .unwrap()
    };
    let beacon = place("where the user is", "geo:52.5,13.4").await;
    assert!(info().await.is_live());
    // The user sees it as well.
    expect_timeline(&anemo, "the own live location", &id, |messages| {
        let mut places = messages.iter().filter(|m| m.own).filter_map(|m| m.place());
        places.find(|p| p.live_until == Some(until)).map(|_| ())
    })
    .await;
    let go = |to: f64| {
        let device = device.lock().unwrap();
        let device = device.as_ref().expect("the device is followed");
        device.try_send(Ok(Location::new(to, 13.4).unwrap()))
    };
    // Not before a while has passed since the last place.
    tokio::time::sleep(Duration::from_secs(11)).await;
    go(52.6).unwrap();
    assert_eq!(place("the next place", "geo:52.6,13.4").await, beacon);

    // It goes on after a restart, as the same share.
    let (dir, account) = anemo.stop_keeping_data().await;
    assert!(device.lock().unwrap().is_none());
    let anemo = start(dir, account, StartMode::Restore);
    let again = anemo.expect("the share goes on", running).await;
    assert_eq!(again, until);
    tokio::time::sleep(Duration::from_secs(11)).await;
    go(52.7).unwrap();
    assert_eq!(place("after the restart", "geo:52.7,13.4").await, beacon);

    anemo
        .handle
        .send(MessageCommand::StopLiveLocation(id.clone()));
    anemo
        .expect("no more shares", |e| shares(e)?.is_empty().then_some(()))
        .await;
    let ended = async |what: &str| {
        tokio::time::timeout(STEP, async {
            while info().await.live {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"))
    };
    ended("the share never ended").await;
    assert!(device.lock().unwrap().is_none());

    // Signing out ends one too.
    anemo.handle.send(share());
    anemo.expect("another share", running).await;
    assert!(info().await.is_live());
    anemo.handle.send(BackendCommand::Logout);
    ended("signing out left the share").await;
}

/// Packs are made and changed in the user's room, used in another once
/// enabled everywhere, and removed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn image_packs_are_made_changed_and_removed() {
    let hs = homeserver();
    let me = unique("me");
    register(&hs, &me).await;
    let other = OtherDevice::sign_in(&hs, &me).await;
    let mut rooms = Vec::new();
    for name in ["Studio", "Elsewhere"] {
        let mut request = create_room::v3::Request::new();
        request.name = Some(name.to_owned());
        let room = other.client.create_room(request).await.unwrap();
        rooms.push(ConversationId(room.room_id().to_string()));
    }
    let [studio, elsewhere] = rooms.as_slice() else {
        unreachable!()
    };
    let anemo = Anemo::sign_in(&hs, &me);
    let mut missing = rooms.clone();
    anemo
        .expect("the rooms", |e| {
            match e {
                BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                    missing.retain(|id| list.iter().all(|c| c.id != *id));
                }
                BackendEvent::Room(RoomEvent::ConversationUpserted(c)) => {
                    missing.retain(|id| *id != c.id);
                }
                _ => {}
            }
            missing.is_empty().then_some(())
        })
        .await;
    let pictures = tempfile::tempdir().unwrap();
    let picture = |name: &str| {
        let path = pictures.path().join(name);
        std::fs::write(&path, PNG).unwrap();
        path
    };
    // The packs a room can use after a change to them, and whether the user
    // can make some there.
    let listed = async |id: &ConversationId| {
        anemo
            .expect("the packs", |e| match e {
                BackendEvent::Media(MediaEvent::ImagePacks {
                    conversation,
                    packs,
                    can_create,
                }) if conversation == id => Some((packs.clone(), *can_create)),
                BackendEvent::Media(MediaEvent::PackFailed(e)) => panic!("{e}"),
                _ => None,
            })
            .await
    };
    let codes = |pack: &ImagePack| -> Vec<String> {
        pack.images.iter().map(|i| i.shortcode.clone()).collect()
    };
    // The room may take a moment to come with the sync.
    for _ in 0..40 {
        anemo
            .handle
            .send(MediaCommand::ListImagePacks(studio.clone()));
        if listed(studio).await == (Vec::new(), true) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    anemo.handle.send(MediaCommand::CreatePack {
        conversation: studio.clone(),
        name: "Our cats".into(),
        pictures: vec![picture("cat wave.png"), picture("tea.png")],
    });
    let (packs, can_create) = listed(studio).await;
    assert!(can_create);
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].name, "Our cats");
    assert_eq!(codes(&packs[0]), ["cat_wave", "tea"]);
    assert_eq!(
        (packs[0].can_edit, packs[0].everywhere),
        (true, Some(false))
    );
    let pack = packs[0].id.clone();

    // Sent at once, each change starts from the one before.
    let change = |change| MediaCommand::ChangePack {
        conversation: studio.clone(),
        pack: pack.clone(),
        change,
    };
    for next in [
        PackChange::Rename("Cats".into()),
        PackChange::AddPictures(vec![picture("tea.png")]),
        PackChange::RemovePicture("tea".into()),
        PackChange::RenamePicture {
            shortcode: "tea-2".into(),
            to: ":green tea:".into(),
        },
        PackChange::UseEverywhere(true),
    ] {
        anemo.handle.send(change(next));
    }
    let mut packs = Vec::new();
    for _ in 0..5 {
        packs = listed(studio).await.0;
    }
    assert_eq!(packs.len(), 1, "{packs:?}");
    assert_eq!(packs[0].name, "Cats");
    assert_eq!(codes(&packs[0]), ["cat_wave", "green_tea"]);
    assert_eq!(packs[0].everywhere, Some(true));

    // The other room has it now, until it is removed.
    let list = MediaCommand::ListImagePacks(elsewhere.clone());
    anemo.handle.send(list.clone());
    let (there, _) = listed(elsewhere).await;
    assert_eq!(there.len(), 1);
    assert_eq!(there[0].id, pack);
    anemo.handle.send(change(PackChange::Remove));
    assert_eq!(listed(studio).await.0, []);
    anemo.handle.send(list);
    assert_eq!(listed(elsewhere).await.0, []);
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn send_and_fetch_files() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let room_id = ConversationId(room.room_id().to_string());
    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(room_id.0.clone()));
    expect_listed(&anemo, "joined", &room_id, Some(&|c| c.invite.is_none())).await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(room_id.clone()));

    // A 1×1 PNG and a text file.
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("dot.png");
    std::fs::write(&png, PNG).unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "hello file").unwrap();
    for path in [&png, &notes] {
        anemo.handle.send(MessageCommand::SendFile {
            conversation: room_id.clone(),
            path: path.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
    }
    let (image, file) = expect_timeline(&anemo, "both files, sent", &room_id, |messages| {
        let sent = |name: &str| {
            messages.iter().find(|m| {
                m.state == MessageState::Sent
                    && m.attachment.as_ref().is_some_and(|a| a.name == name)
            })
        };
        Some((sent("dot.png")?.clone(), sent("notes.txt")?.clone()))
    })
    .await;
    let attachment = image.attachment.clone().unwrap();
    assert_eq!(attachment.kind, AttachmentKind::Image);
    assert_eq!(attachment.dimensions, Some((1, 1)));
    assert_eq!(file.attachment.as_ref().unwrap().kind, AttachmentKind::File);
    assert_eq!(file.body, "");

    // A caption is formatted like a message, and a file can be a reply.
    let captioned = dir.path().join("captioned.txt");
    std::fs::write(&captioned, "more").unwrap();
    anemo.handle.send(MessageCommand::SendFile {
        conversation: room_id.clone(),
        path: captioned,
        caption: "the *whole* list".into(),
        reply_to: Some(file.id.clone()),
        mentions: Vec::new(),
        thread: None,
    });
    let captioned = expect_timeline(&anemo, "the file with a caption", &room_id, |messages| {
        messages
            .iter()
            .find(|m| {
                m.state == MessageState::Sent
                    && m.attachment
                        .as_ref()
                        .is_some_and(|a| a.name == "captioned.txt")
            })
            .cloned()
    })
    .await;
    assert_eq!(captioned.body, "the *whole* list");
    assert!(captioned.formatted.is_some() && captioned.reply_to.is_some());

    // A poll from here can be voted in.
    anemo.handle.send(MessageCommand::CreatePoll {
        conversation: room_id.clone(),
        poll: caelum_core::NewPoll {
            question: "Lunch?".into(),
            answers: vec!["Soup".into(), "Rice".into()],
            max_selections: 1,
            disclosed: true,
        },
        thread: None,
    });
    let asked = expect_timeline(&anemo, "the poll", &room_id, |messages| {
        messages
            .iter()
            .find(|m| m.state == MessageState::Sent && m.poll.is_some())
            .cloned()
    })
    .await;
    assert_eq!(asked.poll.as_ref().unwrap().question, "Lunch?");
    // Until someone votes, it can be changed.
    let change = |question: &str| MessageCommand::EditPoll {
        conversation: room_id.clone(),
        message_id: asked.id.clone(),
        poll: caelum_core::NewPoll {
            question: question.into(),
            answers: vec!["Bread".into(), "Rice".into()],
            max_selections: 1,
            disclosed: true,
        },
    };
    anemo.handle.send(change("Dinner?"));
    let poll = expect_timeline(&anemo, "the changed poll", &room_id, |messages| {
        let message = messages.iter().find(|m| m.id == asked.id)?;
        let poll = message.poll.clone()?;
        (poll.question == "Dinner?" && message.state == MessageState::Sent).then_some(poll)
    })
    .await;
    assert!(poll.disclosed && poll.max_selections == 1);
    assert_eq!(poll.answers[0].text, "Bread");
    anemo.handle.send(MessageCommand::VotePoll {
        conversation: room_id.clone(),
        message_id: asked.id.clone(),
        answers: vec![poll.answers[1].id.clone()],
    });
    expect_timeline(&anemo, "the vote", &room_id, |messages| {
        let poll = messages.iter().find(|m| m.id == asked.id)?.poll.as_ref()?;
        (poll.answers[1].text == "Rice" && poll.answers[1].votes == 1).then_some(())
    })
    .await;

    for (message, thumbnail) in [(&image, true), (&file, false)] {
        anemo.handle.send(MediaCommand::FetchMedia {
            conversation: room_id.clone(),
            message_id: message.id.clone(),
            thumbnail,
        });
    }
    let mut results = HashMap::new();
    anemo
        .expect("both downloads", |e| {
            if let BackendEvent::Media(MediaEvent::Media {
                message_id, result, ..
            }) = e
            {
                results.insert(message_id.clone(), result.clone());
            }
            (results.len() == 2).then_some(())
        })
        .await;
    // The picture was sent from here, so the whole of it is on this device
    // and serves as its thumbnail.
    let thumbnail = results[&image.id].clone().expect("thumbnail");
    assert_eq!(thumbnail.as_slice(), PNG);
    let text = results[&file.id].clone().expect("file");
    assert_eq!(text.as_slice(), b"hello file");

    let saved = dir.path().join("saved.txt");
    anemo.handle.send(MediaCommand::SaveMedia {
        conversation: room_id.clone(),
        message_id: file.id.clone(),
        path: saved.clone(),
        early: false,
    });
    tokio::time::timeout(STEP, async {
        while std::fs::read(&saved).ok().as_deref() != Some(b"hello file".as_slice()) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the file was never saved");

    // Saving a file from the server tells how far it has come.
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    room.send_attachment(
        "data.bin",
        &"application/octet-stream".parse().unwrap(),
        data.clone(),
        matrix_sdk::attachment::AttachmentConfig::new(),
    )
    .await
    .unwrap();
    let received = expect_timeline(&anemo, "the friend's file", &room_id, |messages| {
        messages
            .iter()
            .find(|m| m.attachment.as_ref().is_some_and(|a| a.name == "data.bin"))
            .cloned()
    })
    .await;
    let saved = dir.path().join("data.bin");
    anemo.handle.send(MediaCommand::SaveMedia {
        conversation: room_id.clone(),
        message_id: received.id.clone(),
        path: saved.clone(),
        early: true,
    });
    // It is not encrypted, so its start can be used at once.
    let arriving = anemo
        .expect("the start of the file", |e| match e {
            BackendEvent::Media(MediaEvent::Arriving { path, file }) if *path == saved => {
                Some(file.clone())
            }
            _ => None,
        })
        .await;
    anemo
        .expect("download progress", |e| match e {
            BackendEvent::Media(MediaEvent::DownloadProgress {
                message_id,
                received: bytes,
                total,
                ..
            }) if *message_id == received.id => {
                assert!(*bytes <= data.len() as u64);
                assert!(total.is_none_or(|t| t == data.len() as u64), "{total:?}");
                Some(())
            }
            _ => None,
        })
        .await;
    anemo
        .expect("the friend's file saved", |e| match e {
            BackendEvent::Media(MediaEvent::Saved(path)) if *path == saved => Some(()),
            _ => None,
        })
        .await;
    assert_eq!(std::fs::read(&saved).unwrap(), data);
    assert_eq!(arriving.size(), Some(data.len() as u64));

    // A large picture goes with a thumbnail of the same shape, which other
    // clients show without downloading the whole.
    let big = dir.path().join("field.png");
    image::RgbImage::from_pixel(1200, 900, image::Rgb([30, 140, 60]))
        .save(&big)
        .unwrap();
    anemo.handle.send(MessageCommand::SendFile {
        conversation: room_id.clone(),
        path: big,
        caption: String::new(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let thumbnail = tokio::time::timeout(STEP, async {
        loop {
            let chunk = room
                .messages(MessagesOptions::backward())
                .await
                .unwrap()
                .chunk;
            let info = chunk.iter().find_map(|event| {
                let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                    SyncMessageLikeEvent::Original(message),
                )) = event.raw().deserialize().ok()?
                else {
                    return None;
                };
                let MessageType::Image(image) = message.content.msgtype else {
                    return None;
                };
                (image.body == "field.png").then_some(image.info?)
            });
            if let Some(info) = info {
                break info;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the friend never received the picture");
    assert!(thumbnail.thumbnail_source.is_some(), "{thumbnail:?}");
    let thumbnail = thumbnail.thumbnail_info.expect("thumbnail info");
    assert_eq!(
        (thumbnail.width, thumbnail.height),
        (Some(800u32.into()), Some(600u32.into()))
    );
    assert_eq!(thumbnail.mimetype.as_deref(), Some("image/jpeg"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn forwarding_messages() {
    let hs = homeserver();
    let me = unique("me");
    register(&hs, &me).await;
    let anemo = Anemo::sign_in(&hs, &me);
    let mut rooms = Vec::new();
    for name in ["From here", "To there"] {
        anemo.handle.send(RoomCommand::CreateRoom {
            name: name.into(),
            private: true,
            invite: vec![],
            space: None,
        });
        rooms.push(
            anemo
                .expect("a new room", |e| match e {
                    BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
                    _ => None,
                })
                .await,
        );
    }
    let (from, to) = (rooms[0].clone(), rooms[1].clone());
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(from.clone()));
    anemo.handle.send(MessageCommand::SendText {
        conversation: from.clone(),
        body: "**Seeds** are in".into(),
        reply_to: None,
        mentions: vec![],
        thread: None,
    });
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "hello file").unwrap();
    anemo.handle.send(MessageCommand::SendFile {
        conversation: from.clone(),
        path: notes.clone(),
        caption: String::new(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let (text, file) = expect_timeline(&anemo, "both sent", &from, |messages| {
        let sent = |m: &&Message| m.state == MessageState::Sent;
        Some((
            messages
                .iter()
                .filter(sent)
                .find(|m| m.body == "**Seeds** are in")?
                .clone(),
            messages
                .iter()
                .filter(sent)
                .find(|m| m.attachment.as_ref().is_some_and(|a| a.name == "notes.txt"))?
                .clone(),
        ))
    })
    .await;
    for message in [&text, &file] {
        anemo.handle.send(MessageCommand::Forward {
            conversation: from.clone(),
            message_id: message.id.clone(),
            to: to.clone(),
        });
    }
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(to.clone()));
    let copy = expect_timeline(&anemo, "both forwarded", &to, |messages| {
        let sent = |m: &&Message| m.own && m.state == MessageState::Sent && m.encrypted;
        messages
            .iter()
            .filter(sent)
            .find(|m| m.body == "**Seeds** are in")?;
        Some(
            messages
                .iter()
                .filter(sent)
                .find(|m| m.attachment.as_ref().is_some_and(|a| a.name == "notes.txt"))?
                .clone(),
        )
    })
    .await;
    anemo.handle.send(MediaCommand::FetchMedia {
        conversation: to.clone(),
        message_id: copy.id.clone(),
        thumbnail: false,
    });
    let bytes = anemo
        .expect("the forwarded file", |e| match e {
            BackendEvent::Media(MediaEvent::Media {
                message_id, result, ..
            }) if *message_id == copy.id => Some(result.clone()),
            _ => None,
        })
        .await
        .expect("download");
    assert_eq!(bytes.as_slice(), b"hello file");
    anemo.stop().await;
}

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Waits for a room list in which `room` is listed and `want` accepts it, or
/// for one without it when `want` is `None`.
async fn expect_listed(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    want: Option<&dyn Fn(&caelum_core::Conversation) -> bool>,
) {
    anemo
        .expect(what, |e| {
            let BackendEvent::Room(RoomEvent::ConversationsReset(list)) = e else {
                return None;
            };
            let found = list.iter().find(|c| c.id == *room);
            match (found, want) {
                (Some(c), Some(want)) if want(c) => Some(()),
                (None, None) => Some(()),
                _ => None,
            }
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn invitations_and_direct_chats() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    let carol = unique("carol");
    for user in [&alice, &bob, &carol] {
        register(&hs, user).await;
    }
    let carol_client = OtherDevice::sign_in(&hs, &carol).await.client;
    let server = carol_client.user_id().unwrap().server_name().to_owned();
    let bob_id = format!("@{bob}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);

    // A user ID that is not one is refused before anything is sent.
    alice_anemo
        .handle
        .send(AccountCommand::AddContact("bob".into()));
    alice_anemo
        .expect("the refusal", |e| match e {
            BackendEvent::Error(message) => Some(message.clone()),
            _ => None,
        })
        .await;

    // Alice starts a direct chat; it is ready once created.
    alice_anemo
        .handle
        .send(AccountCommand::AddContact(format!(" {bob_id} ")));
    let room = alice_anemo
        .expect("the new chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(&alice_anemo, "the chat listed", &room, Some(&|_| true)).await;

    // Bob sees an invitation from Alice to a direct chat, with nothing to
    // show until he answers.
    expect_listed(
        &bob_anemo,
        "the invitation",
        &room,
        Some(&|c| {
            c.kind == caelum_core::ConversationKind::Direct
                && c.invite.as_ref().is_some_and(|i| {
                    i.inviter.as_deref().is_some_and(|n| n.contains(&alice))
                        && i.inviter_address
                            .as_deref()
                            .is_some_and(|a| a.starts_with(&format!("@{alice}:")))
                })
        }),
    )
    .await;
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    bob_anemo
        .expect("an empty timeline", |e| match e {
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(c)) if *c == room => Some(()),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) if *conversation == room => {
                assert!(messages.is_empty());
                None
            }
            _ => None,
        })
        .await;
    bob_anemo
        .handle
        .send(ConversationCommand::MarkRead(room.clone()));

    // He accepts: the chat is ready and no longer an invitation.
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    bob_anemo
        .expect("joined", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) if *id == room => Some(()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_anemo,
        "the joined chat",
        &room,
        Some(&|c| c.invite.is_none()),
    )
    .await;

    // Messages go both ways in the room he joined from the open invitation.
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    alice_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "hello bob".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&bob_anemo, "Alice's message", &room, |messages| {
        messages.iter().any(|m| m.body == "hello bob").then_some(())
    })
    .await;
    bob_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "hi alice".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&alice_anemo, "Bob's answer", &room, |messages| {
        messages
            .iter()
            .any(|m| m.body == "hi alice" && m.state != MessageState::Sending)
            .then_some(())
    })
    .await;

    // Starting a chat with Bob again opens the same one.
    alice_anemo
        .handle
        .send(AccountCommand::AddContact(bob_id.clone()));
    let again = alice_anemo
        .expect("the same chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    assert_eq!(again, room);

    // Carol invites Bob to a group room, and he declines.
    let mut create = create_room::v3::Request::new();
    create.name = Some("Book club".into());
    create.invite = vec![bob_id.as_str().try_into().unwrap()];
    let group = carol_client.create_room(create).await.unwrap();
    let group = ConversationId(group.room_id().to_string());
    expect_listed(
        &bob_anemo,
        "the group invitation",
        &group,
        Some(&|c| {
            c.kind == caelum_core::ConversationKind::Group
                && c.name == "Book club"
                && c.invite
                    .as_ref()
                    .is_some_and(|i| i.inviter.as_deref().is_some_and(|n| n.contains(&carol)))
        }),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: group.clone(),
        accept: false,
    });
    expect_listed(&bob_anemo, "the declined room gone", &group, None).await;

    // Bob leaves the direct chat; it is gone from his list.
    bob_anemo
        .handle
        .send(ConversationCommand::LeaveConversation(room.clone()));
    expect_listed(&bob_anemo, "the left chat gone", &room, None).await;

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// Waits for a notification from `room`, failing on any with the text
/// `unwanted`.
async fn expect_notification(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    unwanted: Option<&str>,
) -> Notification {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Notify(n) if Some(n.text.as_str()) == unwanted => {
                panic!("{what}: notified of {n:?}")
            }
            BackendEvent::Notify(n) if n.conversation == *room => Some(n.clone()),
            _ => None,
        })
        .await
}

fn set_notify(anemo: &Anemo, room: &ConversationId, level: NotifyLevel) {
    anemo.handle.send(ConversationCommand::SetNotify {
        conversation: room.clone(),
        level,
    });
}

/// Bob finds Alice among the room's members and mentions her: with her
/// room set to mentions only, she is notified.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn members_are_found_and_mentioned() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    let carol = unique("carol");
    for user in [&alice, &bob, &carol] {
        register(&hs, user).await;
    }
    let carol_client = OtherDevice::sign_in(&hs, &carol).await.client;
    let server = carol_client.user_id().unwrap().server_name().to_owned();
    let alice_id = format!("@{alice}:{server}");
    let bob_id = format!("@{bob}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);

    let mut create = create_room::v3::Request::new();
    create.name = Some("Plans".into());
    create.invite = vec![
        alice_id.as_str().try_into().unwrap(),
        bob_id.as_str().try_into().unwrap(),
    ];
    let plans = carol_client.create_room(create).await.unwrap();
    let plans_id = ConversationId(plans.room_id().to_string());
    for anemo in [&alice_anemo, &bob_anemo] {
        expect_listed(
            anemo,
            "the invitation",
            &plans_id,
            Some(&|c| c.invite.is_some()),
        )
        .await;
        anemo.handle.send(ConversationCommand::AnswerInvite {
            conversation: plans_id.clone(),
            accept: true,
        });
        expect_listed(anemo, "joined", &plans_id, Some(&|c| c.invite.is_none())).await;
    }
    set_notify(&alice_anemo, &plans_id, NotifyLevel::Mentions);
    expect_listed(
        &alice_anemo,
        "mentions only",
        &plans_id,
        Some(&|c| c.notify == NotifyLevel::Mentions),
    )
    .await;

    // Bob types "@" and the start of Alice's name.
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(plans_id.clone()));
    let query = alice[..3].to_owned();
    bob_anemo.handle.send(RoomCommand::FindMembers {
        conversation: plans_id.clone(),
        query: query.clone(),
    });
    let found = bob_anemo
        .expect("members found", |e| match e {
            BackendEvent::Room(RoomEvent::MemberMatches {
                conversation,
                query: q,
                members,
            }) if *conversation == plans_id && *q == query => Some(members.clone()),
            _ => None,
        })
        .await;
    let member = found
        .iter()
        .find(|m| m.id == alice_id)
        .unwrap_or_else(|| panic!("Alice among {found:?}"))
        .clone();
    assert!(found.iter().all(|m| m.id != bob_id), "{found:?}");

    let says = |body: String, mentions: Vec<caelum_core::Member>| {
        bob_anemo.handle.send(MessageCommand::SendText {
            conversation: plans_id.clone(),
            body,
            reply_to: None,
            mentions,
            thread: None,
        })
    };
    says("Anyone?".into(), Vec::new());
    says(
        format!("{} are you coming?", member.name),
        vec![member.clone()],
    );
    let n = expect_notification(&alice_anemo, "the mention", &plans_id, Some("Anyone?")).await;
    assert!(n.mention, "{n:?}");
    assert!(n.text.contains("are you coming?"), "{n:?}");

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn notifications_follow_push_rules() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    let carol = unique("carol");
    for user in [&alice, &bob, &carol] {
        register(&hs, user).await;
    }
    let carol_client = OtherDevice::sign_in(&hs, &carol).await.client;
    let server = carol_client.user_id().unwrap().server_name().to_owned();
    let alice_id = format!("@{alice}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);

    // Carol has a picture.
    let picture = include_bytes!("../../caelum-image/tests/images/two.png");
    carol_client
        .account()
        .upload_avatar(&mime::IMAGE_PNG, picture.to_vec())
        .await
        .unwrap();

    // Carol's invitation notifies Alice.
    let mut create = create_room::v3::Request::new();
    create.name = Some("Plans".into());
    create.invite = vec![alice_id.as_str().try_into().unwrap()];
    let plans = carol_client.create_room(create).await.unwrap();
    let plans_id = ConversationId(plans.room_id().to_string());
    let n = expect_notification(&alice_anemo, "the invitation", &plans_id, None).await;
    assert!(!n.actionable);
    assert!(n.text.contains("invited you"), "{n:?}");
    alice_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: plans_id.clone(),
        accept: true,
    });
    expect_listed(
        &alice_anemo,
        "the joined room",
        &plans_id,
        Some(&|c| c.invite.is_none()),
    )
    .await;

    // A group message notifies her under the room's name, from Carol.
    let say = |content: RoomMessageEventContent| {
        let plans = plans.clone();
        async move { plans.send(content).await.unwrap() }
    };
    say(RoomMessageEventContent::text_plain("Who is coming?")).await;
    let n = expect_notification(&alice_anemo, "Carol's message", &plans_id, None).await;
    assert_eq!(n.title, "Plans");
    assert_eq!(n.sender.as_deref(), Some(carol.as_str()));
    assert_eq!((n.text.as_str(), n.mention), ("Who is coming?", false));
    assert!(n.avatar.is_some_and(|key| key.starts_with("mxc://")));
    assert!(n.picture.is_some_and(|b| b.starts_with(b"\x89PNG")));

    // With Mentions, only the message mentioning her does. Synapse's push
    // rules count only intentional mentions (`m.mentions`), not her name in
    // the text.
    set_notify(&alice_anemo, &plans_id, NotifyLevel::Mentions);
    expect_listed(
        &alice_anemo,
        "mentions only",
        &plans_id,
        Some(&|c| c.notify == NotifyLevel::Mentions),
    )
    .await;
    say(RoomMessageEventContent::text_plain("Anyone?")).await;
    let mention =
        RoomMessageEventContent::text_plain(format!("{alice}, are you coming?")).add_mentions(
            Mentions::with_user_ids([alice_id.as_str().try_into().unwrap()]),
        );
    say(mention).await;
    let n = expect_notification(&alice_anemo, "the mention", &plans_id, Some("Anyone?")).await;
    assert!(n.mention, "{n:?}");

    // Bob's encrypted direct messages notify her with his name alone.
    bob_anemo
        .handle
        .send(AccountCommand::AddContact(alice_id.clone()));
    let dm = bob_anemo
        .expect("the new chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_notification(&alice_anemo, "the chat invitation", &dm, None).await;
    alice_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: dm.clone(),
        accept: true,
    });
    alice_anemo
        .expect("joined", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) if *id == dm => Some(()),
            _ => None,
        })
        .await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(dm.clone()));
    let bob_says = |body: &str| {
        bob_anemo.handle.send(MessageCommand::SendText {
            conversation: dm.clone(),
            body: body.into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        })
    };
    bob_says("Lunch?");
    let n = expect_notification(&alice_anemo, "Bob's message", &dm, None).await;
    assert_eq!(n.title, bob);
    assert_eq!((n.sender.as_deref(), n.text.as_str()), (None, "Lunch?"));

    // Off silences the chat, and Default brings it back.
    set_notify(&alice_anemo, &dm, NotifyLevel::Off);
    expect_listed(
        &alice_anemo,
        "notifications off",
        &dm,
        Some(&|c| c.notify == NotifyLevel::Off),
    )
    .await;
    bob_says("Pizza?");
    alice_anemo
        .expect("the silenced message", |e| match e {
            BackendEvent::Notify(n) => panic!("notified of {n:?}"),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) if *conversation == dm => messages.iter().any(|m| m.body == "Pizza?").then_some(()),
            _ => None,
        })
        .await;
    set_notify(&alice_anemo, &dm, NotifyLevel::Default);
    expect_listed(
        &alice_anemo,
        "notifications back",
        &dm,
        Some(&|c| c.notify == NotifyLevel::Default),
    )
    .await;
    bob_says("Pasta?");
    let n = expect_notification(&alice_anemo, "the next message", &dm, Some("Pizza?")).await;
    assert_eq!(n.text, "Pasta?");

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// With rooms set to mentions only for the whole account, a keyword still
/// notifies, until it is removed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn account_defaults_and_keywords_decide_what_notifies() {
    let hs = homeserver();
    let alice = unique("alice");
    let carol = unique("carol");
    register(&hs, &alice).await;
    register(&hs, &carol).await;
    let carol_client = OtherDevice::sign_in(&hs, &carol).await.client;
    let server = carol_client.user_id().unwrap().server_name().to_owned();
    let alice_id = format!("@{alice}:{server}");
    let anemo = Anemo::sign_in(&hs, &alice);
    let defaults = async |what: &str, want: &dyn Fn(&NotifyDefaults) -> bool| {
        anemo
            .expect(what, |e| match e {
                BackendEvent::Account(AccountEvent::NotifyDefaults(d)) => want(d).then_some(()),
                _ => None,
            })
            .await
    };
    defaults("the server's defaults", &|d| {
        d.direct == Some(NotifyLevel::All) && d.groups == Some(NotifyLevel::All)
    })
    .await;
    anemo.handle.send(AccountCommand::SetNotifyDefault {
        direct: false,
        level: NotifyLevel::Mentions,
    });
    defaults("rooms on mentions only", &|d| {
        d.direct == Some(NotifyLevel::All) && d.groups == Some(NotifyLevel::Mentions)
    })
    .await;
    let keyword = |on| {
        anemo.handle.send(AccountCommand::SetKeyword {
            keyword: "sea anemone".into(),
            on,
        })
    };
    keyword(true);
    defaults("the keyword", &|d| d.keywords == ["sea anemone"]).await;

    let mut create = create_room::v3::Request::new();
    create.name = Some("Tide pool".into());
    create.invite = vec![alice_id.as_str().try_into().unwrap()];
    let room = carol_client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    // A room of two takes the rules for one-to-one chats: Bob makes three.
    let bob = unique("bob");
    register(&hs, &bob).await;
    let bob_client = OtherDevice::sign_in(&hs, &bob).await.client;
    room.invite_user_by_id(bob_client.user_id().unwrap())
        .await
        .unwrap();
    bob_client.join_room_by_id(room.room_id()).await.unwrap();
    expect_notification(&anemo, "the invitation", &id, None).await;
    anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: id.clone(),
        accept: true,
    });
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    let say = async |body: &str| {
        room.send(RoomMessageEventContent::text_plain(body))
            .await
            .unwrap();
    };
    say("Low tide at noon").await;
    say("Look, a sea anemone!").await;
    let n = expect_notification(&anemo, "the keyword", &id, Some("Low tide at noon")).await;
    assert_eq!(n.text, "Look, a sea anemone!");

    keyword(false);
    defaults("no keyword", &|d| d.keywords.is_empty()).await;
    anemo.handle.send(AccountCommand::SetNotifyDefault {
        direct: false,
        level: NotifyLevel::All,
    });
    defaults("rooms on all messages", &|d| {
        d.groups == Some(NotifyLevel::All)
    })
    .await;
    say("Another sea anemone").await;
    let n = expect_notification(&anemo, "any message", &id, None).await;
    assert_eq!(n.text, "Another sea anemone");

    // How they notify is changed by itself.
    for on in [true, false] {
        let alert = Alert {
            sound: on,
            highlight: on,
        };
        let about = NotifyAbout::Groups;
        anemo.handle.send(AccountCommand::SetAlert { about, alert });
        defaults("rooms with or without a sound", &|d| {
            d.alerts.contains(&(about, alert))
        })
        .await;
        say("And one more").await;
        let n = expect_notification(&anemo, "a message", &id, None).await;
        assert_eq!((n.sound, n.mention), (on, on));
    }
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn nothing_notifies_with_all_notifications_off() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    register(&hs, &alice).await;
    register(&hs, &bob).await;
    let bob_client = OtherDevice::sign_in(&hs, &bob).await.client;
    let alice_id = format!("@{alice}:{}", bob_client.user_id().unwrap().server_name());
    let anemo = Anemo::sign_in(&hs, &alice);
    let set = async |off: bool| {
        anemo
            .handle
            .send(AccountCommand::SetAllNotificationsOff(off));
        anemo
            .expect("the switch", |e| match e {
                BackendEvent::Account(AccountEvent::NotifyDefaults(d)) => {
                    (d.all_off == off).then_some(())
                }
                _ => None,
            })
            .await
    };
    let mut create = create_room::v3::Request::new();
    create.invite = vec![alice_id.as_str().try_into().unwrap()];
    let room = bob_client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    expect_notification(&anemo, "the invitation", &id, None).await;
    anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: id.clone(),
        accept: true,
    });
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    let say = async |body: &str| {
        room.send(RoomMessageEventContent::text_plain(body))
            .await
            .unwrap();
    };
    set(true).await;
    say("Quiet").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    set(false).await;
    say("Loud").await;
    let n = expect_notification(&anemo, "the next message", &id, None).await;
    assert_eq!(n.text, "Loud");
    anemo.stop().await;
}

/// Takes the mail the homeserver sends (its `email` config names this
/// port), and returns the body of the first message to `to`.
async fn mail_to(listener: &tokio::net::TcpListener, to: &str) -> String {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 test\r\n").await.unwrap();
        let (mut ours, mut data, mut body) = (false, false, String::new());
        while let Ok(Some(line)) = lines.next_line().await {
            if data {
                if line != "." {
                    body.push_str(&line);
                    body.push('\n');
                    continue;
                }
                data = false;
            } else if line.starts_with("RCPT TO:") {
                ours = line.contains(to);
            } else if line == "DATA" {
                data = true;
                write.write_all(b"354 go on\r\n").await.unwrap();
                continue;
            }
            write.write_all(b"250 ok\r\n").await.unwrap();
            if line == "QUIT" {
                break;
            }
        }
        if ours {
            return body;
        }
    }
}

/// The link in a mail of Synapse's, whose parts are in Base64.
fn link_in(mail: &str) -> String {
    use base64::Engine as _;
    mail.split("\n\n")
        .filter_map(|part| {
            let packed: String = part.split_whitespace().collect();
            let bytes = base64::engine::general_purpose::STANDARD.decode(packed);
            String::from_utf8(bytes.ok()?).ok()
        })
        .find_map(|text| {
            let from = text.find("/_matrix/client/")?;
            let link = text[from..].split(['"', ' ', '\n']).next()?;
            Some(link.replace("&amp;", "&"))
        })
        .unwrap_or_else(|| panic!("no link in {mail}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER, which sends mail to 127.0.0.1:8025"]
async fn an_email_address_is_linked_and_removed() {
    use caelum_core::{AddressKind, AddressStep, LinkedAddress};
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let anemo = Anemo::sign_in(&hs, &alice);
    let mail = tokio::net::TcpListener::bind("127.0.0.1:8025")
        .await
        .unwrap();
    let address = LinkedAddress {
        kind: AddressKind::Email,
        address: format!("{alice}@example.org"),
    };
    let step = async |what: &str| {
        anemo
            .expect(what, |e| match e {
                BackendEvent::Account(AccountEvent::AddressStep(step)) => Some(step.clone()),
                _ => None,
            })
            .await
    };
    let listed = async |what: &str| {
        anemo
            .expect(what, |e| match e {
                BackendEvent::Account(AccountEvent::Addresses(list)) => Some(list.clone()),
                _ => None,
            })
            .await
            .unwrap()
    };
    let confirm = |password: &str| {
        anemo.handle.send(AccountCommand::ConfirmAddress {
            code: None,
            password: password.into(),
        })
    };
    anemo.handle.send(AccountCommand::ListAddresses);
    assert_eq!(listed("no addresses").await, []);
    anemo
        .handle
        .send(AccountCommand::AddAddress(address.clone()));
    let body = tokio::time::timeout(STEP, mail_to(&mail, &address.address))
        .await
        .expect("the mail");
    assert_eq!(
        step("the mail is sent").await,
        AddressStep::Confirm {
            address: address.clone(),
            code: false,
        }
    );
    confirm(PASSWORD);
    let AddressStep::Failed(reason) = step("not confirmed yet").await else {
        panic!("linked without the mail's link")
    };
    assert!(reason.contains("Open the link"), "{reason}");
    let http = matrix_sdk::reqwest::Client::new();
    let opened = http.get(format!("{hs}{}", link_in(&body))).send().await;
    assert!(opened.unwrap().status().is_success());
    confirm("not the password");
    let AddressStep::Failed(reason) = step("the wrong password").await else {
        panic!("linked with a wrong password")
    };
    assert!(reason.contains("not your current password"), "{reason}");
    confirm(PASSWORD);
    assert_eq!(step("linked").await, AddressStep::Done);
    assert_eq!(listed("the address").await, std::slice::from_ref(&address));
    anemo.handle.send(AccountCommand::RemoveAddress(address));
    assert_eq!(listed("no address any more").await, []);
    anemo.stop().await;
}

/// A server that knows about following threads: replies in one the user
/// does not follow stay quiet, and writing in it follows it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER with msc4306_enabled"]
async fn followed_threads_notify() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;
    let root = room
        .send(RoomMessageEventContent::text_plain("a topic"))
        .await
        .unwrap()
        .response
        .event_id;
    let reply = async |body: &str| {
        let mut content = RoomMessageEventContent::text_plain(body);
        content.relates_to = Some(Relation::Thread(Thread::plain(root.clone(), root.clone())));
        room.send(content).await.unwrap();
    };
    let followed = async |what: &str, want: bool| {
        anemo
            .expect(what, |e| match e {
                BackendEvent::Timeline(TimelineEvent::ThreadFollowed {
                    conversation,
                    followed,
                    ..
                }) if *conversation == id => (*followed == want).then_some(()),
                _ => None,
            })
            .await
    };
    reply("nobody asked").await;
    room.send(RoomMessageEventContent::text_plain("back to the room"))
        .await
        .unwrap();
    // The topic itself may still notify.
    let quiet = async |what: &str, unheard: &str, text: &str| {
        anemo
            .expect(what, |e| match e {
                BackendEvent::Notify(n) => {
                    assert_ne!(n.text, unheard, "{n:?}");
                    (n.text == text).then_some(())
                }
                _ => None,
            })
            .await
    };
    quiet(
        "only the room's message",
        "nobody asked",
        "back to the room",
    )
    .await;

    anemo.handle.send(ThreadCommand::OpenThread {
        conversation: id.clone(),
        root: root.to_string(),
    });
    followed("not followed", false).await;
    let follow = |follow| {
        anemo.handle.send(ThreadCommand::FollowThread {
            conversation: id.clone(),
            root: root.to_string(),
            follow,
        })
    };
    follow(true);
    followed("followed", true).await;
    reply("you asked for it").await;
    quiet("a reply", "", "you asked for it").await;
    follow(false);
    followed("no longer followed", false).await;
    reply("quiet again").await;
    room.send(RoomMessageEventContent::text_plain("the room again"))
        .await
        .unwrap();
    quiet("only the room", "quiet again", "the room again").await;

    // Writing in it follows it.
    anemo.handle.send(MessageCommand::SendText {
        conversation: id.clone(),
        body: "let me add".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: Some(root.to_string()),
    });
    followed("followed by writing", true).await;
    reply("thanks").await;
    quiet("the answer", "", "thanks").await;
    anemo.stop().await;
}

/// Someone starts a poll by its name in the specification, corrects it and
/// ends it; the user's vote in it goes by that name too.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn polls_by_their_stable_name_are_shown_and_answered() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    let mut create = create_room::v3::Request::new();
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    let anemo = Anemo::sign_in(&hs, &me);
    anemo.handle.send(RoomCommand::Join(id.0.clone()));
    expect_listed(&anemo, "joined", &id, Some(&|c| c.invite.is_none())).await;

    let text = |text: &str| serde_json::json!([{ "body": text }]);
    let poll = |question: &str| {
        serde_json::json!({
            "m.text": text(question),
            "m.poll": {
                "kind": "m.disclosed",
                "max_selections": 1,
                "question": { "m.text": text(question) },
                "answers": [
                    { "m.id": "soup", "m.text": text("Soup") },
                    { "m.id": "rice", "m.text": text("Rice") },
                ],
            },
        })
    };
    let start = room
        .send_raw("m.poll.start", poll("Lunch?"))
        .await
        .unwrap()
        .response
        .event_id;
    expect_listed(
        &anemo,
        "the poll as the latest message",
        &id,
        Some(&|c| {
            c.last_message
                .as_ref()
                .is_some_and(|m| m.contains("Lunch?"))
        }),
    )
    .await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(id.clone()));
    let the_poll = |messages: &[Message]| {
        let polls: Vec<&Message> = messages.iter().filter(|m| m.poll.is_some()).collect();
        assert!(polls.len() <= 1, "{polls:?}");
        polls.first().map(|m| (*m).clone())
    };
    let shown = expect_timeline(&anemo, "the poll", &id, the_poll).await;
    let asked = shown.poll.unwrap();
    assert_eq!(asked.question, "Lunch?");
    assert!(asked.disclosed && !asked.ended);
    assert_eq!(asked.answers[1].text, "Rice");

    let mut edit = poll("Dinner?");
    edit["m.relates_to"] = serde_json::json!({ "rel_type": "m.replace", "event_id": start });
    edit["m.new_content"] = poll("Dinner?");
    room.send_raw("m.poll.start", edit).await.unwrap();
    expect_timeline(&anemo, "the corrected poll", &id, |messages| {
        (the_poll(messages)?.poll?.question == "Dinner?").then_some(())
    })
    .await;

    let about = serde_json::json!({ "rel_type": "m.reference", "event_id": start });
    let vote = serde_json::json!({ "m.selections": ["soup"], "m.relates_to": about });
    room.send_raw("m.poll.response", vote).await.unwrap();
    anemo.handle.send(MessageCommand::VotePoll {
        conversation: id.clone(),
        message_id: shown.id,
        answers: vec!["rice".into()],
    });
    expect_timeline(&anemo, "both votes", &id, |messages| {
        let poll = the_poll(messages)?.poll?;
        let votes: Vec<_> = poll.answers.iter().map(|a| (a.votes, a.own)).collect();
        (votes == [(1, false), (1, true)]).then_some(())
    })
    .await;
    // The vote as others get it.
    let answered = tokio::time::timeout(STEP, async {
        loop {
            other.client.sync_once(Default::default()).await.unwrap();
            let messages = room.messages(MessagesOptions::backward()).await.unwrap();
            let vote = messages.chunk.iter().find_map(|e| {
                let json: serde_json::Value = e.raw().deserialize_as_unchecked().unwrap();
                (json["type"] == "m.poll.response" && json["sender"] == my_id.as_str())
                    .then_some(json)
            });
            if let Some(vote) = vote {
                break vote;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the friend never received the vote");
    assert_eq!(
        answered["content"]["m.selections"],
        serde_json::json!(["rice"])
    );

    let end = serde_json::json!({ "m.text": text("Over"), "m.relates_to": about });
    room.send_raw("m.poll.end", end).await.unwrap();
    expect_timeline(&anemo, "the end", &id, |messages| {
        the_poll(messages)?.poll?.ended.then_some(())
    })
    .await;

    // One the user started with another client is changed by that name.
    let mine = OtherDevice::sign_in(&hs, &me).await;
    mine.client.sync_once(Default::default()).await.unwrap();
    let there = mine.client.get_room(room.room_id()).unwrap();
    there.send_raw("m.poll.start", poll("Walk?")).await.unwrap();
    let own = |messages: &[Message]| {
        let own = messages.iter().rfind(|m| m.own && m.poll.is_some());
        own.map(|m| (m.id.clone(), m.poll.clone().unwrap()))
    };
    let (message_id, _) = expect_timeline(&anemo, "the user's poll", &id, own).await;
    anemo.handle.send(MessageCommand::EditPoll {
        conversation: id.clone(),
        message_id,
        poll: caelum_core::NewPoll {
            question: "Swim?".into(),
            answers: vec!["Rice".into(), "No".into()],
            max_selections: 1,
            disclosed: true,
        },
    });
    let changed = expect_timeline(&anemo, "the changed poll", &id, |messages| {
        own(messages)
            .map(|(_, poll)| poll)
            .filter(|p| p.question == "Swim?")
    })
    .await;
    let ids: Vec<&str> = changed.answers.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["rice", "1"]);
    anemo.stop().await;
}

/// Waits for a room list in which `room`'s other person has `trust`.
async fn expect_peer(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    user: &str,
    trust: IdentityTrust,
) {
    expect_listed(
        anemo,
        what,
        room,
        Some(&|c| {
            c.peer
                .as_ref()
                .is_some_and(|p| p.user_id == user && p.trust == trust)
        }),
    )
    .await
}

async fn expect_with(anemo: &Anemo, name: &str) {
    anemo
        .expect("who the verification is with", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::VerificationWith(
                VerificationPeer::User(n),
            )) if n.contains(name) => Some(()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn people_verify_each_other_and_see_identity_changes() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    register(&hs, &alice).await;
    register(&hs, &bob).await;
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    // Signing in sets up cross-signing, which verifies each first device.
    for anemo in [&alice_anemo, &bob_anemo] {
        anemo
            .expect("a verified device", |e| match e {
                BackendEvent::Encryption(EncryptionEvent::Encryption(s))
                    if s.device == DeviceTrust::Verified =>
                {
                    Some(())
                }
                _ => None,
            })
            .await;
    }
    let bob_id = format!("@{bob}:{}", hs_name(&hs).await);

    // A direct chat, joined by both, with a message so keys are exchanged.
    alice_anemo
        .handle
        .send(AccountCommand::AddContact(bob_id.clone()));
    let room = alice_anemo
        .expect("the chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_anemo,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    alice_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "shall we verify?".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_peer(
        &alice_anemo,
        "Bob unverified",
        &room,
        &bob_id,
        IdentityTrust::Unverified,
    )
    .await;

    // Alice asks; Bob accepts; both compare and confirm.
    alice_anemo
        .handle
        .send(EncryptionCommand::VerifyUser(bob_id.clone()));
    expect_with(&alice_anemo, &bob).await;
    expect_with(&bob_anemo, &alice).await;
    bob_anemo
        .stage("Alice's request", |s| {
            matches!(s, VerificationStage::Incoming { .. })
        })
        .await;
    bob_anemo.handle.send(EncryptionCommand::AcceptVerification);
    let compare = |s: &VerificationStage| matches!(s, VerificationStage::Compare { .. });
    let alice_sees = alice_anemo.stage("emojis for Alice", compare).await;
    let bob_sees = bob_anemo.stage("emojis for Bob", compare).await;
    assert_eq!(emoji_symbols(&alice_sees), emoji_symbols(&bob_sees));
    alice_anemo
        .handle
        .send(EncryptionCommand::ConfirmVerification(true));
    bob_anemo
        .handle
        .send(EncryptionCommand::ConfirmVerification(true));
    let done = |s: &VerificationStage| *s == VerificationStage::Done;
    alice_anemo.stage("verified for Alice", done).await;
    bob_anemo.stage("verified for Bob", done).await;
    expect_peer(
        &alice_anemo,
        "Bob verified",
        &room,
        &bob_id,
        IdentityTrust::Verified,
    )
    .await;

    // Bob resets his identity on another device: Alice is told it changed.
    let other = OtherDevice::sign_in(&hs, &bob).await;
    let reset = other
        .client
        .encryption()
        .recovery()
        .reset_identity()
        .await
        .unwrap()
        .expect("a reset to authorize");
    let CrossSigningResetAuthType::Uiaa(uiaa) = reset.auth_type() else {
        panic!("expected password authorization");
    };
    let auth = uiaa.as_password_auth_data(
        other.client.user_id().unwrap().to_owned().into(),
        PASSWORD.into(),
    );
    reset.reset(auth).await.unwrap();
    expect_peer(
        &alice_anemo,
        "Bob changed",
        &room,
        &bob_id,
        IdentityTrust::Changed,
    )
    .await;

    // Alice withdraws the verification and keeps chatting unverified.
    alice_anemo
        .handle
        .send(EncryptionCommand::WithdrawVerification(bob_id.clone()));
    expect_peer(
        &alice_anemo,
        "Bob unverified again",
        &room,
        &bob_id,
        IdentityTrust::Unverified,
    )
    .await;

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// The server name of the homeserver at `hs`.
async fn hs_name(hs: &str) -> String {
    let client = Client::builder().homeserver_url(hs).build().await.unwrap();
    let probe = unique("probe");
    register(hs, &probe).await;
    client
        .matrix_auth()
        .login_username(&probe, PASSWORD)
        .await
        .unwrap();
    client.user_id().unwrap().server_name().to_string()
}

/// Waits for details of `room` that `want` accepts.
async fn expect_details(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&caelum_core::ConversationDetails) -> bool,
) {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Details(d)) if d.conversation == *room && want(d) => {
                Some(())
            }
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn creating_and_managing_group_rooms() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    let carol = unique("carol");
    for user in [&alice, &bob, &carol] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let carol_id = format!("@{carol}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    let carol_anemo = Anemo::sign_in(&hs, &carol);

    // Alice creates a private room for Bob: encrypted, and hers to change.
    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Garden club".into(),
        private: true,
        invite: vec![bob_id.clone()],
        space: None,
    });
    let room = alice_anemo
        .expect("the new room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_anemo,
        "the room listed",
        &room,
        Some(&|c| {
            c.name == "Garden club" && c.encrypted && c.kind == caelum_core::ConversationKind::Group
        }),
    )
    .await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(&alice_anemo, "Alice's rights", &room, |d| {
        d.can_rename && d.can_set_topic && d.can_invite && !d.can_remove
    })
    .await;

    // Bob joins; he may invite people, as in any private room, but not
    // change it.
    expect_listed(
        &bob_anemo,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    bob_anemo
        .expect("joined", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) if *id == room => Some(()),
            _ => None,
        })
        .await;
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(&bob_anemo, "Bob's rights", &room, |d| {
        !d.can_rename && !d.can_set_topic && d.can_invite
    })
    .await;

    // Alice gives it a topic and a new name, which Bob sees.
    alice_anemo.handle.send(RoomCommand::SetTopic {
        conversation: room.clone(),
        topic: "Tomatoes and beans".into(),
    });
    expect_details(&bob_anemo, "the topic", &room, |d| {
        d.topic.as_deref() == Some("Tomatoes and beans")
    })
    .await;
    alice_anemo.handle.send(RoomCommand::Rename {
        conversation: room.clone(),
        name: "Allotment".into(),
    });
    expect_listed(
        &bob_anemo,
        "the new name",
        &room,
        Some(&|c| c.name == "Allotment"),
    )
    .await;

    // Alice invites Carol.
    alice_anemo.handle.send(RoomCommand::Invite {
        conversation: room.clone(),
        address: carol_id.clone(),
    });
    expect_listed(
        &carol_anemo,
        "Carol's invitation",
        &room,
        Some(&|c| c.invite.is_some() && c.name == "Allotment"),
    )
    .await;

    // A public room is not encrypted, and Carol joins it by its ID.
    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Open garden".into(),
        private: false,
        invite: vec![],
        space: None,
    });
    let open = alice_anemo
        .expect("the public room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_anemo,
        "the public room listed",
        &open,
        Some(&|c| c.name == "Open garden" && !c.encrypted),
    )
    .await;
    carol_anemo.handle.send(RoomCommand::Join(open.0.clone()));
    carol_anemo
        .expect("joined the public room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) if *id == open => Some(()),
            _ => None,
        })
        .await;

    for anemo in [alice_anemo, bob_anemo, carol_anemo] {
        anemo.stop().await;
    }
}

/// Waits for the space `id` among the user's, as `want` accepts it.
async fn expect_space(
    anemo: &Anemo,
    what: &str,
    id: &ConversationId,
    want: impl Fn(&caelum_core::Space) -> bool,
) {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Spaces(spaces)) => {
                spaces.iter().any(|s| s.id == *id && want(s)).then_some(())
            }
            _ => None,
        })
        .await
}

/// Waits for the rooms `space` lists, as names, `*` marking suggested ones.
async fn expect_space_rooms(anemo: &Anemo, what: &str, space: &ConversationId, want: &[&str]) {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::SpaceRooms {
                space: s, rooms, ..
            }) if s == space => rooms
                .iter()
                .map(|r| match r.suggested {
                    true => format!("{}*", r.name),
                    false => r.name.clone(),
                })
                .eq(want.iter().map(|w| w.to_string()))
                .then_some(()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_space_is_arranged_and_described() {
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let anemo = Anemo::sign_in(&hs, &alice);
    anemo.handle.send(RoomCommand::CreateSpace {
        name: "Garden".into(),
        private: true,
        invite: Vec::new(),
        space: None,
    });
    let space = anemo.ready("the space").await;
    expect_space(&anemo, "her rights in it", &space, |s| {
        s.can_set_topic && s.can_set_avatar && s.topic.is_none() && s.avatar.is_none()
    })
    .await;

    anemo.handle.send(RoomCommand::SetTopic {
        conversation: space.clone(),
        topic: "What grows".into(),
    });
    expect_space(&anemo, "its topic", &space, |s| {
        s.topic.as_deref() == Some("What grows")
    })
    .await;
    let png = anemo.dir.path().join("garden.png");
    std::fs::write(&png, PIXEL_PNG).unwrap();
    anemo.handle.send(RoomCommand::SetRoomAvatar {
        conversation: space.clone(),
        path: Some(png),
    });
    expect_space(&anemo, "its picture", &space, |s| s.avatar.is_some()).await;

    let mut rooms = Vec::new();
    for name in ["A", "B", "C"] {
        anemo.handle.send(RoomCommand::CreateRoom {
            name: name.into(),
            private: true,
            invite: Vec::new(),
            space: Some(space.clone()),
        });
        rooms.push(anemo.ready("a room in the space").await);
    }
    let [a, b, c] = &rooms[..] else {
        unreachable!()
    };
    anemo.handle.send(RoomCommand::ListSpaceRooms {
        space: space.clone(),
        more: false,
    });
    expect_space_rooms(&anemo, "the oldest first", &space, &["A", "B", "C"]).await;
    let place = |room: &ConversationId, after: Option<&ConversationId>| {
        anemo.handle.send(RoomCommand::MoveInSpace {
            space: space.clone(),
            room: room.clone(),
            after: after.cloned(),
        });
    };
    place(c, None);
    expect_space_rooms(&anemo, "the last one first", &space, &["C", "A", "B"]).await;
    // Two moves in a row, the second before the first syncs.
    place(a, Some(b));
    place(c, Some(b));
    expect_space_rooms(&anemo, "both moved", &space, &["B", "C", "A"]).await;
    let suggest = |suggested| {
        anemo.handle.send(RoomCommand::SetSuggested {
            space: space.clone(),
            room: c.clone(),
            suggested,
        });
    };
    suggest(true);
    expect_space_rooms(&anemo, "one suggested", &space, &["B", "C*", "A"]).await;
    suggest(false);
    expect_space_rooms(&anemo, "none suggested", &space, &["B", "C", "A"]).await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn spaces_are_created_inside_spaces() {
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let anemo = Anemo::sign_in(&hs, &alice);
    let mut spaces: Vec<ConversationId> = Vec::new();
    for (level, name) in ["Garden", "Beds", "Herbs"].into_iter().enumerate() {
        let parent = spaces.last().cloned();
        anemo.handle.send(RoomCommand::CreateSpace {
            name: name.into(),
            private: true,
            invite: Vec::new(),
            space: parent.clone(),
        });
        let space = anemo.ready("the space").await;
        // Each knows its level, the third as well, and may be changed.
        expect_space(&anemo, "the space at its level", &space, |s| {
            usize::from(s.level) == level && s.name == name && s.can_edit
        })
        .await;
        if let Some(parent) = parent {
            anemo.handle.send(RoomCommand::ListSpaceRooms {
                space: parent.clone(),
                more: false,
            });
            expect_space_rooms(&anemo, "it listed in its parent", &parent, &[name]).await;
        }
        spaces.push(space);
    }
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn members_of_a_space_join_its_rooms() {
    use caelum_core::JoinRule;

    let hs = homeserver();
    let (alice, bob) = (unique("alice"), unique("bob"));
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let bob_id = format!("@{bob}:{}", hs_name(&hs).await);
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);

    // Alice makes a space, and a room in it that is for its members.
    alice_anemo.handle.send(RoomCommand::CreateSpace {
        name: "Garden".into(),
        private: true,
        invite: vec![bob_id],
        space: None,
    });
    let space = alice_anemo.ready("the new space").await;
    expect_space(&alice_anemo, "her space", &space, |s| {
        s.name == "Garden" && s.can_edit && s.can_rename && s.can_invite
    })
    .await;
    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Beds".into(),
        private: true,
        invite: Vec::new(),
        space: Some(space.clone()),
    });
    let room = alice_anemo.ready("the room in the space").await;
    expect_space(&alice_anemo, "the room listed in it", &space, |s| {
        s.rooms.contains(&room)
    })
    .await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(
        &alice_anemo,
        "a room for the space's members",
        &room,
        room_settings(|r| {
            r.join_rule == JoinRule::Restricted
                && r.can_restrict
                && r.join_spaces.iter().map(|s| &s.id).eq([&space])
        }),
    )
    .await;

    // Bob is invited to the space only, and may not change it. He looks at
    // the room before he joins it.
    expect_listed(
        &bob_anemo,
        "the invitation",
        &space,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: space.clone(),
        accept: true,
    });
    expect_space(&bob_anemo, "Bob's space", &space, |s| {
        !s.can_edit && !s.can_rename
    })
    .await;
    bob_anemo
        .handle
        .send(RoomCommand::PreviewRoom(room.0.clone()));
    let preview = bob_anemo
        .expect("the room before joining", |e| match e {
            BackendEvent::Room(RoomEvent::RoomPreview { target, result }) if *target == room.0 => {
                Some(result.clone())
            }
            _ => None,
        })
        .await
        .unwrap();
    assert_eq!(preview.room.name, "Beds");
    assert_eq!(preview.room.members, 1);
    assert!(!preview.room.joined && !preview.room.space && !preview.world_readable);
    assert_eq!(preview.join_rule, Some(JoinRule::Restricted));
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    assert_eq!(bob_anemo.ready("joined without an invitation").await, room);

    // Nothing can be seen of a room that does not exist.
    let nowhere = "#nowhere-at-all:localhost";
    bob_anemo
        .handle
        .send(RoomCommand::PreviewRoom(nowhere.into()));
    let failed = bob_anemo
        .expect("no such room", |e| match e {
            BackendEvent::Room(RoomEvent::RoomPreview { target, result }) if target == nowhere => {
                Some(result.is_err())
            }
            _ => None,
        })
        .await;
    assert!(failed);

    // Alice takes the room out of the space and puts it back.
    for listed in [false, true] {
        alice_anemo.handle.send(RoomCommand::SetInSpace {
            space: space.clone(),
            room: room.clone(),
            listed,
        });
        expect_space(&alice_anemo, "the changed space", &space, |s| {
            s.rooms.contains(&room) == listed
        })
        .await;
    }
    alice_anemo.handle.send(RoomCommand::SetJoinRule {
        conversation: room.clone(),
        rule: JoinRule::KnockRestricted,
        spaces: vec![space.clone()],
    });
    expect_details(
        &alice_anemo,
        "requests to join too",
        &room,
        room_settings(|r| r.join_rule == JoinRule::KnockRestricted && r.join_spaces.len() == 1),
    )
    .await;
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// Waits for the room's member list with someone `want` accepts.
async fn expect_member(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    user: &str,
    want: impl Fn(Option<&caelum_core::Member>) -> bool,
) {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Members {
                conversation,
                members,
            }) if conversation == room && want(members.iter().find(|m| m.id == user)) => Some(()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn asking_to_join_a_room() {
    use caelum_core::{JoinRule, Membership};
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    let carol = unique("carol");
    for user in [&alice, &bob, &carol] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let carol_id = format!("@{carol}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    let carol_anemo = Anemo::sign_in(&hs, &carol);

    // Alice's room takes invitations only: joining it fails, and asks
    // nothing of her.
    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Workshop".into(),
        private: true,
        invite: vec![],
        space: None,
    });
    let room = alice_anemo
        .expect("the new room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    bob_anemo
        .expect("the join refused", |e| match e {
            BackendEvent::Error(_) => Some(()),
            BackendEvent::Done(done) => panic!("asked to join an invite-only room: {done}"),
            _ => None,
        })
        .await;

    // Once it takes requests, joining asks to join; the room is listed,
    // waiting, and Alice sees the request.
    alice_anemo.handle.send(RoomCommand::SetJoinRule {
        conversation: room.clone(),
        rule: JoinRule::Knock,
        spaces: Vec::new(),
    });
    expect_details(&alice_anemo, "requests to join", &room, |d| {
        d.room
            .as_ref()
            .is_some_and(|r| r.join_rule == JoinRule::Knock)
    })
    .await;
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    bob_anemo
        .expect("asked to join", |e| match e {
            BackendEvent::Done(done) if done.starts_with("Asked to join") => Some(()),
            BackendEvent::Error(e) => panic!("asking to join: {e}"),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_anemo,
        "the room waiting",
        &room,
        Some(&|c| c.knocked && c.invite.is_none()),
    )
    .await;
    alice_anemo
        .handle
        .send(RoomCommand::ListMembers(room.clone()));
    expect_member(&alice_anemo, "Bob asking", &room, &bob_id, |m| {
        m.is_some_and(|m| m.membership == Membership::Knocking)
    })
    .await;

    // Alice lets him in: he is invited, and joins.
    alice_anemo.handle.send(RoomCommand::Invite {
        conversation: room.clone(),
        address: bob_id.clone(),
    });
    expect_member(&alice_anemo, "Bob invited", &room, &bob_id, |m| {
        m.is_some_and(|m| m.membership == Membership::Invited)
    })
    .await;
    expect_listed(
        &bob_anemo,
        "Bob's invitation",
        &room,
        Some(&|c| !c.knocked && c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    bob_anemo
        .expect("Bob joined", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) if *id == room => Some(()),
            _ => None,
        })
        .await;

    // Carol asks too, and Alice declines: the room leaves her list.
    carol_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    expect_listed(&carol_anemo, "Carol waiting", &room, Some(&|c| c.knocked)).await;
    alice_anemo
        .handle
        .send(RoomCommand::ListMembers(room.clone()));
    expect_member(&alice_anemo, "Carol asking", &room, &carol_id, |m| {
        m.is_some_and(|m| m.membership == Membership::Knocking)
    })
    .await;
    alice_anemo.handle.send(RoomCommand::Kick {
        conversation: room.clone(),
        user: carol_id.clone(),
        reason: None,
    });
    expect_member(&alice_anemo, "Carol declined", &room, &carol_id, |m| {
        m.is_none()
    })
    .await;
    expect_listed(&carol_anemo, "Carol's request gone", &room, None).await;

    // Asking again, and taking the request back, leaves no room either.
    carol_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    expect_listed(
        &carol_anemo,
        "Carol waiting again",
        &room,
        Some(&|c| c.knocked),
    )
    .await;
    carol_anemo
        .handle
        .send(ConversationCommand::LeaveConversation(room.clone()));
    expect_listed(&carol_anemo, "Carol's request taken back", &room, None).await;

    for anemo in [alice_anemo, bob_anemo, carol_anemo] {
        anemo.stop().await;
    }
}

/// Someone the user never verified resets their identity: the open chat
/// reports it until the user acknowledges it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn identity_resets_of_unverified_people_are_reported() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    register(&hs, &alice).await;
    register(&hs, &bob).await;
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    let bob_id = format!("@{bob}:{}", hs_name(&hs).await);

    alice_anemo
        .handle
        .send(AccountCommand::AddContact(bob_id.clone()));
    let room = alice_anemo
        .expect("the chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_anemo,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    alice_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "hello".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_peer(
        &alice_anemo,
        "Bob known",
        &room,
        &bob_id,
        IdentityTrust::Unverified,
    )
    .await;

    // Bob resets his identity on another device.
    let other = OtherDevice::sign_in(&hs, &bob).await;
    let reset = other
        .client
        .encryption()
        .recovery()
        .reset_identity()
        .await
        .unwrap()
        .expect("a reset to authorize");
    let CrossSigningResetAuthType::Uiaa(uiaa) = reset.auth_type() else {
        panic!("expected password authorization");
    };
    let auth = uiaa.as_password_auth_data(
        other.client.user_id().unwrap().to_owned().into(),
        PASSWORD.into(),
    );
    reset.reset(auth).await.unwrap();
    let changes =
        expect_identity_changes(&alice_anemo, "Bob's reset", &room, |c| !c.is_empty()).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].user_id, bob_id);
    assert!(!changes[0].verified_before);

    // Alice acknowledges it, and the warning goes.
    alice_anemo
        .handle
        .send(EncryptionCommand::AcceptIdentity(bob_id.clone()));
    expect_identity_changes(&alice_anemo, "the warning gone", &room, |c| c.is_empty()).await;

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

async fn expect_identity_changes(
    anemo: &Anemo,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[IdentityChange]) -> bool,
) -> Vec<IdentityChange> {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Encryption(EncryptionEvent::IdentityChanges {
                conversation,
                changes,
            }) if conversation == room && want(changes) => Some(changes.clone()),
            _ => None,
        })
        .await
}

/// A new device without the recovery key resets the user's encryption,
/// with the account password, and gets a new key that works on the next
/// device; the old one no longer does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_lost_recovery_key_is_reset_on_a_new_device() {
    let hs = homeserver();
    let user = unique("lostkey");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let old_key = other.client.encryption().recovery().enable().await.unwrap();

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    anemo.handle.send(EncryptionCommand::ResetRecovery {
        password: None,
        passphrase: None,
    });
    assert_eq!(
        reset_needs(&anemo, "the password asked for").await,
        ResetAuth::Password { retry: false }
    );
    anemo.handle.send(EncryptionCommand::ResetRecovery {
        password: Some("not the password".into()),
        passphrase: None,
    });
    assert_eq!(
        reset_needs(&anemo, "a wrong password refused").await,
        ResetAuth::Password { retry: true }
    );
    anemo.handle.send(EncryptionCommand::ResetRecovery {
        password: Some(PASSWORD.into()),
        passphrase: None,
    });
    let new_key = expect_recovery_key(&anemo).await;
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    anemo.stop().await;

    expect_keys_on_a_new_device(&hs, &user, &old_key, &new_key).await;
}

/// A verified device makes a new recovery key without resetting anything
/// else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_verified_device_makes_a_new_recovery_key() {
    let hs = homeserver();
    let user = unique("newkey");
    register(&hs, &user).await;
    let first = Anemo::sign_in(&hs, &user);
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    // The passphrases chosen unlock what the keys do.
    let (old, new) = ("an old sentence of words", "a new sentence of words");
    first.handle.send(EncryptionCommand::EnableRecovery {
        passphrase: Some(old.into()),
    });
    let old_key = expect_recovery_key(&first).await;
    first.handle.send(EncryptionCommand::ResetRecovery {
        password: None,
        passphrase: Some(new.into()),
    });
    let new_key = first
        .expect("a new key", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(key)) => Some(key.clone()),
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(auth)) => {
                panic!("a verified device was asked for {auth:?}")
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("resetting the key: {reason}")
            }
            _ => None,
        })
        .await;
    assert_ne!(old_key, new_key);
    first.stop().await;

    expect_keys_on_a_new_device(&hs, &user, &old_key, &new_key).await;
    expect_keys_on_a_new_device(&hs, &user, old, new).await;
}

async fn reset_needs(anemo: &Anemo, what: &str) -> ResetAuth {
    anemo
        .expect(what, |e| match e {
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(auth)) => Some(auth.clone()),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("{what}: {reason}")
            }
            _ => None,
        })
        .await
}

async fn expect_recovery_key(anemo: &Anemo) -> String {
    anemo
        .expect("a recovery key", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(key)) => Some(key.clone()),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                panic!("recovery: {reason}")
            }
            _ => None,
        })
        .await
}

/// On a new device, `old_key` no longer unlocks recovery and `new_key`
/// does.
async fn expect_keys_on_a_new_device(hs: &str, user: &str, old_key: &str, new_key: &str) {
    let next = Anemo::sign_in(hs, user);
    next.expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    next.handle.send(EncryptionCommand::Recover(old_key.into()));
    next.expect("the old key refused", |e| match e {
        BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(_)) => Some(()),
        BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked) => {
            panic!("the old key still works")
        }
        _ => None,
    })
    .await;
    next.handle.send(EncryptionCommand::Recover(new_key.into()));
    next.expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    next.stop().await;
}

/// The keys of messages go to a file, and from there to a device that has
/// no other way to them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test homeserver; see the module docs"]
async fn message_keys_go_to_another_device_in_a_file() {
    let hs = homeserver();
    let user = unique("keys");
    register(&hs, &user).await;
    let first = Anemo::sign_in(&hs, &user);
    first.handle.send(RoomCommand::CreateRoom {
        name: "Notes".into(),
        private: true,
        invite: Vec::new(),
        space: None,
    });
    let room = first.ready("the room").await;
    first
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    first.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "buy bread".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&first, "the message sent", &room, |messages| {
        messages
            .iter()
            .any(|m| m.body == "buy bread" && m.state == MessageState::Sent)
            .then_some(())
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.txt");
    first.handle.send(EncryptionCommand::ExportKeys {
        path: path.clone(),
        passphrase: "over the hills".into(),
    });
    let exported = first
        .expect("the keys saved", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::KeysExported(result)) => Some(result.clone()),
            _ => None,
        })
        .await;
    assert_eq!(exported, Ok(path.clone()));
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.starts_with("-----BEGIN MEGOLM SESSION DATA-----"));
    first.stop().await;

    let second = Anemo::sign_in(&hs, &user);
    expect_listed(&second, "the room there", &room, Some(&|_| true)).await;
    second
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_timeline(&second, "a message without its key", &room, |messages| {
        messages
            .iter()
            .any(|m| m.kind == MessageKind::Undecryptable)
            .then_some(())
    })
    .await;
    let imported = async |path: &std::path::Path, passphrase: &str| {
        second.handle.send(EncryptionCommand::ImportKeys {
            path: path.to_owned(),
            passphrase: passphrase.into(),
        });
        second
            .expect("the file read", |e| match e {
                BackendEvent::Encryption(EncryptionEvent::KeysImported(result)) => {
                    Some(result.clone())
                }
                _ => None,
            })
            .await
    };
    let refused = imported(&path, "far away").await.unwrap_err();
    assert!(refused.contains("passphrase"), "{refused}");
    let other = dir.path().join("other.txt");
    std::fs::write(&other, "a shopping list").unwrap();
    let refused = imported(&other, "far away").await.unwrap_err();
    assert!(refused.contains("no message keys"), "{refused}");
    assert_eq!(imported(&path, "over the hills").await, Ok(1));
    // The open room shows it by itself.
    second
        .expect("the message readable", |e| match e {
            BackendEvent::Timeline(
                TimelineEvent::TimelineReset { messages, .. }
                | TimelineEvent::MessagesUpserted { messages, .. },
            ) => messages.iter().any(|m| m.body == "buy bread").then_some(()),
            _ => None,
        })
        .await;
    assert_eq!(imported(&path, "over the hills").await, Ok(0));
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test homeserver; see the module docs"]
async fn a_search_goes_on_to_the_start_of_a_room() {
    let hs = homeserver();
    let user = unique("further");
    register(&hs, &user).await;
    let first = Anemo::sign_in(&hs, &user);
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    first
        .handle
        .send(EncryptionCommand::EnableRecovery { passphrase: None });
    let key = expect_recovery_key(&first).await;
    first.handle.send(RoomCommand::CreateRoom {
        name: "Kitchen".into(),
        private: true,
        invite: Vec::new(),
        space: None,
    });
    let room = first.ready("the room").await;
    first
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    let say = async |body: String| {
        first.handle.send(MessageCommand::SendText {
            conversation: room.clone(),
            body: body.clone(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
        first
            .expect("a message sent", |e| match e {
                BackendEvent::Timeline(
                    TimelineEvent::TimelineReset { messages, .. }
                    | TimelineEvent::MessagesUpserted { messages, .. },
                ) => messages
                    .iter()
                    .find(|m| m.body == body && m.state == MessageState::Sent)
                    .cloned(),
                _ => None,
            })
            .await
    };
    say("Tomato soup".into()).await;
    let edited = say("plain bread".into()).await;
    // More than one page, and more than one key.
    for n in 0..130 {
        say(format!("filler {n}")).await;
    }
    first.handle.send(MessageCommand::EditMessage {
        conversation: room.clone(),
        message_id: edited.id,
        body: "bread, then more soup".into(),
    });
    first
        .expect("the edit", |e| match e {
            BackendEvent::Timeline(
                TimelineEvent::TimelineReset { messages, .. }
                | TimelineEvent::MessagesUpserted { messages, .. },
            ) => messages.iter().any(|m| m.edited).then_some(()),
            _ => None,
        })
        .await;
    // Its keys go to the backup with one of its next syncs.
    let other = OtherDevice::sign_in(&hs, &user).await;
    tokio::time::timeout(STEP, async {
        use matrix_sdk::ruma::api::client::backup::get_latest_backup_info::v3::Request;
        while other.client.send(Request::new()).await.unwrap().count < 2_u8.into() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the keys were not backed up");
    first.stop().await;

    let second = Anemo::sign_in(&hs, &user);
    second
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    second.handle.send(EncryptionCommand::Recover(key));
    second
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    // Started again, it believes it has the last months already.
    let (dir, account) = second.stop_keeping_data().await;
    let matrix = dir.path().join("accounts").join(&account.0).join("matrix");
    let now = caelum_core::now_ms().to_string();
    std::fs::write(matrix.join("search-filled"), now).unwrap();
    let second = Anemo::restore(dir, account);
    expect_listed(&second, "the room there", &room, Some(&|_| true)).await;
    second
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    second
        .expect("the newest messages", |e| match e {
            BackendEvent::Timeline(
                TimelineEvent::TimelineReset { messages, .. }
                | TimelineEvent::MessagesUpserted { messages, .. },
            ) => messages
                .iter()
                .any(|m| m.body == "filler 129")
                .then_some(()),
            _ => None,
        })
        .await;
    second.handle.send(ConversationCommand::Search {
        conversation: room.clone(),
        query: "soup".into(),
    });
    let messages = second
        .expect("the first answer", |e| match e {
            BackendEvent::Timeline(TimelineEvent::SearchResults { messages, .. }) => {
                Some(messages.clone())
            }
            _ => None,
        })
        .await;
    assert!(messages.is_empty(), "found without going on: {messages:?}");
    second.handle.send(ConversationCommand::SearchFurther {
        conversation: room.clone(),
        query: "soup".into(),
        known: Vec::new(),
    });
    let mut found = Vec::new();
    let whole = second
        .expect("the end of the search", |e| match e {
            BackendEvent::Timeline(TimelineEvent::SearchedFurther {
                messages,
                whole,
                done,
                error,
                ..
            }) => {
                assert_eq!(*error, None);
                found.extend(messages.iter().map(|m| m.body.clone()));
                done.then_some(*whole)
            }
            _ => None,
        })
        .await;
    found.sort();
    assert_eq!(found, ["Tomato soup", "bread, then more soup"]);
    assert!(whole);
    second.stop().await;
}

/// With the setting on, a room's history loads to its start by itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn whole_histories_load_to_be_searched() {
    let hs = homeserver();
    let user = unique("history");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let mut create = create_room::v3::Request::new();
    create.name = Some("Kitchen".into());
    let room = other.client.create_room(create).await.unwrap();
    let id = ConversationId(room.room_id().to_string());
    let say = async |body: String| {
        room.send(RoomMessageEventContent::text_plain(body))
            .await
            .unwrap();
    };
    say("Tomato soup".into()).await;
    for n in 0..150 {
        say(format!("filler {n}")).await;
    }
    let anemo = Anemo::sign_in(&hs, &user);
    expect_listed(&anemo, "the room", &id, Some(&|_| true)).await;
    // Started again, it believes it has the last months already.
    let (dir, account) = anemo.stop_keeping_data().await;
    let matrix = dir.path().join("accounts").join(&account.0).join("matrix");
    let now = caelum_core::now_ms().to_string();
    std::fs::write(matrix.join("search-filled"), now).unwrap();
    let anemo = Anemo::restore(dir, account);
    expect_listed(&anemo, "the room there", &id, Some(&|_| true)).await;
    let search = async || {
        anemo.handle.send(ConversationCommand::Search {
            conversation: id.clone(),
            query: "soup".into(),
        });
        anemo
            .expect("an answer", |e| match e {
                BackendEvent::Timeline(TimelineEvent::SearchResults { messages, note, .. }) => {
                    Some((messages.len(), note.clone().unwrap()))
                }
                _ => None,
            })
            .await
    };
    // The room is listed a little before the whole list has loaded, which is
    // when it looks at how far back it has messages.
    tokio::time::timeout(STEP, async {
        loop {
            let (found, note) = search().await;
            assert_eq!(found, 0, "{note}");
            if note == "Searched the messages of about the last three months." {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("it does not believe it has the last months");
    anemo.handle.send(AccountCommand::SetLoadsHistory(true));
    anemo
        .expect("the setting", |e| match e {
            BackendEvent::Account(AccountEvent::LoadsHistory(true)) => Some(()),
            _ => None,
        })
        .await;
    tokio::time::timeout(STEP, async {
        while search().await != (1, "Searched all messages of this chat.".into()) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the history did not load");
    anemo.stop().await;
}

/// The other device scans the QR code Anemo shows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn another_device_scans_the_qr_code() {
    qr_verification(true).await;
}

/// Anemo shows a QR code, but the user compares emojis instead.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn emojis_instead_of_the_qr_code() {
    qr_verification(false).await;
}

async fn qr_verification(scan: bool) {
    let hs = homeserver();
    let user = unique("qr");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let anemo = Anemo::sign_in(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    anemo.handle.send(EncryptionCommand::StartVerification);
    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    // The other device has a camera: it can scan, and show emojis.
    request
        .accept_with_methods(vec![
            VerificationMethod::SasV1,
            VerificationMethod::QrCodeScanV1,
            VerificationMethod::ReciprocateV1,
        ])
        .await
        .unwrap();
    let shown = anemo
        .stage("the QR code", |s| {
            matches!(s, VerificationStage::ShowQr { .. })
        })
        .await;
    let VerificationStage::ShowQr { width, modules, .. } = shown else {
        unreachable!()
    };

    if scan {
        let data = QrVerificationData::from_bytes(read_qr(width, &modules)).unwrap();
        let qr = request
            .scan_qr_code(data)
            .await
            .unwrap()
            .expect("a QR verification");
        anemo
            .stage("the scan", |s| *s == VerificationStage::QrScanned)
            .await;
        anemo
            .handle
            .send(EncryptionCommand::ConfirmVerification(true));
        anemo
            .stage("the confirmation", |s| *s == VerificationStage::QrConfirmed)
            .await;
        anemo.stage("done", |s| *s == VerificationStage::Done).await;
        let mut changes = qr.changes();
        while !matches!(qr.state(), QrVerificationState::Done { .. }) {
            let state = tokio::time::timeout(STEP, changes.next())
                .await
                .expect("the other device finishing")
                .expect("QR changes");
            assert!(
                !matches!(state, QrVerificationState::Cancelled(_)),
                "{state:?}"
            );
        }
    } else {
        let other_side = tokio::spawn(other_side(request, false));
        anemo.handle.send(EncryptionCommand::VerifyWithEmojis);
        let compare = anemo
            .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
            .await;
        anemo
            .handle
            .send(EncryptionCommand::ConfirmVerification(true));
        anemo.stage("done", |s| *s == VerificationStage::Done).await;
        let theirs = tokio::time::timeout(STEP, other_side)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(emoji_symbols(&compare), theirs);
    }
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    anemo.stop().await;
}

/// Anemo scans the code of a device that cannot scan, such as Element on
/// a computer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn anemo_scans_the_other_devices_code() {
    anemo_scans(false).await;
}

/// Both devices can scan; Anemo scans the other's code rather than
/// showing its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn anemo_scans_instead_of_showing() {
    anemo_scans(true).await;
}

/// A code whose keys differ from the ones Anemo knows ends the
/// verification: someone may be showing their own code.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_code_with_other_keys_cancels() {
    let hs = homeserver();
    let user = unique("scanbad");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;
    let anemo = Anemo::sign_in_with_camera(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    anemo.handle.send(EncryptionCommand::StartVerification);
    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    request
        .accept_with_methods(vec![
            VerificationMethod::QrCodeShowV1,
            VerificationMethod::ReciprocateV1,
        ])
        .await
        .unwrap();
    anemo
        .stage("scanning", |s| *s == VerificationStage::ScanQr)
        .await;
    let theirs = request.generate_qr_code().await.unwrap().unwrap();
    let mut code = theirs.to_bytes().unwrap();
    // Two Ed25519 keys follow the flow ID: swapped, both are real keys but
    // not the ones Anemo expects.
    let keys = 10 + usize::from(u16::from_be_bytes([code[8], code[9]]));
    let (first, rest) = code[keys..].split_at_mut(32);
    first.swap_with_slice(&mut rest[..32]);
    anemo.handle.send(EncryptionCommand::ScannedQr(code));
    let cancelled = anemo
        .expect("the verification cancelled", |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Verification(
                VerificationStage::Cancelled(reason),
            )) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(cancelled.contains("does not match"), "{cancelled}");
    let mut changes = request.changes();
    while !request.is_cancelled() {
        tokio::time::timeout(STEP, changes.next())
            .await
            .expect("the other device seeing the cancellation");
    }
    anemo.stop().await;
}

async fn anemo_scans(other_scans: bool) {
    let hs = homeserver();
    let user = unique("scan");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let anemo = Anemo::sign_in_with_camera(&hs, &user);
    anemo
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    anemo.handle.send(EncryptionCommand::StartVerification);
    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    let mut methods = vec![
        VerificationMethod::SasV1,
        VerificationMethod::QrCodeShowV1,
        VerificationMethod::ReciprocateV1,
    ];
    if other_scans {
        methods.push(VerificationMethod::QrCodeScanV1);
    }
    request.accept_with_methods(methods).await.unwrap();
    if other_scans {
        anemo
            .stage("Anemo's code, and scanning", |s| {
                matches!(s, VerificationStage::ShowQr { scan: true, .. })
            })
            .await;
    } else {
        anemo
            .stage("scanning", |s| *s == VerificationStage::ScanQr)
            .await;
    }
    let theirs = request
        .generate_qr_code()
        .await
        .unwrap()
        .expect("the other device shows a code");

    // Something else in front of the camera changes nothing, nor does a
    // code from another verification.
    let mut stale = theirs.to_bytes().unwrap();
    stale[10] ^= 1;
    for (code, refusal) in [
        (b"https://example.org".to_vec(), "not a verification code"),
        (stale, "from another verification"),
    ] {
        anemo.handle.send(EncryptionCommand::ScannedQr(code));
        let reason = anemo
            .expect("the wrong code refused", |e| match e {
                BackendEvent::Error(reason) => Some(reason.clone()),
                _ => None,
            })
            .await;
        assert!(reason.contains(refusal), "{reason}");
    }

    anemo
        .handle
        .send(EncryptionCommand::ScannedQr(theirs.to_bytes().unwrap()));
    anemo
        .stage("the scan", |s| *s == VerificationStage::ScannedTheirs)
        .await;
    // The other device sees the scan, and its user confirms it.
    let mut changes = theirs.changes();
    while !matches!(theirs.state(), QrVerificationState::Scanned) {
        let state = tokio::time::timeout(STEP, changes.next())
            .await
            .expect("the other device seeing the scan")
            .expect("QR changes");
        assert!(
            !matches!(state, QrVerificationState::Cancelled(_)),
            "{state:?}"
        );
    }
    theirs.confirm().await.unwrap();
    anemo.stage("done", |s| *s == VerificationStage::Done).await;
    anemo
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    anemo.stop().await;
}

/// A Matrix push gateway on this machine, as a UnifiedPush server has: it
/// answers discovery and hands over the pushes the homeserver sends it.
async fn push_gateway() -> (String, mpsc::UnboundedReceiver<serde_json::Value>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, pushes) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve_gateway(stream, tx.clone()));
        }
    });
    (base, pushes)
}

async fn serve_gateway(
    stream: tokio::net::TcpStream,
    pushes: mpsc::UnboundedSender<serde_json::Value>,
) {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::io::BufReader::new(stream);
    loop {
        let mut request = String::new();
        if stream.read_line(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let answer = if request.starts_with("POST") {
            let _ = pushes.send(serde_json::from_slice(&body).unwrap());
            r#"{"rejected":[]}"#
        } else {
            r#"{"unifiedpush":{"gateway":"matrix"}}"#
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
            answer.len()
        );
        stream
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }
}

/// Waits until the user's pushers include one for `endpoint` (or, with
/// `None`, none of Anemo's), and returns it.
async fn expect_pusher(client: &Client, endpoint: Option<&str>) -> Option<serde_json::Value> {
    use matrix_sdk::ruma::api::client::push::get_pushers;
    tokio::time::timeout(STEP, async {
        loop {
            let pushers = client
                .send(get_pushers::v3::Request::new())
                .await
                .unwrap()
                .pushers;
            let ours = pushers
                .iter()
                .find(|p| p.ids.app_id == "im.caelum.anemo")
                .map(|p| serde_json::to_value(p).unwrap());
            match (endpoint, ours) {
                (Some(endpoint), Some(p)) if p["pushkey"] == endpoint => return Some(p),
                (None, None) => return None,
                _ => tokio::time::sleep(Duration::from_millis(300)).await,
            }
        }
    })
    .await
    .expect("the pusher")
}

/// A browser's pusher names its gateway and carries the keys to encrypt
/// pushes with, which the homeserver hands to the gateway each time.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn a_browsers_pusher_carries_its_keys() {
    let hs = homeserver();
    let (alice, bob) = (unique("alice"), unique("bob"));
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let (gateway, mut pushes) = push_gateway().await;
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let alice_other = Client::builder().homeserver_url(&hs).build().await.unwrap();
    alice_other
        .matrix_auth()
        .login_username(&alice, PASSWORD)
        .await
        .unwrap();
    let endpoint = |name: &str| PushEndpoint {
        url: format!("https://push.example.org/{name}"),
        keys: Some(caelum_core::PushKeys {
            p256dh: format!("public-{name}"),
            auth: format!("auth-{name}"),
        }),
        gateway: Some(format!("{gateway}/_matrix/push/v1/notify")),
    };
    let set = |endpoint| {
        let command = BackendCommand::SetPush(endpoint);
        alice_anemo.handle.send(command);
    };
    set(Some(endpoint("one")));
    expect_pusher(&alice_other, Some("public-one")).await;
    // Subscribed anew, the earlier pusher goes.
    set(Some(endpoint("two")));
    let pusher = expect_pusher(&alice_other, Some("public-two")).await;
    let data = &pusher.unwrap()["data"];
    assert_eq!(data["endpoint"], "https://push.example.org/two");
    assert_eq!(data["auth"], "auth-two");
    assert_eq!(data["format"], "event_id_only");

    // The gateway gets them with each push.
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    bob_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Browsers".into(),
        private: true,
        invite: vec![alice_other.user_id().unwrap().to_string()],
        space: None,
    });
    let push = tokio::time::timeout(STEP, pushes.recv())
        .await
        .expect("a push for the invitation")
        .unwrap();
    let device = &push["notification"]["devices"][0];
    assert_eq!(device["pushkey"], "public-two", "{push}");
    assert_eq!(device["data"]["endpoint"], data["endpoint"], "{push}");
    assert_eq!(device["data"]["auth"], data["auth"], "{push}");

    set(None);
    expect_pusher(&alice_other, None).await;
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn pushes_name_what_notified_while_away() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let (gateway, mut pushes) = push_gateway().await;
    // The endpoint's host has its own gateway, which discovery finds.
    let endpoint = format!("{gateway}/up/{alice}?up=1");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    alice_anemo
        .handle
        .send(BackendCommand::SetPush(Some(PushEndpoint {
            url: endpoint.clone(),
            keys: None,
            gateway: None,
        })));
    // Another of Alice's devices lists her pushers.
    let alice_other = Client::builder().homeserver_url(&hs).build().await.unwrap();
    alice_other
        .matrix_auth()
        .login_username(&alice, PASSWORD)
        .await
        .unwrap();
    let alice_id = alice_other.user_id().unwrap().to_string();
    let pusher = expect_pusher(&alice_other, Some(&endpoint)).await.unwrap();
    assert_eq!(pusher["kind"], "http", "{pusher}");
    assert_eq!(
        pusher["data"]["url"],
        format!("{gateway}/_matrix/push/v1/notify"),
        "{pusher}"
    );
    assert_eq!(pusher["data"]["format"], "event_id_only", "{pusher}");

    // Bob makes a private, encrypted room for Alice, and she joins.
    bob_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Night owls".into(),
        private: true,
        invite: vec![alice_id],
        space: None,
    });
    let room = bob_anemo
        .expect("the new room", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_anemo,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    alice_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    expect_listed(&alice_anemo, "joined", &room, Some(&|c| c.invite.is_none())).await;

    // Alice's app is closed when Bob writes; her server pushes.
    let (alice_dir, alice_account) = alice_anemo.stop_keeping_data().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    while pushes.try_recv().is_ok() {}
    bob_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "Are you awake?".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let push = tokio::time::timeout(STEP, async {
        loop {
            let push = pushes.recv().await.unwrap();
            if push["notification"]["room_id"] == room.0.as_str()
                && push["notification"]["event_id"].is_string()
            {
                return push;
            }
        }
    })
    .await
    .expect("the push");
    let notification = &push["notification"];
    assert_eq!(notification["devices"][0]["pushkey"], endpoint, "{push}");
    // Only the IDs: nothing of the message reaches the gateway.
    for field in ["content", "sender", "type", "room_name"] {
        assert!(notification.get(field).is_none(), "{field} in {push}");
    }

    // The push wakes the app long after the message, too late for the
    // sync to notify it: only the push can.
    tokio::time::sleep(Duration::from_secs(62)).await;
    let alice_anemo = Anemo::restore(alice_dir, alice_account);
    alice_anemo
        .handle
        .send(BackendCommand::Pushed(serde_json::to_vec(&push).unwrap()));
    let notified = expect_notification(&alice_anemo, "the pushed message", &room, None).await;
    assert_eq!(notified.text, "Are you awake?");
    assert_eq!(notified.title, "Night owls");
    assert_eq!(notified.sender.as_deref(), Some(bob.as_str()));

    // Push stops when asked.
    alice_anemo.handle.send(BackendCommand::SetPush(None));
    assert_eq!(expect_pusher(&alice_other, None).await, None);
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// Without the pushes for them, as when they expired while the phone was
/// off, messages from meanwhile notify once a session starts for that.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn messages_from_while_away_notify_without_their_push() {
    use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
    use matrix_sdk::ruma::events::receipt::ReceiptThread;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    let alice_other = Client::builder().homeserver_url(&hs).build().await.unwrap();
    alice_other
        .matrix_auth()
        .login_username(&alice, PASSWORD)
        .await
        .unwrap();
    let alice_id = alice_other.user_id().unwrap().to_string();
    let mut rooms = Vec::new();
    for (name, private) in [("Night owls", true), ("Early birds", false)] {
        bob_anemo.handle.send(RoomCommand::CreateRoom {
            name: name.into(),
            private,
            invite: vec![alice_id.clone()],
            space: None,
        });
        let room = bob_anemo.ready("the new room").await;
        expect_listed(
            &alice_anemo,
            "the invitation",
            &room,
            Some(&|c| c.invite.is_some()),
        )
        .await;
        alice_anemo.handle.send(ConversationCommand::AnswerInvite {
            conversation: room.clone(),
            accept: true,
        });
        expect_listed(&alice_anemo, "joined", &room, Some(&|c| c.invite.is_none())).await;
        // The default for a larger room is mentions only on some servers.
        alice_anemo.handle.send(ConversationCommand::SetNotify {
            conversation: room.clone(),
            level: NotifyLevel::All,
        });
        rooms.push(room);
    }
    let [owls, birds] = &rooms[..] else {
        unreachable!()
    };
    tokio::time::sleep(Duration::from_secs(3)).await;

    let (alice_dir, alice_account) = alice_anemo.stop_keeping_data().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let say = |room: &ConversationId, body: &str| MessageCommand::SendText {
        conversation: room.clone(),
        body: body.into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    };
    bob_anemo.handle.send(say(owls, "Are you awake?"));
    bob_anemo.handle.send(say(owls, "Never mind."));
    bob_anemo.handle.send(say(birds, "Good morning"));
    // She reads the other room elsewhere.
    alice_other.sync_once(Default::default()).await.unwrap();
    let id = matrix_sdk::ruma::RoomId::parse(&birds.0).unwrap();
    let read = tokio::time::timeout(STEP, async {
        loop {
            let options = matrix_sdk::room::MessagesOptions::backward();
            let page = alice_other.get_room(&id).unwrap().messages(options).await;
            let page = page.unwrap();
            let last = page.chunk.iter().find(|event| {
                let raw = event.raw();
                raw.get_field::<RoomMessageEventContent>("content")
                    .is_ok_and(|c| c.is_some_and(|c| c.body() == "Good morning"))
            });
            if let Some(last) = last {
                return last.event_id().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    alice_other
        .get_room(&id)
        .unwrap()
        .send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, read)
        .await
        .unwrap();

    // Too late for the sync to notify them.
    tokio::time::sleep(Duration::from_secs(62)).await;
    let alice_anemo = Anemo::restore(alice_dir, alice_account);
    alice_anemo.handle.send(BackendCommand::Pushed(Vec::new()));
    let mut said = Vec::new();
    while let Ok(event) =
        tokio::time::timeout(Duration::from_secs(15), alice_anemo.events.recv()).await
    {
        if let (_, BackendEvent::Notify(notification)) = event.unwrap() {
            said.push((notification.title, notification.text));
        }
    }
    let owls = |text: &str| ("Night owls".to_owned(), text.to_owned());
    assert_eq!(said, [owls("Are you awake?"), owls("Never mind.")]);
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

impl Anemo {
    async fn ready(&self, what: &str) -> ConversationId {
        self.expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await
    }

    async fn members(
        &self,
        what: &str,
        room: &ConversationId,
        want: impl Fn(&[caelum_core::Member]) -> bool,
    ) {
        self.expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Members {
                conversation,
                members,
            }) if conversation == room && want(members) => Some(()),
            _ => None,
        })
        .await
    }

    async fn done(&self, what: &str) {
        self.expect(what, |e| match e {
            BackendEvent::Done(_) => Some(()),
            _ => None,
        })
        .await
    }
}

fn room_settings(
    want: impl Fn(&caelum_core::RoomSettings) -> bool,
) -> impl Fn(&caelum_core::ConversationDetails) -> bool {
    move |d| d.room.as_ref().is_some_and(&want)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn registering_creates_the_account_and_signs_in() {
    let hs = homeserver();
    let user = unique("newcomer");
    let anemo = Anemo::register_new(&hs, &user);
    let id = anemo
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
            _ => None,
        })
        .await;
    assert!(id.starts_with(&format!("@{user}:")), "{id}");
    anemo.stop().await;

    // The name is someone's now.
    let again = Anemo::register_new(&hs, &user);
    let reason = again
        .expect("the refusal", |e| match e {
            BackendEvent::LoginFailed(reason) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(reason.contains("taken"), "{reason}");
    // The account signs in like any other.
    Anemo::sign_in(&hs, &user)
        .expect("signed in with the password", |e| match e {
            BackendEvent::LoggedIn { .. } => Some(()),
            _ => None,
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn rooms_are_filed_marked_unread_and_pinned() {
    use caelum_core::ConversationTag;
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let anemo = Anemo::sign_in(&hs, &alice);
    anemo.handle.send(RoomCommand::CreateRoom {
        name: "Notes".into(),
        private: false,
        invite: Vec::new(),
        space: None,
    });
    let room = anemo.ready("the new room").await;
    expect_listed(&anemo, "the room", &room, Some(&|c| !c.favourite)).await;

    let tag = |tag, on| {
        BackendCommand::Conversation(ConversationCommand::SetTag {
            conversation: room.clone(),
            tag,
            on,
        })
    };
    anemo.handle.send(tag(ConversationTag::Favourite, true));
    expect_listed(&anemo, "a favourite", &room, Some(&|c| c.favourite)).await;
    anemo
        .handle
        .send(tag(ConversationTag::User("Work".into()), true));
    expect_listed(
        &anemo,
        "in Work",
        &room,
        Some(&|c| c.tags == ["Work"] && c.favourite),
    )
    .await;
    // Low priority and favourite exclude each other.
    anemo.handle.send(tag(ConversationTag::LowPriority, true));
    expect_listed(
        &anemo,
        "low priority",
        &room,
        Some(&|c| c.low_priority && !c.favourite),
    )
    .await;
    anemo
        .handle
        .send(tag(ConversationTag::User("Work".into()), false));
    expect_listed(&anemo, "out of Work", &room, Some(&|c| c.tags.is_empty())).await;

    anemo.handle.send(ConversationCommand::SetMarkedUnread {
        conversation: room.clone(),
        unread: true,
    });
    expect_listed(&anemo, "marked unread", &room, Some(&|c| c.marked_unread)).await;
    // Reading it clears the mark.
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    anemo
        .handle
        .send(ConversationCommand::MarkRead(room.clone()));
    expect_listed(&anemo, "read again", &room, Some(&|c| !c.marked_unread)).await;

    anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "pin me".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let event_id = expect_timeline(&anemo, "the sent message", &room, |messages| {
        messages
            .iter()
            .find(|m| m.body == "pin me")
            .and_then(|m| m.event_id.clone())
    })
    .await;
    expect_details(
        &anemo,
        "the right to pin",
        &room,
        room_settings(|r| r.can_pin && r.pinned.is_empty()),
    )
    .await;
    anemo.handle.send(RoomCommand::SetPinned {
        conversation: room.clone(),
        event_id: event_id.clone(),
        pinned: true,
    });
    expect_details(
        &anemo,
        "pinned",
        &room,
        room_settings(|r| r.pinned == [event_id.clone()]),
    )
    .await;
    anemo
        .expect("the pinned message", |e| match e {
            BackendEvent::Room(RoomEvent::Pinned {
                conversation,
                messages,
            }) if *conversation == room && messages.iter().any(|m| m.body == "pin me") => Some(()),
            _ => None,
        })
        .await;
    anemo.handle.send(RoomCommand::SetPinned {
        conversation: room.clone(),
        event_id,
        pinned: false,
    });
    expect_details(
        &anemo,
        "unpinned",
        &room,
        room_settings(|r| r.pinned.is_empty()),
    )
    .await;
    anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn moderators_manage_members_addresses_and_access() {
    use caelum_core::{HistoryVisibility, JoinRule, Membership, ReportTarget};
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let alice_id = format!("@{alice}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);

    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Town square".into(),
        private: false,
        invite: Vec::new(),
        space: None,
    });
    let room = alice_anemo.ready("the new room").await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(
        &alice_anemo,
        "the owner's settings",
        &room,
        room_settings(|r| {
            r.join_rule == JoinRule::Public
                && r.can_change_aliases
                && r.can_change_join_rule
                && !r.encrypted
                && r.can_encrypt
                && r.can_kick(0)
                && r.can_ban(0)
                && r.can_delete_others()
        }),
    )
    .await;

    // Addresses: the first is the main one.
    let name = unique("town");
    let main = format!("#{name}:{server}");
    alice_anemo.handle.send(RoomCommand::AddAlias {
        conversation: room.clone(),
        alias: name.clone(),
    });
    expect_details(
        &alice_anemo,
        "the main address",
        &room,
        room_settings(|r| r.main_alias.as_deref() == Some(main.as_str())),
    )
    .await;
    let second = format!("#{name}-2:{server}");
    alice_anemo.handle.send(RoomCommand::AddAlias {
        conversation: room.clone(),
        alias: second.clone(),
    });
    expect_details(
        &alice_anemo,
        "another address",
        &room,
        room_settings(|r| r.alt_aliases == [second.clone()]),
    )
    .await;
    alice_anemo.handle.send(RoomCommand::SetMainAlias {
        conversation: room.clone(),
        alias: second.clone(),
    });
    expect_details(
        &alice_anemo,
        "the other address made main",
        &room,
        room_settings(|r| {
            r.main_alias.as_deref() == Some(second.as_str()) && r.alt_aliases == [main.clone()]
        }),
    )
    .await;
    alice_anemo.handle.send(RoomCommand::RemoveAlias {
        conversation: room.clone(),
        alias: main.clone(),
    });
    expect_details(
        &alice_anemo,
        "the first address removed",
        &room,
        room_settings(|r| r.alt_aliases.is_empty()),
    )
    .await;

    // Listed in the directory, Bob finds it there and joins.
    alice_anemo.handle.send(RoomCommand::SetPublished {
        conversation: room.clone(),
        published: true,
    });
    expect_details(
        &alice_anemo,
        "listed",
        &room,
        room_settings(|r| r.published == Some(true)),
    )
    .await;
    bob_anemo.handle.send(RoomCommand::ListPublicRooms {
        server: None,
        query: name.clone(),
        more: false,
    });
    let found = bob_anemo
        .expect("the room in the directory", |e| match e {
            BackendEvent::Room(RoomEvent::PublicRooms {
                rooms, error: None, ..
            }) => rooms.iter().find(|r| r.id == room).cloned(),
            BackendEvent::Room(RoomEvent::PublicRooms { error: Some(e), .. }) => {
                panic!("directory: {e}")
            }
            _ => None,
        })
        .await;
    assert_eq!(found.name, "Town square");
    assert_eq!(found.alias.as_deref(), Some(second.as_str()));
    bob_anemo
        .handle
        .send(RoomCommand::Join(found.alias.clone().unwrap()));
    assert_eq!(bob_anemo.ready("joined").await, room);

    // Bob is found in the user directory, now that they share a room.
    alice_anemo
        .handle
        .send(AccountCommand::SearchUsers(bob.clone()));
    alice_anemo
        .expect("Bob in the user directory", |e| match e {
            BackendEvent::Account(AccountEvent::UserMatches { users, .. })
                if users.iter().any(|u| u.id == bob_id) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;

    // Roles, set from the member list, which then follows every change.
    alice_anemo
        .handle
        .send(RoomCommand::ListMembers(room.clone()));
    alice_anemo
        .members("the member list", &room, |m| {
            m.iter().any(|m| m.id == bob_id)
        })
        .await;
    alice_anemo.handle.send(RoomCommand::SetPowerLevel {
        conversation: room.clone(),
        user: bob_id.clone(),
        level: 50,
    });
    alice_anemo
        .members("Bob a moderator", &room, |m| {
            m.iter()
                .any(|m| m.id == bob_id && m.power == 50 && m.role() == Some("Moderator"))
        })
        .await;
    alice_anemo.handle.send(RoomCommand::SetPowerLevel {
        conversation: room.clone(),
        user: bob_id.clone(),
        level: 0,
    });
    alice_anemo
        .members("Bob a member again", &room, |m| {
            m.iter().any(|m| m.id == bob_id && m.power == 0)
        })
        .await;

    // A new name shows in the open member list without asking again.
    bob_anemo
        .handle
        .send(AccountCommand::SetDisplayName("Robert".into()));
    alice_anemo
        .members("Bob renamed", &room, |m| {
            m.iter().any(|m| m.id == bob_id && m.name == "Robert")
        })
        .await;

    // Removing, banning and unbanning.
    alice_anemo.handle.send(RoomCommand::Kick {
        conversation: room.clone(),
        user: bob_id.clone(),
        reason: Some("Testing".into()),
    });
    alice_anemo
        .members("Bob removed", &room, |m| !m.iter().any(|m| m.id == bob_id))
        .await;
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    bob_anemo.ready("joined again").await;
    alice_anemo.handle.send(RoomCommand::Ban {
        conversation: room.clone(),
        user: bob_id.clone(),
        reason: None,
    });
    alice_anemo
        .members("Bob banned", &room, |m| {
            m.iter()
                .any(|m| m.id == bob_id && m.membership == Membership::Banned)
        })
        .await;
    alice_anemo.handle.send(RoomCommand::Unban {
        conversation: room.clone(),
        user: bob_id.clone(),
    });
    alice_anemo
        .members("Bob unbanned", &room, |m| !m.iter().any(|m| m.id == bob_id))
        .await;
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    bob_anemo.ready("joined after the ban").await;

    // Who may join and read.
    alice_anemo.handle.send(RoomCommand::SetJoinRule {
        conversation: room.clone(),
        rule: JoinRule::Knock,
        spaces: Vec::new(),
    });
    expect_details(
        &alice_anemo,
        "knocking",
        &room,
        room_settings(|r| r.join_rule == JoinRule::Knock),
    )
    .await;
    alice_anemo.handle.send(RoomCommand::SetHistoryVisibility {
        conversation: room.clone(),
        visibility: HistoryVisibility::Joined,
    });
    expect_details(
        &alice_anemo,
        "history for members since they joined",
        &room,
        room_settings(|r| r.history == HistoryVisibility::Joined),
    )
    .await;
    alice_anemo.handle.send(EncryptionCommand::SetEncryption {
        conversation: room.clone(),
        enabled: true,
    });
    expect_details(
        &alice_anemo,
        "encrypted",
        &room,
        room_settings(|r| r.encrypted && !r.can_encrypt),
    )
    .await;
    alice_anemo.handle.send(RoomCommand::SetPublished {
        conversation: room.clone(),
        published: false,
    });
    expect_details(
        &alice_anemo,
        "unlisted",
        &room,
        room_settings(|r| r.published == Some(false)),
    )
    .await;

    // Bob, a member without rights, may change none of it.
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(
        &bob_anemo,
        "a member's settings",
        &room,
        room_settings(|r| {
            !r.can_change_aliases
                && !r.can_change_join_rule
                && !r.can_kick(0)
                && !r.can_pin
                && !r.can_delete_others()
        }),
    )
    .await;

    // Reports.
    bob_anemo.handle.send(AccountCommand::Report {
        target: ReportTarget::Room(room.clone()),
        reason: "Testing room reports".into(),
    });
    bob_anemo.done("the room reported").await;
    bob_anemo.handle.send(AccountCommand::Report {
        target: ReportTarget::User(alice_id.clone()),
        reason: "Testing user reports".into(),
    });
    bob_anemo.done("the user reported").await;
    alice_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "report me".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let event_id = expect_timeline(&bob_anemo, "Alice's message", &room, |messages| {
        messages
            .iter()
            .find(|m| m.body == "report me")
            .and_then(|m| m.event_id.clone())
    })
    .await;
    bob_anemo.handle.send(AccountCommand::Report {
        target: ReportTarget::Message {
            conversation: room.clone(),
            event_id,
        },
        reason: String::new(),
    });
    bob_anemo.done("the message reported").await;

    // Bob says something Alice, a moderator, deletes.
    bob_anemo.handle.send(MessageCommand::SendText {
        conversation: room.clone(),
        body: "delete me".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let bobs = expect_timeline(&alice_anemo, "Bob's message", &room, |messages| {
        messages
            .iter()
            .find(|m| m.body == "delete me" && m.event_id.is_some())
            .map(|m| m.id.clone())
    })
    .await;
    alice_anemo.handle.send(MessageCommand::DeleteMessage {
        conversation: room.clone(),
        message_id: bobs,
    });
    expect_timeline(&bob_anemo, "his message deleted", &room, |messages| {
        let deleted = messages
            .iter()
            .any(|m| m.own && m.kind == MessageKind::Redacted);
        let left = messages.iter().any(|m| m.body == "delete me");
        (deleted && !left).then_some(())
    })
    .await;

    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

/// A room's permissions, as its form has them.
async fn permissions(anemo: &Anemo, room: &ConversationId) -> caelum_core::SettingsForm {
    anemo
        .handle
        .send(RoomCommand::FetchSettingsForm(room.clone()));
    anemo
        .expect("the room's permissions", |e| match e {
            BackendEvent::Room(RoomEvent::SettingsForm {
                conversation,
                result,
            }) if conversation == room => Some(result.clone().unwrap()),
            _ => None,
        })
        .await
}

async fn set_permissions(
    anemo: &Anemo,
    room: &ConversationId,
    changes: &[(&str, &str)],
) -> Result<(), String> {
    anemo.handle.send(RoomCommand::SaveSettingsForm {
        conversation: room.clone(),
        changes: changes
            .iter()
            .map(|(name, value)| ((*name).into(), vec![(*value).into()]))
            .collect(),
    });
    anemo
        .expect("the answer to new permissions", |e| match e {
            BackendEvent::Room(RoomEvent::SettingsSaved {
                conversation,
                result,
            }) if conversation == room => Some(result.clone()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn permissions_and_servers_of_a_room_are_shown_and_changed() {
    use caelum_core::{SettingsForm, SettingsInput};
    let hs = homeserver();
    let (alice, bob) = (unique("alice"), unique("bob"));
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    alice_anemo.handle.send(RoomCommand::CreateRoom {
        name: "Council".into(),
        private: false,
        invite: Vec::new(),
        space: None,
    });
    let room = alice_anemo.ready("the new room").await;
    // They can be asked for before a sync tells of the room.
    permissions(&alice_anemo, &room).await;
    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(&alice_anemo, "permissions to show", &room, |d| {
        d.can_configure
    })
    .await;
    bob_anemo.handle.send(RoomCommand::Join(room.0.clone()));
    assert_eq!(bob_anemo.ready("the room joined").await, room);

    let input = |form: &SettingsForm, name: &str| {
        let field = form.fields.iter().find(|f| f.name == name);
        field.map(|f| f.input.clone()).unwrap()
    };
    let form = permissions(&alice_anemo, &room).await;
    assert_eq!(input(&form, "messages"), SettingsInput::Level(0));
    assert_eq!(input(&form, "ban"), SettingsInput::Level(50));
    assert_eq!(
        input(&form, "acl_allow"),
        SettingsInput::Lines(vec!["*".into()])
    );
    assert_eq!(input(&form, "acl_deny"), SettingsInput::Lines(Vec::new()));

    // A level nobody has a name for, and what it is enough for.
    alice_anemo.handle.send(RoomCommand::SetPowerLevel {
        conversation: room.clone(),
        user: bob_id.clone(),
        level: 30,
    });
    let changes = [
        ("topic", "30"),
        ("kick", "60"),
        ("acl_deny", "spam.example"),
    ];
    set_permissions(&alice_anemo, &room, &changes)
        .await
        .unwrap();
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(&bob_anemo, "Bob's rights", &room, |d| {
        let own = d.room.as_ref().map(|r| (r.own_power, r.kick_power));
        d.can_set_topic && !d.can_rename && own == Some((30, 60))
    })
    .await;

    // Bob sees all of it, and changes none.
    let form = permissions(&bob_anemo, &room).await;
    let fixed = |text: &str| SettingsInput::Fixed(text.into());
    assert_eq!(input(&form, "topic"), fixed("30"));
    assert_eq!(input(&form, "kick"), fixed("60"));
    assert_eq!(input(&form, "name"), fixed("50"));
    assert_eq!(input(&form, "acl_deny"), fixed("spam.example"));
    set_permissions(&bob_anemo, &room, &[("topic", "0")])
        .await
        .unwrap_err();

    // Nobody shuts themselves out.
    let refused = set_permissions(&alice_anemo, &room, &[("acl_deny", &server)]).await;
    assert!(refused.unwrap_err().contains(&server));
    let form = permissions(&alice_anemo, &room).await;
    assert_eq!(
        input(&form, "acl_deny"),
        SettingsInput::Lines(vec!["spam.example".into()])
    );
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn upgrading_a_room_points_its_members_to_the_new_one() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    // A room on an old version, made by another of Alice's clients.
    let other = OtherDevice::sign_in(&hs, &alice).await.client;
    let mut create = create_room::v3::Request::new();
    create.name = Some("Old hall".into());
    create.room_version = Some("9".try_into().unwrap());
    create.invite = vec![bob_id.as_str().try_into().unwrap()];
    let old = ConversationId(
        other
            .create_room(create)
            .await
            .unwrap()
            .room_id()
            .to_string(),
    );

    let alice_anemo = Anemo::sign_in(&hs, &alice);
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    expect_listed(&alice_anemo, "the old room", &old, Some(&|_| true)).await;
    expect_listed(
        &bob_anemo,
        "the invitation",
        &old,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: old.clone(),
        accept: true,
    });
    bob_anemo.ready("joined").await;

    alice_anemo
        .handle
        .send(ConversationCommand::OpenConversation(old.clone()));
    expect_details(
        &alice_anemo,
        "an upgradable room",
        &old,
        room_settings(|r| r.version == "9" && r.can_upgrade && r.successor.is_none()),
    )
    .await;
    alice_anemo
        .handle
        .send(RoomCommand::UpgradeRoom(old.clone()));
    let new = alice_anemo.ready("the new room").await;
    assert_ne!(new, old);

    // Bob is told, and follows.
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(old.clone()));
    expect_details(
        &bob_anemo,
        "the successor",
        &old,
        room_settings(|r| r.successor.as_ref().is_some_and(|(id, _)| *id == new)),
    )
    .await;
    bob_anemo
        .handle
        .send(RoomCommand::OpenSuccessor(old.clone()));
    assert_eq!(bob_anemo.ready("in the new room").await, new);
    bob_anemo
        .handle
        .send(ConversationCommand::OpenConversation(new.clone()));
    expect_details(
        &bob_anemo,
        "the predecessor",
        &new,
        room_settings(|r| r.predecessor.as_ref() == Some(&old)),
    )
    .await;
    alice_anemo.stop().await;
    bob_anemo.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn account_settings_sessions_presence_and_ignoring() {
    use caelum_core::{OwnPresence, Presence};
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let other = OtherDevice::sign_in(&hs, &alice).await.client;
    let other_device = other.device_id().unwrap().to_string();
    let anemo = Anemo::sign_in(&hs, &alice);
    anemo
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { .. } => Some(()),
            _ => None,
        })
        .await;

    // Sessions: listed, renamed, signed out with the password.
    anemo.handle.send(AccountCommand::ListDevices);
    anemo
        .expect("both sessions", |e| match e {
            BackendEvent::Account(AccountEvent::Devices(Ok(devices))) => {
                assert_eq!(devices.len(), 2, "{devices:?}");
                assert!(devices[0].current, "this one comes first");
                assert!(devices.iter().any(|d| d.id == other_device && !d.current));
                Some(())
            }
            BackendEvent::Account(AccountEvent::Devices(Err(e))) => panic!("{e}"),
            _ => None,
        })
        .await;
    anemo.handle.send(AccountCommand::RenameDevice {
        device: other_device.clone(),
        name: "Old phone".into(),
    });
    anemo
        .expect("renamed", |e| match e {
            BackendEvent::Account(AccountEvent::Devices(Ok(devices))) => devices
                .iter()
                .any(|d| d.id == other_device && d.name.as_deref() == Some("Old phone"))
                .then_some(()),
            _ => None,
        })
        .await;
    let sign_out = |password: Option<&str>| {
        BackendCommand::Account(AccountCommand::SignOutDevices {
            devices: vec![other_device.clone()],
            password: password.map(str::to_owned),
        })
    };
    anemo.handle.send(sign_out(None));
    anemo
        .expect("the password asked", |e| match e {
            BackendEvent::Account(AccountEvent::SignOutNeeds(ResetAuth::Password {
                retry: false,
            })) => Some(()),
            _ => None,
        })
        .await;
    anemo.handle.send(sign_out(Some("not the password")));
    anemo
        .expect("the password asked again", |e| match e {
            BackendEvent::Account(AccountEvent::SignOutNeeds(ResetAuth::Password {
                retry: true,
            })) => Some(()),
            _ => None,
        })
        .await;
    anemo.handle.send(sign_out(Some(PASSWORD)));
    anemo
        .expect("signed out", |e| match e {
            BackendEvent::Account(AccountEvent::Devices(Ok(devices))) => {
                (devices.len() == 1 && devices[0].current).then_some(())
            }
            _ => None,
        })
        .await;

    // Profile and availability.
    anemo
        .handle
        .send(AccountCommand::SetDisplayName("Alice Tester".into()));
    anemo
        .expect("the new name", |e| match e {
            BackendEvent::Account(AccountEvent::OwnName(Some(name))) if name == "Alice Tester" => {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.handle.send(AccountCommand::SetPrivateReceipts(true));
    anemo
        .expect("private receipts", |e| match e {
            BackendEvent::Account(AccountEvent::PrivateReceipts(true)) => Some(()),
            _ => None,
        })
        .await;

    // Bob sets a status; Alice sees it, and how available he is, in their
    // direct chat. Synapse keeps a user's presence only while one of their
    // clients uses classic /sync, which sliding sync is not: Bob's other
    // client, syncing that way, keeps him online, and the most available
    // of a person's devices is what others see.
    let bob_anemo = Anemo::sign_in(&hs, &bob);
    let _bob_other = OtherDevice::sign_in(&hs, &bob).await;
    let away = OwnPresence {
        presence: Presence::Away,
        status: Some("At lunch".into()),
    };
    bob_anemo
        .handle
        .send(AccountCommand::SetPresence(away.clone()));
    bob_anemo
        .expect("away", |e| match e {
            BackendEvent::Account(AccountEvent::OwnPresence(p)) if *p == away => Some(()),
            _ => None,
        })
        .await;
    anemo
        .handle
        .send(AccountCommand::AddContact(bob_id.clone()));
    let chat = anemo.ready("the direct chat").await;
    // Synapse shows someone's presence to those who share a room with
    // them, which an invitation is not.
    expect_listed(
        &bob_anemo,
        "Alice's invitation",
        &chat,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: chat.clone(),
        accept: true,
    });
    bob_anemo.ready("the chat with Alice").await;
    // Opening the chat asks again.
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(chat.clone()));
    expect_listed(
        &anemo,
        "Bob's status",
        &chat,
        Some(&|c| c.presence == Some(Presence::Online) && c.status.as_deref() == Some("At lunch")),
    )
    .await;

    // Ignoring.
    anemo.handle.send(AccountCommand::SetIgnored {
        user: bob_id.clone(),
        ignored: true,
    });
    anemo
        .expect("Bob ignored", |e| match e {
            BackendEvent::Account(AccountEvent::IgnoredUsers(users))
                if *users == [bob_id.clone()] =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.handle.send(AccountCommand::SetIgnored {
        user: bob_id.clone(),
        ignored: false,
    });
    anemo
        .expect("Bob no longer ignored", |e| match e {
            BackendEvent::Account(AccountEvent::IgnoredUsers(users)) if users.is_empty() => {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.stop().await;
    bob_anemo.stop().await;
}

/// A 1×1 PNG.
const PIXEL_PNG: [u8; 70] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 100, 248, 207, 80, 15, 0, 3,
    134, 1, 128, 90, 52, 125, 107, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

async fn password_works(hs: &str, user: &str, password: &str) -> bool {
    let client = Client::builder().homeserver_url(hs).build().await.unwrap();
    client
        .matrix_auth()
        .login_username(user, password)
        .await
        .is_ok()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn pictures_password_and_closing_the_account() {
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let anemo = Anemo::sign_in(&hs, &alice);
    // A server without OAuth has no account page: Anemo asks itself.
    anemo
        .expect("no account page", |e| match e {
            BackendEvent::Account(AccountEvent::AccountPage(None)) => Some(()),
            BackendEvent::Account(AccountEvent::AccountPage(Some(url))) => {
                panic!("an account page: {url}")
            }
            _ => None,
        })
        .await;
    let png = anemo.dir.path().join("picture.png");
    std::fs::write(&png, PIXEL_PNG).unwrap();

    // The account's picture.
    anemo
        .handle
        .send(AccountCommand::SetOwnAvatar(Some(png.clone())));
    anemo
        .expect("the picture", |e| match e {
            BackendEvent::Account(AccountEvent::OwnAvatar(Some(url)))
                if url.starts_with("mxc://") =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    anemo.handle.send(AccountCommand::SetOwnAvatar(None));
    anemo
        .expect("no picture", |e| match e {
            BackendEvent::Account(AccountEvent::OwnAvatar(None)) => Some(()),
            _ => None,
        })
        .await;

    // A room's picture, set by its creator.
    anemo.handle.send(RoomCommand::CreateRoom {
        name: "Picture club".into(),
        private: true,
        invite: vec![],
        space: None,
    });
    let room = anemo.ready("the room").await;
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(room.clone()));
    expect_details(&anemo, "the right to change it", &room, |d| {
        d.can_set_avatar
    })
    .await;
    anemo.handle.send(RoomCommand::SetRoomAvatar {
        conversation: room.clone(),
        path: Some(png.clone()),
    });
    expect_listed(
        &anemo,
        "the room's picture",
        &room,
        Some(&|c| c.avatar.is_some()),
    )
    .await;
    anemo.handle.send(RoomCommand::SetRoomAvatar {
        conversation: room.clone(),
        path: None,
    });
    expect_listed(
        &anemo,
        "the picture removed",
        &room,
        Some(&|c| c.avatar.is_none()),
    )
    .await;

    // The password, confirmed with the current one.
    let new = "a-new-test-password";
    anemo.handle.send(AccountCommand::ChangePassword {
        current: "not the password".into(),
        new: new.into(),
    });
    let reason = anemo
        .expect("the wrong password refused", |e| match e {
            BackendEvent::Account(AccountEvent::PasswordChanged(Err(reason))) => {
                Some(reason.clone())
            }
            BackendEvent::Account(AccountEvent::PasswordChanged(Ok(()))) => {
                panic!("changed with a wrong password")
            }
            _ => None,
        })
        .await;
    assert!(reason.to_lowercase().contains("password"), "{reason}");
    anemo.handle.send(AccountCommand::ChangePassword {
        current: PASSWORD.into(),
        new: new.into(),
    });
    anemo
        .expect("the password changed", |e| match e {
            BackendEvent::Account(AccountEvent::PasswordChanged(Ok(()))) => Some(()),
            BackendEvent::Account(AccountEvent::PasswordChanged(Err(e))) => panic!("{e}"),
            _ => None,
        })
        .await;
    assert!(password_works(&hs, &alice, new).await);
    assert!(!password_works(&hs, &alice, PASSWORD).await);

    // Closing the account, confirmed with the password.
    anemo.handle.send(AccountCommand::DeleteAccount {
        password: PASSWORD.into(),
    });
    anemo
        .expect("the old password refused", |e| match e {
            BackendEvent::Account(AccountEvent::DeleteFailed(_)) => Some(()),
            _ => None,
        })
        .await;
    anemo.handle.send(AccountCommand::DeleteAccount {
        password: new.into(),
    });
    tokio::time::timeout(STEP, anemo.backend.task)
        .await
        .expect("the session did not end")
        .unwrap();
    assert!(!password_works(&hs, &alice, new).await);
}

/// The homeserver as one with message retention policies (MSC1763) would
/// look, which Synapse does not offer: it forwards every request but its
/// retention configuration, which has no policies or limits of its own,
/// so rooms' `m.room.retention` events apply as they are.
async fn with_retention_policies(hs: &str) -> String {
    in_front_of(hs, |_, path| {
        path.contains("/org.matrix.msc1763/retention/configuration")
            .then_some((200, r#"{"policies":{},"limits":{}}"#))
    })
    .await
}

/// An address that forwards every request to the homeserver but those
/// `answers` takes, by method and path, with a status and JSON. Discovery is answered here too, so clients keep to this
/// address.
async fn in_front_of(
    hs: &str,
    answers: impl Fn(&str, &str) -> Option<(u16, &'static str)> + Send + Sync + 'static,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hs = hs.trim_end_matches('/').to_owned();
    let http = reqwest::Client::new();
    let answers = std::sync::Arc::new(answers);
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(forward(stream, hs.clone(), http.clone(), answers.clone()));
        }
    });
    base
}

/// Serves one connection of [`in_front_of`].
async fn forward(
    stream: tokio::net::TcpStream,
    hs: String,
    http: reqwest::Client,
    answers: std::sync::Arc<impl Fn(&str, &str) -> Option<(u16, &'static str)>>,
) {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::io::BufReader::new(stream);
    loop {
        let mut request = String::new();
        if stream.read_line(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
        let mut parts = request.split_whitespace();
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return;
        };
        let (method, path) = (method.to_owned(), path.to_owned());
        let mut headers = reqwest::header::HeaderMap::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.parse().unwrap();
                } else if !name.eq_ignore_ascii_case("host")
                    && !name.eq_ignore_ascii_case("connection")
                    && let (Ok(name), Ok(value)) = (
                        reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                        reqwest::header::HeaderValue::from_str(value),
                    )
                {
                    headers.append(name, value);
                }
            }
        }
        let mut body = vec![0; length];
        if stream.read_exact(&mut body).await.is_err() {
            return;
        }
        let (status, kind, answer) = if let Some((status, answer)) = answers(&method, &path) {
            (status, "application/json".to_owned(), answer.into())
        } else if path.starts_with("/.well-known/") {
            (404, "application/json".to_owned(), b"{}".to_vec())
        } else {
            let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
            let Ok(response) = http
                .request(method, format!("{hs}{path}"))
                .headers(headers)
                .body(body)
                .send()
                .await
            else {
                return;
            };
            let status = response.status().as_u16();
            let kind = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            let Ok(answer) = response.bytes().await else {
                return;
            };
            (status, kind, answer.to_vec())
        };
        let head = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n",
            answer.len()
        );
        let writer = stream.get_mut();
        if writer.write_all(head.as_bytes()).await.is_err()
            || writer.write_all(&answer).await.is_err()
        {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn messages_past_the_rooms_lifetime_are_hidden() {
    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());

    // A room that keeps messages for ten seconds.
    const LIFETIME_MS: u64 = 10_000;
    let mut create = create_room::v3::Request::new();
    create.name = Some("Fleeting".into());
    create.invite = vec![my_id.as_str().try_into().unwrap()];
    let room = other.client.create_room(create).await.unwrap();
    room.send_state_event_raw(
        "m.room.retention",
        "",
        serde_json::json!({ "max_lifetime": LIFETIME_MS }),
    )
    .await
    .unwrap();
    room.send(RoomMessageEventContent::text_plain("old news"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(LIFETIME_MS + 1_000)).await;
    let room_id = ConversationId(room.room_id().to_string());

    let anemo = Anemo::sign_in(&with_retention_policies(&hs).await, &me);
    anemo.handle.send(RoomCommand::Join(room_id.0.clone()));
    assert_eq!(anemo.ready("joined").await, room_id);
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(room_id.clone()));
    expect_details(
        &anemo,
        "the room's message lifetime",
        &room_id,
        room_settings(|r| {
            r.message_lifetime
                == Some(caelum_core::MessageLifetime {
                    max_ms: LIFETIME_MS,
                    enforced: true,
                })
        }),
    )
    .await;

    // Once the old message is stored here, opening the room again finds it
    // expired, while a new one stays.
    room.send(RoomMessageEventContent::text_plain("fresh"))
        .await
        .unwrap();
    expect_timeline(&anemo, "the new message", &room_id, |messages| {
        messages.iter().any(|m| m.body == "fresh").then_some(())
    })
    .await;
    anemo
        .handle
        .send(ConversationCommand::CloseConversation(room_id.clone()));
    anemo
        .handle
        .send(ConversationCommand::OpenConversation(room_id.clone()));
    expect_timeline(&anemo, "the old message hidden", &room_id, |messages| {
        (messages.iter().any(|m| m.body == "fresh")
            && !messages.iter().any(|m| m.body == "old news"))
        .then_some(())
    })
    .await;
    anemo.stop().await;
}

/// A large file's message goes out before the file, which uploads after,
/// however long that takes and even if Anemo restarts.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CAELUM_TEST_HOMESERVER"]
async fn large_files_follow_their_messages() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};

    let hs = homeserver();
    let me = unique("me");
    let friend = unique("friend");
    register(&hs, &me).await;
    register(&hs, &friend).await;
    let other = OtherDevice::sign_in(&hs, &friend).await;
    let my_id = format!("@{me}:{}", other.client.user_id().unwrap().server_name());
    // What uploads to a promised place are answered; 0 lets them through.
    let status = Arc::new(AtomicU16::new(503));
    let answered = status.clone();
    let slow = in_front_of(&hs, move |method, path| {
        let held = method == "PUT" && path.starts_with("/_matrix/media/v3/upload/");
        let status = answered.load(Ordering::Relaxed);
        let answer = r#"{"errcode":"M_FORBIDDEN","error":"not now"}"#;
        (held && status != 0).then_some((status, answer))
    })
    .await;
    let mut anemo = Anemo::sign_in(&slow, &me);
    let mut rooms = Vec::new();
    for name in ["Open", "Sealed"] {
        let mut create = create_room::v3::Request::new();
        create.name = Some(name.into());
        create.invite = vec![my_id.as_str().try_into().unwrap()];
        let room = other.client.create_room(create).await.unwrap();
        if name == "Sealed" {
            room.enable_encryption().await.unwrap();
        }
        let id = ConversationId(room.room_id().to_string());
        anemo.handle.send(RoomCommand::Join(id.0.clone()));
        assert_eq!(anemo.ready("joined").await, id);
        rooms.push((room, id));
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.bin");
    let data: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let send = |anemo: &Anemo, id: &ConversationId| {
        anemo.handle.send(MessageCommand::SendFile {
            conversation: id.clone(),
            path: path.clone(),
            caption: "all of it".into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
    };
    let file = |message: AnySyncMessageLikeEvent| {
        let AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(message)) = message
        else {
            return None;
        };
        match message.content.msgtype {
            MessageType::File(file) => Some(file),
            _ => None,
        }
    };
    let mut files = Vec::new();
    for (room, id) in &rooms {
        anemo
            .handle
            .send(ConversationCommand::OpenConversation(id.clone()));
        send(&anemo, id);
        // The friend has the message, and what came after it.
        let found = friend_sees(room, "the file's message", file).await;
        assert_eq!(
            (found.filename.as_deref(), found.body.as_str()),
            (Some("large.bin"), "all of it")
        );
        assert_eq!(
            found.info.as_ref().unwrap().size,
            Some((data.len() as u32).into())
        );
        files.push(found);
        anemo.handle.send(MessageCommand::SendText {
            conversation: id.clone(),
            body: "have a look".into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
        expect_timeline(&anemo, "the text sent, the file not", id, |messages| {
            let state = |body: &str| Some(messages.iter().find(|m| m.body == body)?.state);
            (state("have a look")? == MessageState::Sent
                && state("all of it")? == MessageState::Sending)
                .then_some(())
        })
        .await;
    }

    // It goes on after a restart, once the server takes the files.
    let (data_dir, account) = anemo.stop_keeping_data().await;
    anemo = Anemo::restore(data_dir, account);
    for (_, id) in &rooms {
        anemo
            .handle
            .send(ConversationCommand::OpenConversation(id.clone()));
        expect_timeline(&anemo, "the file still sending", id, |messages| {
            let message = messages.iter().find(|m| m.body == "all of it")?;
            (message.state == MessageState::Sending).then_some(())
        })
        .await;
    }
    status.store(0, Ordering::Relaxed);
    for ((_, id), file) in rooms.iter().zip(&files) {
        // Whoever opens the file meanwhile waits for it.
        let request = matrix_sdk::media::MediaRequestParameters {
            source: file.source.clone(),
            format: matrix_sdk::media::MediaFormat::File,
        };
        let media = other.client.media();
        let received = media.get_media_content(&request, false).await.unwrap();
        assert!(received == data, "the file came through whole");
        expect_timeline(&anemo, "the file sent", id, |messages| {
            let message = messages.iter().find(|m| m.body == "all of it")?;
            (message.state != MessageState::Sending).then_some(())
        })
        .await;
    }

    // One the server will not have after all is deleted.
    status.store(403, Ordering::Relaxed);
    let (_, id) = &rooms[0];
    send(&anemo, id);
    anemo
        .expect("why the file did not go", |e| match e {
            BackendEvent::Error(e) if e.contains("large.bin") => {
                assert!(e.contains("is deleted"), "{e}");
                Some(())
            }
            _ => None,
        })
        .await;
    expect_timeline(&anemo, "one file left", id, |messages| {
        let files = messages.iter().filter(|m| m.attachment.is_some()).count();
        (files == 1).then_some(())
    })
    .await;
    anemo.stop().await;
}
