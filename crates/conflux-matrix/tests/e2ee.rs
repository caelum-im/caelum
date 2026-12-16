//! Recovery, device verification, history, reactions, replies, threads,
//! typing, read receipts, invitations, direct chats, room list previews and
//! notifications against a real homeserver.
//!
//! These tests need a homeserver with open registration, so they are ignored
//! by default. Run them against one with
//! `CONFLUX_TEST_HOMESERVER=http://localhost:8008 cargo test -p conflux-matrix --test e2ee -- --ignored`.
//! A plain matrix-sdk client plays the user's other device.

// matrix-sdk's nested futures exceed the default limit.
#![recursion_limit = "256"]

use std::collections::HashMap;
use std::time::Duration;

use async_channel::Receiver;
use conflux_core::{
    AccountId, AttachmentKind, BackendCommand, BackendEvent, ConversationId, DeviceTrust,
    IdentityChange, IdentityTrust, LoginRequest, Message, MessageKind, MessageState, Notification,
    NotifyLevel, Protocol, PushEndpoint, Reaction, RecoveryStatus, ResetAuth, StartMode, Storage,
    VerificationPeer, VerificationStage, account_channels,
};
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
use matrix_sdk::ruma::events::room::message::{Relation, RoomMessageEventContent};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use tokio::sync::mpsc;

const STEP: Duration = Duration::from_secs(60);
const PASSWORD: &str = "conflux-test-password";

fn homeserver() -> String {
    let _ = env_logger::builder().is_test(true).try_init();
    std::env::var("CONFLUX_TEST_HOMESERVER")
        .expect("set CONFLUX_TEST_HOMESERVER to a homeserver with open registration")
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
/// request is ready, whichever side sent it; without, it waits for Conflux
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

/// A Conflux Matrix backend running one account in a temporary data dir.
struct Conflux {
    events: Receiver<(AccountId, BackendEvent)>,
    handle: conflux_core::AccountHandle,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Conflux {
    fn sign_in(hs: &str, user: &str) -> Self {
        Self::sign_in_on(hs, user, false)
    }

    /// Signs in on a device with a camera, which can scan QR codes.
    fn sign_in_with_camera(hs: &str, user: &str) -> Self {
        Self::sign_in_on(hs, user, true)
    }

    fn sign_in_on(hs: &str, user: &str, can_scan_qr: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Matrix,
            user: user.into(),
            server: hs.into(),
            password: PASSWORD.into(),
            browser: false,
            register: false,
            token: None,
        });
        let (handle, mut ctx) =
            account_channels(AccountId::generate(Protocol::Matrix), mode, tx, storage);
        ctx.can_scan_qr = can_scan_qr;
        let task = tokio::spawn(conflux_matrix::run(ctx));
        Self {
            events,
            handle,
            task,
            _dir: dir,
        }
    }

    /// Waits for the first event `want` accepts and returns its value.
    async fn expect<T>(&self, what: &str, mut want: impl FnMut(&BackendEvent) -> Option<T>) -> T {
        let mut seen = Vec::new();
        let found = tokio::time::timeout(STEP, async {
            loop {
                let (_, event) = self.events.recv().await.expect("backend ended");
                // An expected error is wanted before it counts as a failure.
                if let Some(value) = want(&event) {
                    return value;
                }
                if let BackendEvent::LoginFailed(reason) | BackendEvent::Error(reason) = &event {
                    panic!("{what}: backend reported {reason:?}");
                }
                seen.push(format!("{event:?}").chars().take(600).collect::<String>());
            }
        })
        .await;
        match found {
            Ok(value) => value,
            Err(_) => panic!("timed out waiting for {what}; saw {seen:#?}"),
        }
    }

    async fn expect_trust(&self, device: DeviceTrust, recovery: RecoveryStatus) {
        self.expect(&format!("{device:?} / {recovery:?}"), |e| match e {
            BackendEvent::Encryption(s) if s.device == device && s.recovery == recovery => Some(()),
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
            BackendEvent::Verification(stage) if want(stage) => Some(stage.clone()),
            BackendEvent::Verification(VerificationStage::Cancelled(reason)) => {
                panic!("{what}: verification cancelled: {reason}")
            }
            _ => None,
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

    /// Stops the backend but keeps its data, to start it again with
    /// [`Conflux::restore`].
    async fn stop_keeping_data(self) -> (tempfile::TempDir, AccountId) {
        let account = self.handle.account.clone();
        self.handle.send(BackendCommand::Shutdown);
        tokio::time::timeout(STEP, self.task)
            .await
            .expect("backend did not stop")
            .unwrap();
        (self._dir, account)
    }

    /// Starts an account stopped with [`Conflux::stop_keeping_data`] again,
    /// as the app does after a restart.
    fn restore(dir: tempfile::TempDir, account: AccountId) -> Self {
        let storage = Storage::new(dir.path(), false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let (handle, ctx) = account_channels(account, StartMode::Restore, tx, storage);
        let task = tokio::spawn(conflux_matrix::run(ctx));
        Self {
            events,
            handle,
            task,
            _dir: dir,
        }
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
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn recovery_key_verifies_a_new_device() {
    let hs = homeserver();
    let user = unique("recover");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let key = other.client.encryption().recovery().enable().await.unwrap();

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;

    conflux
        .handle
        .send(BackendCommand::Recover("not the key".into()));
    let failure = conflux
        .expect("wrong key rejected", |e| match e {
            BackendEvent::RecoveryFailed(reason) => Some(reason.clone()),
            BackendEvent::RecoveryUnlocked => panic!("a wrong key unlocked recovery"),
            _ => None,
        })
        .await;
    assert!(failure.contains("not correct"), "{failure}");

    conflux.handle.send(BackendCommand::Recover(key));
    conflux
        .expect("recovery unlocked", |e| {
            matches!(e, BackendEvent::RecoveryUnlocked).then_some(())
        })
        .await;
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn this_device_asks_another_to_verify_it() {
    outgoing_verification(false).await;
}

/// Both devices start the emoji exchange at once; the protocol picks one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn this_device_asks_and_both_start() {
    outgoing_verification(true).await;
}

async fn outgoing_verification(other_starts: bool) {
    let hs = homeserver();
    let user = unique("outgoing");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    conflux.handle.send(BackendCommand::StartVerification);
    conflux
        .stage("waiting", |s| *s == VerificationStage::Waiting)
        .await;

    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    let other_side = tokio::spawn(other_side(request, other_starts));

    let compare = conflux
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    conflux
        .handle
        .send(BackendCommand::ConfirmVerification(true));
    conflux
        .stage("done", |s| *s == VerificationStage::Done)
        .await;
    let theirs = tokio::time::timeout(STEP, other_side)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(emoji_symbols(&compare), theirs);
    assert_eq!(theirs.len(), 7);
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn another_device_asks_to_verify_this_one() {
    incoming_verification(true).await;
}

/// The requesting device waits after the request is accepted, so Conflux
/// starts the emoji exchange itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn another_device_asks_but_leaves_the_start_to_this_one() {
    incoming_verification(false).await;
}

async fn incoming_verification(other_starts: bool) {
    let hs = homeserver();
    let user = unique("incoming");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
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

    let incoming = conflux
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
    conflux.handle.send(BackendCommand::AcceptVerification);
    let compare = conflux
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    conflux
        .handle
        .send(BackendCommand::ConfirmVerification(true));
    conflux
        .stage("done", |s| *s == VerificationStage::Done)
        .await;
    let theirs = tokio::time::timeout(STEP, other_side)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(emoji_symbols(&compare), theirs);
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn recovery_set_up_here_unlocks_a_second_device() {
    let hs = homeserver();
    let user = unique("setup");
    register(&hs, &user).await;

    // The first sign-in creates the cross-signing identity, so this device
    // starts verified, with recovery not yet set up.
    let first = Conflux::sign_in(&hs, &user);
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    first.handle.send(BackendCommand::EnableRecovery);
    let key = first
        .expect("new recovery key", |e| match e {
            BackendEvent::RecoveryKey(key) => Some(key.clone()),
            BackendEvent::RecoveryFailed(reason) => panic!("enabling recovery: {reason}"),
            _ => None,
        })
        .await;
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    first.stop().await;

    let second = Conflux::sign_in(&hs, &user);
    second
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    second.handle.send(BackendCommand::Recover(key));
    second
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn mismatched_emojis_cancel_the_verification() {
    let hs = homeserver();
    let user = unique("mismatch");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    conflux.handle.send(BackendCommand::StartVerification);
    let request = tokio::time::timeout(STEP, other.requests.recv())
        .await
        .expect("no request reached the other device")
        .unwrap();
    // The other side panics when the flow is cancelled; that is expected.
    let _other_side = tokio::spawn(other_side(request, false));

    conflux
        .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
        .await;
    conflux
        .handle
        .send(BackendCommand::ConfirmVerification(false));
    let reason = conflux
        .expect("cancellation", |e| match e {
            BackendEvent::Verification(VerificationStage::Cancelled(reason)) => {
                Some(reason.clone())
            }
            BackendEvent::Verification(VerificationStage::Done) => {
                panic!("mismatched emojis verified the device")
            }
            _ => None,
        })
        .await;
    assert!(reason.contains("did not match"), "{reason}");
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn an_account_without_rooms_finishes_syncing() {
    let hs = homeserver();
    let user = unique("empty");
    register(&hs, &user).await;
    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect("syncing", |e| match e {
            BackendEvent::Status(s) if s == "Syncing…" => Some(()),
            _ => None,
        })
        .await;
    conflux
        .expect("the end of syncing", |e| match e {
            BackendEvent::Status(s) if s.is_empty() => Some(()),
            BackendEvent::ConversationsReset(list) => {
                assert!(list.is_empty(), "a new account has no rooms");
                None
            }
            _ => None,
        })
        .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "creates 201 rooms on CONFLUX_TEST_HOMESERVER"]
async fn room_list_includes_rooms_beyond_the_first_two_hundred() {
    let hs = homeserver();
    let user = unique("rooms");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    for _ in 0..201 {
        other.client.create_room(Default::default()).await.unwrap();
    }
    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect("all 201 rooms", |event| match event {
            BackendEvent::ConversationsReset(list) if list.len() == 201 => Some(()),
            _ => None,
        })
        .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect("the room", |e| match e {
            BackendEvent::ConversationsReset(list) if list.iter().any(|c| c.id == id) => Some(()),
            BackendEvent::ConversationUpserted(c) if c.id == id => Some(()),
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::OpenConversation(id.clone()));
    conflux.handle.send(BackendCommand::LoadOlder(id.clone()));
    conflux
        .expect("start of history", |e| match e {
            BackendEvent::HistoryExhausted(c) if *c == id => Some(()),
            BackendEvent::TimelineReset {
                conversation,
                messages,
            } if *conversation == id => {
                assert!(messages.is_empty(), "the room has no messages");
                None
            }
            _ => None,
        })
        .await;
    conflux.stop().await;
}

/// Waits for a timeline of `room` whose messages `want` accepts.
async fn expect_timeline<T>(
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[Message]) -> Option<T>,
) -> T {
    conflux
        .expect(what, |e| match e {
            BackendEvent::TimelineReset {
                conversation,
                messages,
            } if conversation == room => want(messages),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let conflux = Conflux::sign_in(&hs, &me);
    conflux.handle.send(BackendCommand::Join(id.0.clone()));
    conflux
        .expect("the joined room", |e| match e {
            BackendEvent::ConversationsReset(list) if list.iter().any(|c| c.id == id) => Some(()),
            _ => None,
        })
        .await;
    room.send(RoomMessageEventContent::text_plain("hello"))
        .await
        .unwrap();
    conflux
        .handle
        .send(BackendCommand::OpenConversation(id.clone()));
    let hello = expect_timeline(&conflux, "hello", &id, |messages| {
        messages
            .iter()
            .find(|m| m.body == "hello")
            .map(|m| m.id.clone())
    })
    .await;

    conflux.handle.send(BackendCommand::ToggleReaction {
        conversation: id.clone(),
        message_id: hello.clone(),
        key: "👍".into(),
    });
    expect_timeline(&conflux, "own reaction", &id, |messages| {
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

    conflux.handle.send(BackendCommand::SendText {
        conversation: id.clone(),
        body: "hi back".into(),
        reply_to: Some(hello.clone()),
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&conflux, "the reply, sent", &id, |messages| {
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
    conflux
        .expect("friend typing", |e| match e {
            BackendEvent::Typing {
                conversation,
                users,
            } if *conversation == id => {
                (users.len() == 1 && users[0].contains(&friend)).then_some(())
            }
            _ => None,
        })
        .await;

    room.send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, reply_event)
        .await
        .unwrap();
    expect_timeline(&conflux, "the reply, read", &id, |messages| {
        let reply = messages.iter().find(|m| m.body == "hi back")?;
        (reply.state == MessageState::Read).then_some(())
    })
    .await;
    conflux.stop().await;
}

/// Waits for the open thread's timeline, as `expect_timeline` does.
async fn expect_thread<T>(
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[Message]) -> Option<T>,
) -> T {
    conflux
        .expect(what, |e| match e {
            BackendEvent::ThreadReset {
                conversation,
                messages,
                ..
            } if conversation == room => want(messages),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let conflux = Conflux::sign_in(&hs, &me);
    conflux.handle.send(BackendCommand::Join(id.0.clone()));
    conflux
        .expect("the joined room", |e| match e {
            BackendEvent::ConversationsReset(list) if list.iter().any(|c| c.id == id) => Some(()),
            _ => None,
        })
        .await;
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
    conflux
        .expect("a counted and notified thread reply", |event| {
            match event {
                BackendEvent::Notify(n) if n.text == "first reply" => {
                    assert_eq!(n.thread.as_deref(), Some(root_event.as_str()));
                    notified = true;
                }
                BackendEvent::ConversationsReset(list) => {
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

    let (dir, account) = conflux.stop_keeping_data().await;
    let conflux = Conflux::restore(dir, account);
    conflux
        .expect("unread thread after restart", |event| match event {
            BackendEvent::ConversationsReset(list)
                if list.iter().any(|c| {
                    c.id == id && c.thread_unread.get(root_event.as_str()) == Some(&1)
                }) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    conflux.handle.send(BackendCommand::ListThreads {
        conversation: id.clone(),
        more: false,
    });
    conflux
        .expect("a list including the topic", |e| match e {
            BackendEvent::ThreadList { entries, error, .. } => {
                assert!(error.is_none(), "{error:?}");
                assert_eq!(entries[0].root, root_event.as_str());
                assert_eq!(entries[0].body, "a topic");
                assert_eq!(entries[0].summary.replies, 1);
                Some(())
            }
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::OpenConversation(id.clone()));

    // The room's timeline shows the thread on its first message, not the
    // reply.
    let root = expect_timeline(&conflux, "the thread's summary", &id, |messages| {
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

    conflux.handle.send(BackendCommand::MarkRead(id.clone()));
    conflux
        .expect(
            "reading the room leaves replies unread",
            |event| match event {
                BackendEvent::ConversationsReset(list)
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
    conflux.handle.send(BackendCommand::OpenThread {
        conversation: id.clone(),
        root: root.clone(),
    });
    conflux
        .handle
        .send(BackendCommand::LoadOlderInThread(id.clone()));
    let first_reply = expect_thread(&conflux, "the thread", &id, |messages| {
        let bodies: Vec<&str> = messages.iter().map(|m| m.body.as_str()).collect();
        (bodies == ["a topic", "first reply"]).then(|| messages[1].id.clone())
    })
    .await;

    room.send(RoomMessageEventContent::text_plain("unseen in the room"))
        .await
        .unwrap();
    expect_timeline(&conflux, "the new room message", &id, |messages| {
        messages
            .iter()
            .any(|m| m.body == "unseen in the room")
            .then_some(())
    })
    .await;
    conflux.handle.send(BackendCommand::MarkRead(id.clone()));
    conflux
        .expect("reading the thread leaves the room unread", |e| match e {
            BackendEvent::ConversationsReset(list)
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
    conflux.handle.send(BackendCommand::SendText {
        conversation: id.clone(),
        body: "my reply".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: Some(root.clone()),
    });
    conflux.handle.send(BackendCommand::ToggleReaction {
        conversation: id.clone(),
        message_id: first_reply.clone(),
        key: "👀".into(),
    });
    expect_thread(&conflux, "the reply and reaction", &id, |messages| {
        let mine = messages.iter().find(|m| m.body == "my reply")?;
        let reacted = messages.iter().find(|m| m.id == first_reply)?;
        (mine.state == MessageState::Sent && reacted.reactions.len() == 1).then_some(())
    })
    .await;
    expect_timeline(&conflux, "two replies", &id, |messages| {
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

    conflux.handle.send(BackendCommand::CloseThread(id.clone()));
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let conflux = Conflux::sign_in(&hs, &me);
    conflux.handle.send(BackendCommand::Join(id.0.clone()));
    conflux
        .expect("the joined room", |e| match e {
            BackendEvent::ConversationsReset(list) if list.iter().any(|c| c.id == id) => Some(()),
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::OpenConversation(id.clone()));
    conflux.handle.send(BackendCommand::SendText {
        conversation: id.clone(),
        body: "teh typo".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let typo = expect_timeline(&conflux, "the message, sent", &id, |messages| {
        let m = messages.iter().find(|m| m.body == "teh typo")?;
        (m.state == MessageState::Sent).then(|| m.id.clone())
    })
    .await;

    conflux.handle.send(BackendCommand::EditMessage {
        conversation: id.clone(),
        message_id: typo.clone(),
        body: "the typo, fixed".into(),
    });
    expect_timeline(&conflux, "the edit", &id, |messages| {
        let m = messages.iter().find(|m| m.id == typo)?;
        (m.body == "the typo, fixed" && m.edited).then_some(())
    })
    .await;

    // The friend receives a replacement event.
    find_in_room(&room, "the friend never saw the edit", |message| {
        matches!(message.content.relates_to, Some(Relation::Replacement(_)))
    })
    .await;

    conflux.handle.send(BackendCommand::DeleteMessage {
        conversation: id.clone(),
        message_id: typo.clone(),
    });
    expect_timeline(&conflux, "the deletion", &id, |messages| {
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
async fn expect_preview(conflux: &Conflux, id: &ConversationId, who: &str, ending: &str) {
    conflux
        .expect(
            &format!("a preview naming {who}, ending {ending:?}"),
            |e| match e {
                BackendEvent::ConversationsReset(list) => list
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
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let conflux = Conflux::sign_in(&hs, &me);
    conflux.handle.send(BackendCommand::Join(id.0.clone()));
    expect_preview(&conflux, &id, &me, " joined").await;

    // A group room names who wrote it.
    room.send(RoomMessageEventContent::text_plain("hello there"))
        .await
        .unwrap();
    expect_preview(&conflux, &id, &friend, ": hello there").await;

    conflux
        .handle
        .send(BackendCommand::OpenConversation(id.clone()));
    conflux.handle.send(BackendCommand::SendText {
        conversation: id.clone(),
        body: "hi back".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let mine = expect_timeline(&conflux, "the message, sent", &id, |messages| {
        let m = messages.iter().find(|m| m.body == "hi back")?;
        (m.state == MessageState::Sent).then(|| m.id.clone())
    })
    .await;
    expect_preview(&conflux, &id, &me, ": hi back").await;

    conflux.handle.send(BackendCommand::EditMessage {
        conversation: id.clone(),
        message_id: mine,
        body: "hi back, edited".into(),
    });
    expect_preview(&conflux, &id, &me, ": hi back, edited").await;
    conflux.stop().await;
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
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let conflux = Conflux::sign_in(&hs, &me);
    conflux.handle.send(BackendCommand::Join(room_id.0.clone()));
    conflux
        .expect("the joined room", |e| match e {
            BackendEvent::ConversationsReset(list) if list.iter().any(|c| c.id == room_id) => {
                Some(())
            }
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::OpenConversation(room_id.clone()));

    // A 1×1 PNG and a text file.
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("dot.png");
    std::fs::write(&png, PNG).unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "hello file").unwrap();
    for path in [&png, &notes] {
        conflux.handle.send(BackendCommand::SendFile {
            conversation: room_id.clone(),
            path: path.clone(),
            thread: None,
        });
    }
    let (image, file) = expect_timeline(&conflux, "both files, sent", &room_id, |messages| {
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

    for (message, thumbnail) in [(&image, true), (&file, false)] {
        conflux.handle.send(BackendCommand::FetchMedia {
            conversation: room_id.clone(),
            message_id: message.id.clone(),
            thumbnail,
        });
    }
    let mut results = HashMap::new();
    conflux
        .expect("both downloads", |e| {
            if let BackendEvent::Media {
                message_id, result, ..
            } = e
            {
                results.insert(message_id.clone(), result.clone());
            }
            (results.len() == 2).then_some(())
        })
        .await;
    // A server thumbnail of a 1×1 image may be re-encoded; it must exist.
    let thumbnail = results[&image.id].clone().expect("thumbnail");
    assert!(!thumbnail.is_empty());
    let text = results[&file.id].clone().expect("file");
    assert_eq!(text.as_slice(), b"hello file");

    let saved = dir.path().join("saved.txt");
    conflux.handle.send(BackendCommand::SaveMedia {
        conversation: room_id.clone(),
        message_id: file.id.clone(),
        path: saved.clone(),
    });
    tokio::time::timeout(STEP, async {
        while std::fs::read(&saved).ok().as_deref() != Some(b"hello file".as_slice()) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the file was never saved");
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
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    want: Option<&dyn Fn(&conflux_core::Conversation) -> bool>,
) {
    conflux
        .expect(what, |e| {
            let BackendEvent::ConversationsReset(list) = e else {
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
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);

    // A user ID that is not one is refused before anything is sent.
    alice_conflux
        .handle
        .send(BackendCommand::AddContact("bob".into()));
    alice_conflux
        .expect("the refusal", |e| match e {
            BackendEvent::Error(message) => Some(message.clone()),
            _ => None,
        })
        .await;

    // Alice starts a direct chat; it is ready once created.
    alice_conflux
        .handle
        .send(BackendCommand::AddContact(format!(" {bob_id} ")));
    let room = alice_conflux
        .expect("the new chat", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(&alice_conflux, "the chat listed", &room, Some(&|_| true)).await;

    // Bob sees an invitation from Alice to a direct chat, with nothing to
    // show until he answers.
    expect_listed(
        &bob_conflux,
        "the invitation",
        &room,
        Some(&|c| {
            c.kind == conflux_core::ConversationKind::Direct
                && c.invite.as_ref().is_some_and(|i| {
                    i.inviter.as_deref().is_some_and(|n| n.contains(&alice))
                        && i.inviter_address
                            .as_deref()
                            .is_some_and(|a| a.starts_with(&format!("@{alice}:")))
                })
        }),
    )
    .await;
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    bob_conflux
        .expect("an empty timeline", |e| match e {
            BackendEvent::HistoryExhausted(c) if *c == room => Some(()),
            BackendEvent::TimelineReset {
                conversation,
                messages,
            } if *conversation == room => {
                assert!(messages.is_empty());
                None
            }
            _ => None,
        })
        .await;
    bob_conflux
        .handle
        .send(BackendCommand::MarkRead(room.clone()));

    // He accepts: the chat is ready and no longer an invitation.
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    bob_conflux
        .expect("joined", |e| match e {
            BackendEvent::ConversationReady(id) if *id == room => Some(()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_conflux,
        "the joined chat",
        &room,
        Some(&|c| c.invite.is_none()),
    )
    .await;

    // Messages go both ways in the room he joined from the open invitation.
    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    alice_conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "hello bob".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&bob_conflux, "Alice's message", &room, |messages| {
        messages.iter().any(|m| m.body == "hello bob").then_some(())
    })
    .await;
    bob_conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "hi alice".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_timeline(&alice_conflux, "Bob's answer", &room, |messages| {
        messages
            .iter()
            .any(|m| m.body == "hi alice" && m.state != MessageState::Sending)
            .then_some(())
    })
    .await;

    // Starting a chat with Bob again opens the same one.
    alice_conflux
        .handle
        .send(BackendCommand::AddContact(bob_id.clone()));
    let again = alice_conflux
        .expect("the same chat", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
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
        &bob_conflux,
        "the group invitation",
        &group,
        Some(&|c| {
            c.kind == conflux_core::ConversationKind::Group
                && c.name == "Book club"
                && c.invite
                    .as_ref()
                    .is_some_and(|i| i.inviter.as_deref().is_some_and(|n| n.contains(&carol)))
        }),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: group.clone(),
        accept: false,
    });
    expect_listed(&bob_conflux, "the declined room gone", &group, None).await;

    // Bob leaves the direct chat; it is gone from his list.
    bob_conflux
        .handle
        .send(BackendCommand::LeaveConversation(room.clone()));
    expect_listed(&bob_conflux, "the left chat gone", &room, None).await;

    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

/// Waits for a notification from `room`, failing on any with the text
/// `unwanted`.
async fn expect_notification(
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    unwanted: Option<&str>,
) -> Notification {
    conflux
        .expect(what, |e| match e {
            BackendEvent::Notify(n) if Some(n.text.as_str()) == unwanted => {
                panic!("{what}: notified of {n:?}")
            }
            BackendEvent::Notify(n) if n.conversation == *room => Some(n.clone()),
            _ => None,
        })
        .await
}

fn set_notify(conflux: &Conflux, room: &ConversationId, level: NotifyLevel) {
    conflux.handle.send(BackendCommand::SetNotify {
        conversation: room.clone(),
        level,
    });
}

/// Bob finds Alice among the room's members and mentions her: with her
/// room set to mentions only, she is notified.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);

    let mut create = create_room::v3::Request::new();
    create.name = Some("Plans".into());
    create.invite = vec![
        alice_id.as_str().try_into().unwrap(),
        bob_id.as_str().try_into().unwrap(),
    ];
    let plans = carol_client.create_room(create).await.unwrap();
    let plans_id = ConversationId(plans.room_id().to_string());
    for conflux in [&alice_conflux, &bob_conflux] {
        expect_listed(
            conflux,
            "the invitation",
            &plans_id,
            Some(&|c| c.invite.is_some()),
        )
        .await;
        conflux.handle.send(BackendCommand::AnswerInvite {
            conversation: plans_id.clone(),
            accept: true,
        });
        expect_listed(conflux, "joined", &plans_id, Some(&|c| c.invite.is_none())).await;
    }
    set_notify(&alice_conflux, &plans_id, NotifyLevel::Mentions);
    expect_listed(
        &alice_conflux,
        "mentions only",
        &plans_id,
        Some(&|c| c.notify == NotifyLevel::Mentions),
    )
    .await;

    // Bob types "@" and the start of Alice's name.
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(plans_id.clone()));
    let query = alice[..3].to_owned();
    bob_conflux.handle.send(BackendCommand::FindMembers {
        conversation: plans_id.clone(),
        query: query.clone(),
    });
    let found = bob_conflux
        .expect("members found", |e| match e {
            BackendEvent::MemberMatches {
                conversation,
                query: q,
                members,
            } if *conversation == plans_id && *q == query => Some(members.clone()),
            _ => None,
        })
        .await;
    let member = found
        .iter()
        .find(|m| m.id == alice_id)
        .unwrap_or_else(|| panic!("Alice among {found:?}"))
        .clone();
    assert!(found.iter().all(|m| m.id != bob_id), "{found:?}");

    let says = |body: String, mentions: Vec<conflux_core::Member>| {
        bob_conflux.handle.send(BackendCommand::SendText {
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
    let n = expect_notification(&alice_conflux, "the mention", &plans_id, Some("Anyone?")).await;
    assert!(n.mention, "{n:?}");
    assert!(n.text.contains("are you coming?"), "{n:?}");

    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);

    // Carol's invitation notifies Alice.
    let mut create = create_room::v3::Request::new();
    create.name = Some("Plans".into());
    create.invite = vec![alice_id.as_str().try_into().unwrap()];
    let plans = carol_client.create_room(create).await.unwrap();
    let plans_id = ConversationId(plans.room_id().to_string());
    let n = expect_notification(&alice_conflux, "the invitation", &plans_id, None).await;
    assert!(!n.actionable);
    assert!(n.text.contains("invited you"), "{n:?}");
    alice_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: plans_id.clone(),
        accept: true,
    });
    expect_listed(
        &alice_conflux,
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
    let n = expect_notification(&alice_conflux, "Carol's message", &plans_id, None).await;
    assert_eq!(n.title, "Plans");
    assert_eq!(n.sender.as_deref(), Some(carol.as_str()));
    assert_eq!((n.text.as_str(), n.mention), ("Who is coming?", false));

    // With Mentions, only the message mentioning her does. Synapse's push
    // rules count only intentional mentions (`m.mentions`), not her name in
    // the text.
    set_notify(&alice_conflux, &plans_id, NotifyLevel::Mentions);
    expect_listed(
        &alice_conflux,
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
    let n = expect_notification(&alice_conflux, "the mention", &plans_id, Some("Anyone?")).await;
    assert!(n.mention, "{n:?}");

    // Bob's encrypted direct messages notify her with his name alone.
    bob_conflux
        .handle
        .send(BackendCommand::AddContact(alice_id.clone()));
    let dm = bob_conflux
        .expect("the new chat", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_notification(&alice_conflux, "the chat invitation", &dm, None).await;
    alice_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: dm.clone(),
        accept: true,
    });
    alice_conflux
        .expect("joined", |e| match e {
            BackendEvent::ConversationReady(id) if *id == dm => Some(()),
            _ => None,
        })
        .await;
    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(dm.clone()));
    let bob_says = |body: &str| {
        bob_conflux.handle.send(BackendCommand::SendText {
            conversation: dm.clone(),
            body: body.into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        })
    };
    bob_says("Lunch?");
    let n = expect_notification(&alice_conflux, "Bob's message", &dm, None).await;
    assert_eq!(n.title, bob);
    assert_eq!((n.sender.as_deref(), n.text.as_str()), (None, "Lunch?"));

    // Off silences the chat, and Default brings it back.
    set_notify(&alice_conflux, &dm, NotifyLevel::Off);
    expect_listed(
        &alice_conflux,
        "notifications off",
        &dm,
        Some(&|c| c.notify == NotifyLevel::Off),
    )
    .await;
    bob_says("Pizza?");
    alice_conflux
        .expect("the silenced message", |e| match e {
            BackendEvent::Notify(n) => panic!("notified of {n:?}"),
            BackendEvent::TimelineReset {
                conversation,
                messages,
            } if *conversation == dm => messages.iter().any(|m| m.body == "Pizza?").then_some(()),
            _ => None,
        })
        .await;
    set_notify(&alice_conflux, &dm, NotifyLevel::Default);
    expect_listed(
        &alice_conflux,
        "notifications back",
        &dm,
        Some(&|c| c.notify == NotifyLevel::Default),
    )
    .await;
    bob_says("Pasta?");
    let n = expect_notification(&alice_conflux, "the next message", &dm, Some("Pizza?")).await;
    assert_eq!(n.text, "Pasta?");

    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

/// Waits for a room list in which `room`'s other person has `trust`.
async fn expect_peer(
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    user: &str,
    trust: IdentityTrust,
) {
    expect_listed(
        conflux,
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

async fn expect_with(conflux: &Conflux, name: &str) {
    conflux
        .expect("who the verification is with", |e| match e {
            BackendEvent::VerificationWith(VerificationPeer::User(n)) if n.contains(name) => {
                Some(())
            }
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn people_verify_each_other_and_see_identity_changes() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    register(&hs, &alice).await;
    register(&hs, &bob).await;
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    // Signing in sets up cross-signing, which verifies each first device.
    for conflux in [&alice_conflux, &bob_conflux] {
        conflux
            .expect("a verified device", |e| match e {
                BackendEvent::Encryption(s) if s.device == DeviceTrust::Verified => Some(()),
                _ => None,
            })
            .await;
    }
    let bob_id = format!("@{bob}:{}", hs_name(&hs).await);

    // A direct chat, joined by both, with a message so keys are exchanged.
    alice_conflux
        .handle
        .send(BackendCommand::AddContact(bob_id.clone()));
    let room = alice_conflux
        .expect("the chat", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_conflux,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    alice_conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "shall we verify?".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_peer(
        &alice_conflux,
        "Bob unverified",
        &room,
        &bob_id,
        IdentityTrust::Unverified,
    )
    .await;

    // Alice asks; Bob accepts; both compare and confirm.
    alice_conflux
        .handle
        .send(BackendCommand::VerifyUser(bob_id.clone()));
    expect_with(&alice_conflux, &bob).await;
    expect_with(&bob_conflux, &alice).await;
    bob_conflux
        .stage("Alice's request", |s| {
            matches!(s, VerificationStage::Incoming { .. })
        })
        .await;
    bob_conflux.handle.send(BackendCommand::AcceptVerification);
    let compare = |s: &VerificationStage| matches!(s, VerificationStage::Compare { .. });
    let alice_sees = alice_conflux.stage("emojis for Alice", compare).await;
    let bob_sees = bob_conflux.stage("emojis for Bob", compare).await;
    assert_eq!(emoji_symbols(&alice_sees), emoji_symbols(&bob_sees));
    alice_conflux
        .handle
        .send(BackendCommand::ConfirmVerification(true));
    bob_conflux
        .handle
        .send(BackendCommand::ConfirmVerification(true));
    let done = |s: &VerificationStage| *s == VerificationStage::Done;
    alice_conflux.stage("verified for Alice", done).await;
    bob_conflux.stage("verified for Bob", done).await;
    expect_peer(
        &alice_conflux,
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
        &alice_conflux,
        "Bob changed",
        &room,
        &bob_id,
        IdentityTrust::Changed,
    )
    .await;

    // Alice withdraws the verification and keeps chatting unverified.
    alice_conflux
        .handle
        .send(BackendCommand::WithdrawVerification(bob_id.clone()));
    expect_peer(
        &alice_conflux,
        "Bob unverified again",
        &room,
        &bob_id,
        IdentityTrust::Unverified,
    )
    .await;

    alice_conflux.stop().await;
    bob_conflux.stop().await;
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
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&conflux_core::ConversationDetails) -> bool,
) {
    conflux
        .expect(what, |e| match e {
            BackendEvent::Details(d) if d.conversation == *room && want(d) => Some(()),
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    let carol_conflux = Conflux::sign_in(&hs, &carol);

    // Alice creates a private room for Bob: encrypted, and hers to change.
    alice_conflux.handle.send(BackendCommand::CreateRoom {
        name: "Garden club".into(),
        private: true,
        invite: vec![bob_id.clone()],
    });
    let room = alice_conflux
        .expect("the new room", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_conflux,
        "the room listed",
        &room,
        Some(&|c| {
            c.name == "Garden club"
                && c.encrypted
                && c.kind == conflux_core::ConversationKind::Group
        }),
    )
    .await;
    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    expect_details(&alice_conflux, "Alice's rights", &room, |d| {
        d.can_rename && d.can_set_topic && d.can_invite && !d.can_remove
    })
    .await;

    // Bob joins; he may invite people, as in any private room, but not
    // change it.
    expect_listed(
        &bob_conflux,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    bob_conflux
        .expect("joined", |e| match e {
            BackendEvent::ConversationReady(id) if *id == room => Some(()),
            _ => None,
        })
        .await;
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    expect_details(&bob_conflux, "Bob's rights", &room, |d| {
        !d.can_rename && !d.can_set_topic && d.can_invite
    })
    .await;

    // Alice gives it a topic and a new name, which Bob sees.
    alice_conflux.handle.send(BackendCommand::SetTopic {
        conversation: room.clone(),
        topic: "Tomatoes and beans".into(),
    });
    expect_details(&bob_conflux, "the topic", &room, |d| {
        d.topic.as_deref() == Some("Tomatoes and beans")
    })
    .await;
    alice_conflux.handle.send(BackendCommand::Rename {
        conversation: room.clone(),
        name: "Allotment".into(),
    });
    expect_listed(
        &bob_conflux,
        "the new name",
        &room,
        Some(&|c| c.name == "Allotment"),
    )
    .await;

    // Alice invites Carol.
    alice_conflux.handle.send(BackendCommand::Invite {
        conversation: room.clone(),
        address: carol_id.clone(),
    });
    expect_listed(
        &carol_conflux,
        "Carol's invitation",
        &room,
        Some(&|c| c.invite.is_some() && c.name == "Allotment"),
    )
    .await;

    // A public room is not encrypted, and Carol joins it by its ID.
    alice_conflux.handle.send(BackendCommand::CreateRoom {
        name: "Open garden".into(),
        private: false,
        invite: vec![],
    });
    let open = alice_conflux
        .expect("the public room", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_conflux,
        "the public room listed",
        &open,
        Some(&|c| c.name == "Open garden" && !c.encrypted),
    )
    .await;
    carol_conflux
        .handle
        .send(BackendCommand::Join(open.0.clone()));
    carol_conflux
        .expect("joined the public room", |e| match e {
            BackendEvent::ConversationReady(id) if *id == open => Some(()),
            _ => None,
        })
        .await;

    for conflux in [alice_conflux, bob_conflux, carol_conflux] {
        conflux.stop().await;
    }
}

/// Someone the user never verified resets their identity: the open chat
/// reports it until the user acknowledges it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn identity_resets_of_unverified_people_are_reported() {
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    register(&hs, &alice).await;
    register(&hs, &bob).await;
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    let bob_id = format!("@{bob}:{}", hs_name(&hs).await);

    alice_conflux
        .handle
        .send(BackendCommand::AddContact(bob_id.clone()));
    let room = alice_conflux
        .expect("the chat", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &bob_conflux,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    alice_conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "hello".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    expect_peer(
        &alice_conflux,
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
        expect_identity_changes(&alice_conflux, "Bob's reset", &room, |c| !c.is_empty()).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].user_id, bob_id);
    assert!(!changes[0].verified_before);

    // Alice acknowledges it, and the warning goes.
    alice_conflux
        .handle
        .send(BackendCommand::AcceptIdentity(bob_id.clone()));
    expect_identity_changes(&alice_conflux, "the warning gone", &room, |c| c.is_empty()).await;

    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

async fn expect_identity_changes(
    conflux: &Conflux,
    what: &str,
    room: &ConversationId,
    want: impl Fn(&[IdentityChange]) -> bool,
) -> Vec<IdentityChange> {
    conflux
        .expect(what, |e| match e {
            BackendEvent::IdentityChanges {
                conversation,
                changes,
            } if conversation == room && want(changes) => Some(changes.clone()),
            _ => None,
        })
        .await
}

/// A new device without the recovery key resets the user's encryption,
/// with the account password, and gets a new key that works on the next
/// device; the old one no longer does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn a_lost_recovery_key_is_reset_on_a_new_device() {
    let hs = homeserver();
    let user = unique("lostkey");
    register(&hs, &user).await;
    let other = OtherDevice::sign_in(&hs, &user).await;
    let old_key = other.client.encryption().recovery().enable().await.unwrap();

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    conflux
        .handle
        .send(BackendCommand::ResetRecovery { password: None });
    assert_eq!(
        reset_needs(&conflux, "the password asked for").await,
        ResetAuth::Password { retry: false }
    );
    conflux.handle.send(BackendCommand::ResetRecovery {
        password: Some("not the password".into()),
    });
    assert_eq!(
        reset_needs(&conflux, "a wrong password refused").await,
        ResetAuth::Password { retry: true }
    );
    conflux.handle.send(BackendCommand::ResetRecovery {
        password: Some(PASSWORD.into()),
    });
    let new_key = expect_recovery_key(&conflux).await;
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    conflux.stop().await;

    expect_keys_on_a_new_device(&hs, &user, &old_key, &new_key).await;
}

/// A verified device makes a new recovery key without resetting anything
/// else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn a_verified_device_makes_a_new_recovery_key() {
    let hs = homeserver();
    let user = unique("newkey");
    register(&hs, &user).await;
    let first = Conflux::sign_in(&hs, &user);
    first
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    first.handle.send(BackendCommand::EnableRecovery);
    let old_key = expect_recovery_key(&first).await;
    first
        .handle
        .send(BackendCommand::ResetRecovery { password: None });
    let new_key = first
        .expect("a new key", |e| match e {
            BackendEvent::RecoveryKey(key) => Some(key.clone()),
            BackendEvent::ResetNeeds(auth) => panic!("a verified device was asked for {auth:?}"),
            BackendEvent::RecoveryFailed(reason) => panic!("resetting the key: {reason}"),
            _ => None,
        })
        .await;
    assert_ne!(old_key, new_key);
    first.stop().await;

    expect_keys_on_a_new_device(&hs, &user, &old_key, &new_key).await;
}

async fn reset_needs(conflux: &Conflux, what: &str) -> ResetAuth {
    conflux
        .expect(what, |e| match e {
            BackendEvent::ResetNeeds(auth) => Some(auth.clone()),
            BackendEvent::RecoveryFailed(reason) => panic!("{what}: {reason}"),
            _ => None,
        })
        .await
}

async fn expect_recovery_key(conflux: &Conflux) -> String {
    conflux
        .expect("a recovery key", |e| match e {
            BackendEvent::RecoveryKey(key) => Some(key.clone()),
            BackendEvent::RecoveryFailed(reason) => panic!("recovery: {reason}"),
            _ => None,
        })
        .await
}

/// On a new device, `old_key` no longer unlocks recovery and `new_key`
/// does.
async fn expect_keys_on_a_new_device(hs: &str, user: &str, old_key: &str, new_key: &str) {
    let next = Conflux::sign_in(hs, user);
    next.expect_trust(DeviceTrust::Unverified, RecoveryStatus::Incomplete)
        .await;
    next.handle.send(BackendCommand::Recover(old_key.into()));
    next.expect("the old key refused", |e| match e {
        BackendEvent::RecoveryFailed(_) => Some(()),
        BackendEvent::RecoveryUnlocked => panic!("the old key still works"),
        _ => None,
    })
    .await;
    next.handle.send(BackendCommand::Recover(new_key.into()));
    next.expect_trust(DeviceTrust::Verified, RecoveryStatus::Enabled)
        .await;
    next.stop().await;
}

/// The other device scans the QR code Conflux shows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn another_device_scans_the_qr_code() {
    qr_verification(true).await;
}

/// Conflux shows a QR code, but the user compares emojis instead.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn emojis_instead_of_the_qr_code() {
    qr_verification(false).await;
}

async fn qr_verification(scan: bool) {
    let hs = homeserver();
    let user = unique("qr");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let conflux = Conflux::sign_in(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    conflux.handle.send(BackendCommand::StartVerification);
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
    let shown = conflux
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
        conflux
            .stage("the scan", |s| *s == VerificationStage::QrScanned)
            .await;
        conflux
            .handle
            .send(BackendCommand::ConfirmVerification(true));
        conflux
            .stage("the confirmation", |s| *s == VerificationStage::QrConfirmed)
            .await;
        conflux
            .stage("done", |s| *s == VerificationStage::Done)
            .await;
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
        conflux.handle.send(BackendCommand::VerifyWithEmojis);
        let compare = conflux
            .stage("emojis", |s| matches!(s, VerificationStage::Compare { .. }))
            .await;
        conflux
            .handle
            .send(BackendCommand::ConfirmVerification(true));
        conflux
            .stage("done", |s| *s == VerificationStage::Done)
            .await;
        let theirs = tokio::time::timeout(STEP, other_side)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(emoji_symbols(&compare), theirs);
    }
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    conflux.stop().await;
}

/// Conflux scans the code of a device that cannot scan, such as Element on
/// a computer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn conflux_scans_the_other_devices_code() {
    conflux_scans(false).await;
}

/// Both devices can scan; Conflux scans the other's code rather than
/// showing its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn conflux_scans_instead_of_showing() {
    conflux_scans(true).await;
}

/// A code whose keys differ from the ones Conflux knows ends the
/// verification: someone may be showing their own code.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn a_code_with_other_keys_cancels() {
    let hs = homeserver();
    let user = unique("scanbad");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;
    let conflux = Conflux::sign_in_with_camera(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    conflux.handle.send(BackendCommand::StartVerification);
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
    conflux
        .stage("scanning", |s| *s == VerificationStage::ScanQr)
        .await;
    let theirs = request.generate_qr_code().await.unwrap().unwrap();
    let mut code = theirs.to_bytes().unwrap();
    // Two Ed25519 keys follow the flow ID: swapped, both are real keys but
    // not the ones Conflux expects.
    let keys = 10 + usize::from(u16::from_be_bytes([code[8], code[9]]));
    let (first, rest) = code[keys..].split_at_mut(32);
    first.swap_with_slice(&mut rest[..32]);
    conflux.handle.send(BackendCommand::ScannedQr(code));
    let cancelled = conflux
        .expect("the verification cancelled", |e| match e {
            BackendEvent::Verification(VerificationStage::Cancelled(reason)) => {
                Some(reason.clone())
            }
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
    conflux.stop().await;
}

async fn conflux_scans(other_scans: bool) {
    let hs = homeserver();
    let user = unique("scan");
    register(&hs, &user).await;
    let mut other = OtherDevice::sign_in(&hs, &user).await;

    let conflux = Conflux::sign_in_with_camera(&hs, &user);
    conflux
        .expect_trust(DeviceTrust::Unverified, RecoveryStatus::Disabled)
        .await;
    conflux.handle.send(BackendCommand::StartVerification);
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
        conflux
            .stage("Conflux's code, and scanning", |s| {
                matches!(s, VerificationStage::ShowQr { scan: true, .. })
            })
            .await;
    } else {
        conflux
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
        conflux.handle.send(BackendCommand::ScannedQr(code));
        let reason = conflux
            .expect("the wrong code refused", |e| match e {
                BackendEvent::Error(reason) => Some(reason.clone()),
                _ => None,
            })
            .await;
        assert!(reason.contains(refusal), "{reason}");
    }

    conflux
        .handle
        .send(BackendCommand::ScannedQr(theirs.to_bytes().unwrap()));
    conflux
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
    conflux
        .stage("done", |s| *s == VerificationStage::Done)
        .await;
    conflux
        .expect_trust(DeviceTrust::Verified, RecoveryStatus::Disabled)
        .await;
    conflux.stop().await;
}

/// Reads a QR code from its modules, as a camera would from the screen.
fn read_qr(width: usize, modules: &[bool]) -> Vec<u8> {
    const SCALE: usize = 4;
    const QUIET: usize = 4;
    let side = (width + 2 * QUIET) * SCALE;
    let mut image = rqrr::PreparedImage::prepare_from_bitmap(side, side, |x, y| {
        let (x, y) = (x / SCALE, y / SCALE);
        (QUIET..width + QUIET).contains(&x)
            && (QUIET..width + QUIET).contains(&y)
            && modules[(y - QUIET) * width + (x - QUIET)]
    });
    let grids = image.detect_grids();
    assert_eq!(grids.len(), 1, "one QR code");
    let mut bytes = Vec::new();
    grids[0].decode_to(&mut bytes).expect("a readable QR code");
    bytes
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
/// `None`, none of Conflux's), and returns it.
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
                .find(|p| p.ids.app_id == "rocks.conflux.app")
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    alice_conflux
        .handle
        .send(BackendCommand::SetPush(Some(PushEndpoint {
            url: endpoint.clone(),
            keys: None,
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
    bob_conflux.handle.send(BackendCommand::CreateRoom {
        name: "Night owls".into(),
        private: true,
        invite: vec![alice_id],
    });
    let room = bob_conflux
        .expect("the new room", |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await;
    expect_listed(
        &alice_conflux,
        "the invitation",
        &room,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    alice_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    expect_listed(
        &alice_conflux,
        "joined",
        &room,
        Some(&|c| c.invite.is_none()),
    )
    .await;

    // Alice's app is closed when Bob writes; her server pushes.
    let (alice_dir, alice_account) = alice_conflux.stop_keeping_data().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    while pushes.try_recv().is_ok() {}
    bob_conflux.handle.send(BackendCommand::SendText {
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
    let alice_conflux = Conflux::restore(alice_dir, alice_account);
    alice_conflux
        .handle
        .send(BackendCommand::Pushed(serde_json::to_vec(&push).unwrap()));
    let notified = expect_notification(&alice_conflux, "the pushed message", &room, None).await;
    assert_eq!(notified.text, "Are you awake?");
    assert_eq!(notified.title, "Night owls");
    assert_eq!(notified.sender.as_deref(), Some(bob.as_str()));

    // Push stops when asked.
    alice_conflux.handle.send(BackendCommand::SetPush(None));
    assert_eq!(expect_pusher(&alice_other, None).await, None);
    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

impl Conflux {
    /// Creates `user`'s account on `hs` from Conflux's sign-in form.
    fn register_new(hs: &str, user: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Matrix,
            user: user.into(),
            server: hs.into(),
            password: PASSWORD.into(),
            browser: false,
            register: true,
            token: None,
        });
        let (handle, ctx) =
            account_channels(AccountId::generate(Protocol::Matrix), mode, tx, storage);
        let task = tokio::spawn(conflux_matrix::run(ctx));
        Self {
            events,
            handle,
            task,
            _dir: dir,
        }
    }

    async fn ready(&self, what: &str) -> ConversationId {
        self.expect(what, |e| match e {
            BackendEvent::ConversationReady(id) => Some(id.clone()),
            _ => None,
        })
        .await
    }

    async fn members(
        &self,
        what: &str,
        room: &ConversationId,
        want: impl Fn(&[conflux_core::Member]) -> bool,
    ) {
        self.expect(what, |e| match e {
            BackendEvent::Members {
                conversation,
                members,
            } if conversation == room && want(members) => Some(()),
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
    want: impl Fn(&conflux_core::RoomSettings) -> bool,
) -> impl Fn(&conflux_core::ConversationDetails) -> bool {
    move |d| d.room.as_ref().is_some_and(&want)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn registering_creates_the_account_and_signs_in() {
    let hs = homeserver();
    let user = unique("newcomer");
    let conflux = Conflux::register_new(&hs, &user);
    let id = conflux
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
            _ => None,
        })
        .await;
    assert!(id.starts_with(&format!("@{user}:")), "{id}");
    conflux.stop().await;

    // The name is someone's now.
    let again = Conflux::register_new(&hs, &user);
    let reason = again
        .expect("the refusal", |e| match e {
            BackendEvent::LoginFailed(reason) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(reason.contains("taken"), "{reason}");
    // The account signs in like any other.
    Conflux::sign_in(&hs, &user)
        .expect("signed in with the password", |e| match e {
            BackendEvent::LoggedIn { .. } => Some(()),
            _ => None,
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn rooms_are_filed_marked_unread_and_pinned() {
    use conflux_core::ConversationTag;
    let hs = homeserver();
    let alice = unique("alice");
    register(&hs, &alice).await;
    let conflux = Conflux::sign_in(&hs, &alice);
    conflux.handle.send(BackendCommand::CreateRoom {
        name: "Notes".into(),
        private: false,
        invite: Vec::new(),
    });
    let room = conflux.ready("the new room").await;
    expect_listed(&conflux, "the room", &room, Some(&|c| !c.favourite)).await;

    let tag = |tag, on| BackendCommand::SetTag {
        conversation: room.clone(),
        tag,
        on,
    };
    conflux.handle.send(tag(ConversationTag::Favourite, true));
    expect_listed(&conflux, "a favourite", &room, Some(&|c| c.favourite)).await;
    conflux
        .handle
        .send(tag(ConversationTag::User("Work".into()), true));
    expect_listed(
        &conflux,
        "in Work",
        &room,
        Some(&|c| c.tags == ["Work"] && c.favourite),
    )
    .await;
    // Low priority and favourite exclude each other.
    conflux.handle.send(tag(ConversationTag::LowPriority, true));
    expect_listed(
        &conflux,
        "low priority",
        &room,
        Some(&|c| c.low_priority && !c.favourite),
    )
    .await;
    conflux
        .handle
        .send(tag(ConversationTag::User("Work".into()), false));
    expect_listed(&conflux, "out of Work", &room, Some(&|c| c.tags.is_empty())).await;

    conflux.handle.send(BackendCommand::SetMarkedUnread {
        conversation: room.clone(),
        unread: true,
    });
    expect_listed(&conflux, "marked unread", &room, Some(&|c| c.marked_unread)).await;
    // Reading it clears the mark.
    conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    conflux.handle.send(BackendCommand::MarkRead(room.clone()));
    expect_listed(&conflux, "read again", &room, Some(&|c| !c.marked_unread)).await;

    conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "pin me".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let event_id = expect_timeline(&conflux, "the sent message", &room, |messages| {
        messages
            .iter()
            .find(|m| m.body == "pin me")
            .and_then(|m| m.event_id.clone())
    })
    .await;
    expect_details(
        &conflux,
        "the right to pin",
        &room,
        room_settings(|r| r.can_pin && r.pinned.is_empty()),
    )
    .await;
    conflux.handle.send(BackendCommand::SetPinned {
        conversation: room.clone(),
        event_id: event_id.clone(),
        pinned: true,
    });
    expect_details(
        &conflux,
        "pinned",
        &room,
        room_settings(|r| r.pinned == [event_id.clone()]),
    )
    .await;
    conflux
        .expect("the pinned message", |e| match e {
            BackendEvent::Pinned {
                conversation,
                messages,
            } if *conversation == room && messages.iter().any(|m| m.body == "pin me") => Some(()),
            _ => None,
        })
        .await;
    conflux.handle.send(BackendCommand::SetPinned {
        conversation: room.clone(),
        event_id,
        pinned: false,
    });
    expect_details(
        &conflux,
        "unpinned",
        &room,
        room_settings(|r| r.pinned.is_empty()),
    )
    .await;
    conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn moderators_manage_members_addresses_and_access() {
    use conflux_core::{HistoryVisibility, JoinRule, Membership, ReportTarget};
    let hs = homeserver();
    let alice = unique("alice");
    let bob = unique("bob");
    for user in [&alice, &bob] {
        register(&hs, user).await;
    }
    let server = hs_name(&hs).await;
    let bob_id = format!("@{bob}:{server}");
    let alice_id = format!("@{alice}:{server}");
    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);

    alice_conflux.handle.send(BackendCommand::CreateRoom {
        name: "Town square".into(),
        private: false,
        invite: Vec::new(),
    });
    let room = alice_conflux.ready("the new room").await;
    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    expect_details(
        &alice_conflux,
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
        }),
    )
    .await;

    // Addresses: the first is the main one.
    let name = unique("town");
    let main = format!("#{name}:{server}");
    alice_conflux.handle.send(BackendCommand::AddAlias {
        conversation: room.clone(),
        alias: name.clone(),
    });
    expect_details(
        &alice_conflux,
        "the main address",
        &room,
        room_settings(|r| r.main_alias.as_deref() == Some(main.as_str())),
    )
    .await;
    let second = format!("#{name}-2:{server}");
    alice_conflux.handle.send(BackendCommand::AddAlias {
        conversation: room.clone(),
        alias: second.clone(),
    });
    expect_details(
        &alice_conflux,
        "another address",
        &room,
        room_settings(|r| r.alt_aliases == [second.clone()]),
    )
    .await;
    alice_conflux.handle.send(BackendCommand::SetMainAlias {
        conversation: room.clone(),
        alias: second.clone(),
    });
    expect_details(
        &alice_conflux,
        "the other address made main",
        &room,
        room_settings(|r| {
            r.main_alias.as_deref() == Some(second.as_str()) && r.alt_aliases == [main.clone()]
        }),
    )
    .await;
    alice_conflux.handle.send(BackendCommand::RemoveAlias {
        conversation: room.clone(),
        alias: main.clone(),
    });
    expect_details(
        &alice_conflux,
        "the first address removed",
        &room,
        room_settings(|r| r.alt_aliases.is_empty()),
    )
    .await;

    // Listed in the directory, Bob finds it there and joins.
    alice_conflux.handle.send(BackendCommand::SetPublished {
        conversation: room.clone(),
        published: true,
    });
    expect_details(
        &alice_conflux,
        "listed",
        &room,
        room_settings(|r| r.published == Some(true)),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::ListPublicRooms {
        server: None,
        query: name.clone(),
        more: false,
    });
    let found = bob_conflux
        .expect("the room in the directory", |e| match e {
            BackendEvent::PublicRooms {
                rooms, error: None, ..
            } => rooms.iter().find(|r| r.id == room).cloned(),
            BackendEvent::PublicRooms { error: Some(e), .. } => panic!("directory: {e}"),
            _ => None,
        })
        .await;
    assert_eq!(found.name, "Town square");
    assert_eq!(found.alias.as_deref(), Some(second.as_str()));
    bob_conflux
        .handle
        .send(BackendCommand::Join(found.alias.clone().unwrap()));
    assert_eq!(bob_conflux.ready("joined").await, room);

    // Bob is found in the user directory, now that they share a room.
    alice_conflux
        .handle
        .send(BackendCommand::SearchUsers(bob.clone()));
    alice_conflux
        .expect("Bob in the user directory", |e| match e {
            BackendEvent::UserMatches { users, .. } if users.iter().any(|u| u.id == bob_id) => {
                Some(())
            }
            _ => None,
        })
        .await;

    // Roles.
    alice_conflux.handle.send(BackendCommand::SetPowerLevel {
        conversation: room.clone(),
        user: bob_id.clone(),
        level: 50,
    });
    alice_conflux
        .members("Bob a moderator", &room, |m| {
            m.iter()
                .any(|m| m.id == bob_id && m.power == 50 && m.role() == Some("Moderator"))
        })
        .await;
    alice_conflux.handle.send(BackendCommand::SetPowerLevel {
        conversation: room.clone(),
        user: bob_id.clone(),
        level: 0,
    });
    alice_conflux
        .members("Bob a member again", &room, |m| {
            m.iter().any(|m| m.id == bob_id && m.power == 0)
        })
        .await;

    // Removing, banning and unbanning.
    alice_conflux.handle.send(BackendCommand::Kick {
        conversation: room.clone(),
        user: bob_id.clone(),
        reason: Some("Testing".into()),
    });
    alice_conflux
        .members("Bob removed", &room, |m| !m.iter().any(|m| m.id == bob_id))
        .await;
    bob_conflux
        .handle
        .send(BackendCommand::Join(room.0.clone()));
    bob_conflux.ready("joined again").await;
    alice_conflux.handle.send(BackendCommand::Ban {
        conversation: room.clone(),
        user: bob_id.clone(),
        reason: None,
    });
    alice_conflux
        .members("Bob banned", &room, |m| {
            m.iter()
                .any(|m| m.id == bob_id && m.membership == Membership::Banned)
        })
        .await;
    alice_conflux.handle.send(BackendCommand::Unban {
        conversation: room.clone(),
        user: bob_id.clone(),
    });
    alice_conflux
        .members("Bob unbanned", &room, |m| !m.iter().any(|m| m.id == bob_id))
        .await;
    bob_conflux
        .handle
        .send(BackendCommand::Join(room.0.clone()));
    bob_conflux.ready("joined after the ban").await;

    // Who may join and read.
    alice_conflux.handle.send(BackendCommand::SetJoinRule {
        conversation: room.clone(),
        rule: JoinRule::Knock,
    });
    expect_details(
        &alice_conflux,
        "knocking",
        &room,
        room_settings(|r| r.join_rule == JoinRule::Knock),
    )
    .await;
    alice_conflux
        .handle
        .send(BackendCommand::SetHistoryVisibility {
            conversation: room.clone(),
            visibility: HistoryVisibility::Joined,
        });
    expect_details(
        &alice_conflux,
        "history for members since they joined",
        &room,
        room_settings(|r| r.history == HistoryVisibility::Joined),
    )
    .await;
    alice_conflux.handle.send(BackendCommand::SetEncryption {
        conversation: room.clone(),
        enabled: true,
    });
    expect_details(
        &alice_conflux,
        "encrypted",
        &room,
        room_settings(|r| r.encrypted && !r.can_encrypt),
    )
    .await;
    alice_conflux.handle.send(BackendCommand::SetPublished {
        conversation: room.clone(),
        published: false,
    });
    expect_details(
        &alice_conflux,
        "unlisted",
        &room,
        room_settings(|r| r.published == Some(false)),
    )
    .await;

    // Bob, a member without rights, may change none of it.
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(room.clone()));
    expect_details(
        &bob_conflux,
        "a member's settings",
        &room,
        room_settings(|r| {
            !r.can_change_aliases && !r.can_change_join_rule && !r.can_kick(0) && !r.can_pin
        }),
    )
    .await;

    // Reports.
    bob_conflux.handle.send(BackendCommand::Report {
        target: ReportTarget::Room(room.clone()),
        reason: "Testing room reports".into(),
    });
    bob_conflux.done("the room reported").await;
    bob_conflux.handle.send(BackendCommand::Report {
        target: ReportTarget::User(alice_id.clone()),
        reason: "Testing user reports".into(),
    });
    bob_conflux.done("the user reported").await;
    alice_conflux.handle.send(BackendCommand::SendText {
        conversation: room.clone(),
        body: "report me".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let event_id = expect_timeline(&bob_conflux, "Alice's message", &room, |messages| {
        messages
            .iter()
            .find(|m| m.body == "report me")
            .and_then(|m| m.event_id.clone())
    })
    .await;
    bob_conflux.handle.send(BackendCommand::Report {
        target: ReportTarget::Message {
            conversation: room.clone(),
            event_id,
        },
        reason: String::new(),
    });
    bob_conflux.done("the message reported").await;

    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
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

    let alice_conflux = Conflux::sign_in(&hs, &alice);
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    expect_listed(&alice_conflux, "the old room", &old, Some(&|_| true)).await;
    expect_listed(
        &bob_conflux,
        "the invitation",
        &old,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: old.clone(),
        accept: true,
    });
    bob_conflux.ready("joined").await;

    alice_conflux
        .handle
        .send(BackendCommand::OpenConversation(old.clone()));
    expect_details(
        &alice_conflux,
        "an upgradable room",
        &old,
        room_settings(|r| r.version == "9" && r.can_upgrade && r.successor.is_none()),
    )
    .await;
    alice_conflux
        .handle
        .send(BackendCommand::UpgradeRoom(old.clone()));
    let new = alice_conflux.ready("the new room").await;
    assert_ne!(new, old);

    // Bob is told, and follows.
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(old.clone()));
    expect_details(
        &bob_conflux,
        "the successor",
        &old,
        room_settings(|r| r.successor.as_ref().is_some_and(|(id, _)| *id == new)),
    )
    .await;
    bob_conflux
        .handle
        .send(BackendCommand::OpenSuccessor(old.clone()));
    assert_eq!(bob_conflux.ready("in the new room").await, new);
    bob_conflux
        .handle
        .send(BackendCommand::OpenConversation(new.clone()));
    expect_details(
        &bob_conflux,
        "the predecessor",
        &new,
        room_settings(|r| r.predecessor.as_ref() == Some(&old)),
    )
    .await;
    alice_conflux.stop().await;
    bob_conflux.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CONFLUX_TEST_HOMESERVER"]
async fn account_settings_sessions_presence_and_ignoring() {
    use conflux_core::{OwnPresence, Presence};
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
    let conflux = Conflux::sign_in(&hs, &alice);
    conflux
        .expect("signed in", |e| match e {
            BackendEvent::LoggedIn { .. } => Some(()),
            _ => None,
        })
        .await;

    // Sessions: listed, renamed, signed out with the password.
    conflux.handle.send(BackendCommand::ListDevices);
    conflux
        .expect("both sessions", |e| match e {
            BackendEvent::Devices(Ok(devices)) => {
                assert_eq!(devices.len(), 2, "{devices:?}");
                assert!(devices[0].current, "this one comes first");
                assert!(devices.iter().any(|d| d.id == other_device && !d.current));
                Some(())
            }
            BackendEvent::Devices(Err(e)) => panic!("{e}"),
            _ => None,
        })
        .await;
    conflux.handle.send(BackendCommand::RenameDevice {
        device: other_device.clone(),
        name: "Old phone".into(),
    });
    conflux
        .expect("renamed", |e| match e {
            BackendEvent::Devices(Ok(devices)) => devices
                .iter()
                .any(|d| d.id == other_device && d.name.as_deref() == Some("Old phone"))
                .then_some(()),
            _ => None,
        })
        .await;
    let sign_out = |password: Option<&str>| BackendCommand::SignOutDevices {
        devices: vec![other_device.clone()],
        password: password.map(str::to_owned),
    };
    conflux.handle.send(sign_out(None));
    conflux
        .expect("the password asked", |e| match e {
            BackendEvent::SignOutNeeds(ResetAuth::Password { retry: false }) => Some(()),
            _ => None,
        })
        .await;
    conflux.handle.send(sign_out(Some("not the password")));
    conflux
        .expect("the password asked again", |e| match e {
            BackendEvent::SignOutNeeds(ResetAuth::Password { retry: true }) => Some(()),
            _ => None,
        })
        .await;
    conflux.handle.send(sign_out(Some(PASSWORD)));
    conflux
        .expect("signed out", |e| match e {
            BackendEvent::Devices(Ok(devices)) => {
                (devices.len() == 1 && devices[0].current).then_some(())
            }
            _ => None,
        })
        .await;

    // Profile and availability.
    conflux
        .handle
        .send(BackendCommand::SetDisplayName("Alice Tester".into()));
    conflux
        .expect("the new name", |e| match e {
            BackendEvent::OwnName(Some(name)) if name == "Alice Tester" => Some(()),
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::SetPrivateReceipts(true));
    conflux
        .expect("private receipts", |e| match e {
            BackendEvent::PrivateReceipts(true) => Some(()),
            _ => None,
        })
        .await;

    // Bob sets a status; Alice sees it, and how available he is, in their
    // direct chat. Synapse keeps a user's presence only while one of their
    // clients uses classic /sync, which sliding sync is not: Bob's other
    // client, syncing that way, keeps him online, and the most available
    // of a person's devices is what others see.
    let bob_conflux = Conflux::sign_in(&hs, &bob);
    let _bob_other = OtherDevice::sign_in(&hs, &bob).await;
    let away = OwnPresence {
        presence: Presence::Away,
        status: Some("At lunch".into()),
    };
    bob_conflux
        .handle
        .send(BackendCommand::SetPresence(away.clone()));
    bob_conflux
        .expect("away", |e| match e {
            BackendEvent::OwnPresence(p) if *p == away => Some(()),
            _ => None,
        })
        .await;
    conflux
        .handle
        .send(BackendCommand::AddContact(bob_id.clone()));
    let chat = conflux.ready("the direct chat").await;
    // Synapse shows someone's presence to those who share a room with
    // them, which an invitation is not.
    expect_listed(
        &bob_conflux,
        "Alice's invitation",
        &chat,
        Some(&|c| c.invite.is_some()),
    )
    .await;
    bob_conflux.handle.send(BackendCommand::AnswerInvite {
        conversation: chat.clone(),
        accept: true,
    });
    bob_conflux.ready("the chat with Alice").await;
    // Opening the chat asks again.
    conflux
        .handle
        .send(BackendCommand::OpenConversation(chat.clone()));
    expect_listed(
        &conflux,
        "Bob's status",
        &chat,
        Some(&|c| c.presence == Some(Presence::Online) && c.status.as_deref() == Some("At lunch")),
    )
    .await;

    // Ignoring.
    conflux.handle.send(BackendCommand::SetIgnored {
        user: bob_id.clone(),
        ignored: true,
    });
    conflux
        .expect("Bob ignored", |e| match e {
            BackendEvent::IgnoredUsers(users) if *users == [bob_id.clone()] => Some(()),
            _ => None,
        })
        .await;
    conflux.handle.send(BackendCommand::SetIgnored {
        user: bob_id.clone(),
        ignored: false,
    });
    conflux
        .expect("Bob no longer ignored", |e| match e {
            BackendEvent::IgnoredUsers(users) if users.is_empty() => Some(()),
            _ => None,
        })
        .await;
    conflux.stop().await;
    bob_conflux.stop().await;
}
