// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Vireo against a real XMPP server: contact requests, presence after a
//! reconnect, notifications, and OMEMO. OMEMO between Vireo sessions covers sessions,
//! replies, corrections, encrypted files, history after a restart, several
//! devices, carbons, and blind trust before verification; and with another
//! implementation, slixmpp-omemo (python-omemo), through the echo bot in
//! `tests/omemo_echo_bot.py`.
//!
//! These tests need a server where they can register users, so they are
//! ignored by default. They expect ejabberd with `mod_http_api` allowing
//! `register`, `add_rosteritem`, `change_password` and `kick_user` from
//! loopback, as in `tests/ejabberd.yml`:
//!
//! ```text
//! SSL_CERT_FILE=/path/to/test-ca.pem CAELUM_TEST_XMPP=127.0.0.1:5222 \
//!   cargo test -p caelum-xmpp --test xmpp_live -- --ignored
//! ```
//!
//! `CAELUM_TEST_XMPP` is the server's address, given as Vireo's
//! Server field takes it, so `wss://localhost:5443/ws` and
//! `https://localhost:5443/bosh` run the tests over WebSocket and BOSH. The XMPP domain is
//! `CAELUM_TEST_XMPP_DOMAIN` (default `localhost`), and the HTTP API is at
//! `CAELUM_TEST_XMPP_API` (default `https://localhost:5443/api`). The push
//! test connects a stand-in push app server as the component
//! `push.localhost` (secret `vireo-test`) on port 5347. The
//! slixmpp-omemo test also needs `CAELUM_OMEMO_PYTHON`, a Python with
//! `slixmpp-omemo` 2 installed.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use async_channel::Receiver;
use caelum_call::testing::{Phone, call_each_other, calls_are_kept};
use caelum_core::{
    AccountCommand, AccountEvent, AccountHandle, AccountId, BackendCommand, BackendEvent,
    ContactStatus, Conversation, ConversationCommand, ConversationDetails, ConversationId,
    ConversationSecurity, EncryptionCommand, EncryptionEvent, ImagePack, KeyTrust, LoginRequest,
    MediaCommand, MediaEvent, Message, MessageCommand, MessageKind, MessageState, Notification,
    NotifyLevel, PackChange, Presence, Protocol, PushEndpoint, PushKeys, RoomCommand, RoomEvent,
    SettingsForm, SettingsInput, StartMode, Storage, ThreadCommand, TimelineEvent,
    account_channels,
};

const STEP: Duration = Duration::from_secs(60);
const PASSWORD: &str = "vireo-test-password";

struct Server {
    address: String,
    domain: String,
    api: String,
}

fn server() -> Server {
    let _ = env_logger::builder().is_test(true).try_init();
    let address = std::env::var("CAELUM_TEST_XMPP")
        .expect("set CAELUM_TEST_XMPP to the address of a test XMPP server");
    let domain = std::env::var("CAELUM_TEST_XMPP_DOMAIN").unwrap_or_else(|_| "localhost".into());
    let api = std::env::var("CAELUM_TEST_XMPP_API")
        .unwrap_or_else(|_| format!("https://{domain}:5443/api"));
    Server {
        address,
        domain,
        api,
    }
}

impl Server {
    async fn api(&self, command: &str, body: serde_json::Value) -> String {
        let response = reqwest::Client::new()
            .post(format!("{}/{command}", self.api))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{command}: {status} {text}");
        text
    }

    /// Registers a new user and returns their JID.
    async fn register(&self, prefix: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user = format!("{prefix}{nanos:x}");
        self.api(
            "register",
            serde_json::json!({"user": user, "host": self.domain, "password": PASSWORD}),
        )
        .await;
        format!("{user}@{}", self.domain)
    }

    async fn set_password(&self, jid: &str, password: &str) {
        let (user, host) = jid.split_once('@').unwrap();
        self.api(
            "change_password",
            serde_json::json!({"user": user, "host": host, "newpass": password}),
        )
        .await;
    }

    /// Ends every session of `jid` on the server, so none can resume.
    async fn kick(&self, jid: &str) {
        let (user, host) = jid.split_once('@').unwrap();
        self.api("kick_user", serde_json::json!({"user": user, "host": host}))
            .await;
    }

    /// Creates a private room (members-only, showing addresses to
    /// members) owned by `owner`, with `members`, and returns its address.
    async fn private_room(&self, title: &str, owner: &str, members: &[&str]) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let room = format!("room{nanos:x}");
        let service = format!("conference.{}", self.domain);
        let option = |name: &str, value: &str| serde_json::json!({"name": name, "value": value});
        self.api(
            "create_room_with_opts",
            serde_json::json!({
                "room": room, "service": service, "host": self.domain,
                "options": [
                    option("members_only", "true"),
                    option("anonymous", "false"),
                    option("persistent", "true"),
                    option("mam", "true"),
                    option("title", title),
                ],
            }),
        )
        .await;
        let affiliations =
            std::iter::once((owner, "owner")).chain(members.iter().map(|m| (*m, "member")));
        for (jid, affiliation) in affiliations {
            let (user, host) = jid.split_once('@').unwrap();
            self.api(
                "set_room_affiliation",
                serde_json::json!({
                    "room": room, "service": service, "user": user, "host": host,
                    "affiliation": affiliation,
                }),
            )
            .await;
        }
        format!("{room}@{service}")
    }

    /// Sends `users` a direct invitation (XEP-0249) to `room`.
    async fn invite(&self, room: &str, users: &[&str]) {
        let (name, service) = room.split_once('@').unwrap();
        self.api(
            "send_direct_invitation",
            serde_json::json!({
                "room": name, "service": service, "password": "", "reason": "",
                "users": users,
            }),
        )
        .await;
    }

    /// Makes `a` and `b` each other's contacts, with presence both ways.
    async fn befriend(&self, a: &str, b: &str) {
        self.befriend_in(a, b, &[]).await;
    }

    /// Like `befriend`, with each in the other's roster `groups`.
    async fn befriend_in(&self, a: &str, b: &str, groups: &[&str]) {
        for (local, other) in [(a, b), (b, a)] {
            let (lu, lh) = local.split_once('@').unwrap();
            let (ou, oh) = other.split_once('@').unwrap();
            self.api(
                "add_rosteritem",
                serde_json::json!({
                    "localuser": lu, "localhost": lh, "user": ou, "host": oh,
                    "nick": ou, "groups": groups, "subs": "both",
                }),
            )
            .await;
        }
    }
}

/// One Vireo account, driven through its backend's commands and events.
struct Vireo {
    jid: String,
    id: AccountId,
    events: Receiver<(AccountId, BackendEvent)>,
    handle: AccountHandle,
    task: tokio::task::JoinHandle<()>,
    dir: tempfile::TempDir,
    /// The latest security view of each conversation, also from events
    /// that `expect` passed over.
    security: Mutex<HashMap<String, ConversationSecurity>>,
    /// The latest state of each conversation in the list, likewise.
    conversations: Mutex<HashMap<String, Conversation>>,
    /// The latest details of each open conversation, likewise.
    details: Mutex<HashMap<String, ConversationDetails>>,
}

impl Vireo {
    fn sign_in(server: &Server, jid: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let id = AccountId::generate(Protocol::Xmpp);
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Xmpp,
            user: jid.into(),
            server: server.address.clone(),
            password: PASSWORD.into(),
            browser: false,
            code: false,
            qr: false,
            register: false,
            token: None,
        });
        Self::start(jid, id, mode, dir)
    }

    /// Creates the account at sign-in, as the sign-in form's **Create an
    /// account** does.
    fn create(server: &Server, jid: &str) -> Self {
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Xmpp,
            user: jid.into(),
            server: server.address.clone(),
            password: PASSWORD.into(),
            browser: false,
            code: false,
            qr: false,
            register: true,
            token: None,
        });
        let dir = tempfile::tempdir().unwrap();
        Self::start(jid, AccountId::generate(Protocol::Xmpp), mode, dir)
    }

    /// Waits for a member list of `room` that `want` accepts.
    async fn members(
        &self,
        what: &str,
        room: &str,
        want: impl Fn(&[caelum_core::Member]) -> bool,
    ) -> Vec<caelum_core::Member> {
        self.expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Members {
                conversation,
                members,
            }) if conversation.0 == room && want(members) => Some(members.clone()),
            _ => None,
        })
        .await
    }

    /// Waits for an error, which `expect` takes for a failure, and returns
    /// it.
    async fn error(&self, what: &str) -> String {
        tokio::time::timeout(STEP, async {
            loop {
                if let BackendEvent::Error(e) = self.events.recv().await.expect("backend ended").1 {
                    return e;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{}: no error for {what}", self.jid))
    }

    /// Waits for the sign-in to fail, and returns why.
    async fn refused(&self) -> String {
        tokio::time::timeout(STEP, async {
            loop {
                match self.events.recv().await.expect("backend ended").1 {
                    BackendEvent::LoginFailed(reason) => return reason,
                    BackendEvent::LoggedIn { .. } => panic!("{}: signed in", self.jid),
                    _ => {}
                }
            }
        })
        .await
        .expect("a refusal in time")
    }

    fn start(jid: &str, id: AccountId, mode: StartMode, dir: tempfile::TempDir) -> Self {
        // The storage holds XMPP accounts only for Vireo.
        caelum_core::start_app(&caelum_core::VIREO, caelum_xmpp::BACKEND);
        let storage = Storage::new(dir.path(), false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let (handle, ctx) = account_channels(id.clone(), mode, tx, storage);
        let task = tokio::spawn(caelum_xmpp::run(ctx));
        Self {
            jid: jid.into(),
            id,
            events,
            handle,
            task,
            dir,
            security: Mutex::default(),
            conversations: Mutex::default(),
            details: Mutex::default(),
        }
    }

    /// Ends the session, keeping its stored state.
    async fn shutdown(self) -> (String, AccountId, tempfile::TempDir) {
        self.send(BackendCommand::Shutdown);
        tokio::time::timeout(STEP, self.task)
            .await
            .expect("shutdown")
            .unwrap();
        (self.jid, self.id, self.dir)
    }

    /// Stops the session and starts it again from its stored state.
    async fn restart(self) -> Self {
        let (jid, id, dir) = self.shutdown().await;
        let restarted = Self::start(&jid, id, StartMode::Restore, dir);
        restarted.online().await;
        restarted
    }

    fn send(&self, command: impl Into<BackendCommand>) {
        self.handle.send(command);
    }

    /// Waits for the first event `want` accepts and returns its value.
    async fn expect<T>(&self, what: &str, mut want: impl FnMut(&BackendEvent) -> Option<T>) -> T {
        let mut seen = Vec::new();
        let found = tokio::time::timeout(STEP, async {
            loop {
                let (_, event) = self.events.recv().await.expect("backend ended");
                if let BackendEvent::Encryption(EncryptionEvent::Security(s)) = &event {
                    self.security
                        .lock()
                        .unwrap()
                        .insert(s.conversation.0.clone(), s.clone());
                }
                match &event {
                    BackendEvent::Room(RoomEvent::Details(d)) => {
                        self.details
                            .lock()
                            .unwrap()
                            .insert(d.conversation.0.clone(), d.clone());
                    }
                    BackendEvent::Room(RoomEvent::ConversationUpserted(c)) => {
                        self.conversations
                            .lock()
                            .unwrap()
                            .insert(c.id.0.clone(), c.clone());
                    }
                    BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                        let mut conversations = self.conversations.lock().unwrap();
                        conversations.clear();
                        for c in list {
                            conversations.insert(c.id.0.clone(), c.clone());
                        }
                    }
                    _ => {}
                }
                if let BackendEvent::LoginFailed(reason) | BackendEvent::Error(reason) = &event {
                    panic!("{}: {what}: backend reported {reason:?}", self.jid);
                }
                if let Some(value) = want(&event) {
                    return value;
                }
                seen.push(format!("{event:?}").chars().take(400).collect::<String>());
            }
        })
        .await;
        match found {
            Ok(value) => value,
            Err(_) => panic!("{}: timed out waiting for {what}; saw {seen:#?}", self.jid),
        }
    }

    async fn online(&self) {
        self.expect("sign-in", |e| {
            matches!(e, BackendEvent::LoggedIn { .. }).then_some(())
        })
        .await;
    }

    /// Waits for a message in `conversation` that `want` accepts.
    async fn message(
        &self,
        what: &str,
        conversation: &str,
        mut want: impl FnMut(&Message) -> bool,
    ) -> Message {
        self.expect(what, |e| match e {
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation: c,
                messages,
            })
            | BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: c,
                messages,
            }) if c.0 == conversation => messages.iter().find(|m| want(m)).cloned(),
            _ => None,
        })
        .await
    }

    /// Waits for this account's view of its conversation with `peer`.
    async fn security(
        &self,
        what: &str,
        peer: &str,
        mut want: impl FnMut(&ConversationSecurity) -> bool,
    ) -> ConversationSecurity {
        let latest = self.security.lock().unwrap().get(peer).cloned();
        if let Some(latest) = latest.filter(|s| want(s)) {
            return latest;
        }
        self.expect(what, |e| match e {
            BackendEvent::Encryption(EncryptionEvent::Security(s))
                if s.conversation.0 == peer && want(s) =>
            {
                Some(s.clone())
            }
            _ => None,
        })
        .await
    }

    /// Waits for details of `conversation` that `want` accepts.
    async fn details(
        &self,
        what: &str,
        conversation: &str,
        mut want: impl FnMut(&ConversationDetails) -> bool,
    ) -> ConversationDetails {
        let latest = self.details.lock().unwrap().get(conversation).cloned();
        if let Some(latest) = latest.filter(|d| want(d)) {
            return latest;
        }
        self.expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::Details(d))
                if d.conversation.0 == conversation && want(d) =>
            {
                Some(d.clone())
            }
            _ => None,
        })
        .await
    }

    /// Waits until the conversation with `peer` is listed in a state that
    /// `want` accepts.
    async fn contact(
        &self,
        what: &str,
        peer: &str,
        mut want: impl FnMut(&Conversation) -> bool,
    ) -> Conversation {
        let latest = self.conversations.lock().unwrap().get(peer).cloned();
        if let Some(latest) = latest.filter(|c| want(c)) {
            return latest;
        }
        self.expect(what, |e| match e {
            BackendEvent::Room(RoomEvent::ConversationUpserted(c)) if c.id.0 == peer && want(c) => {
                Some(c.clone())
            }
            BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                list.iter().find(|c| c.id.0 == peer && want(c)).cloned()
            }
            _ => None,
        })
        .await
    }

    /// Waits for a notification from `conversation`.
    async fn notification(&self, what: &str, conversation: &str) -> Notification {
        self.expect(what, |e| match e {
            BackendEvent::Notify(n) if n.conversation.0 == conversation => Some(n.clone()),
            _ => None,
        })
        .await
    }

    /// Waits for a message with `body` in `conversation`, failing on any
    /// notification before it: the backend notifies before it lists the
    /// message.
    async fn quietly(&self, what: &str, conversation: &str, body: &str) {
        self.expect(what, |e| match e {
            BackendEvent::Notify(n) => panic!("{}: {what}: notified of {n:?}", self.jid),
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation: c,
                messages,
            }) if c.0 == conversation => messages
                .iter()
                .any(|m| !m.own && m.body == body)
                .then_some(()),
            _ => None,
        })
        .await
    }

    /// Lists the threads of `chat`, and returns the first once it has as many
    /// replies.
    async fn first_thread(&self, chat: &str, replies: u32) -> caelum_core::ThreadEntry {
        self.send(ThreadCommand::ListThreads {
            conversation: conversation(chat),
            more: false,
        });
        self.expect("the first thread", |e| match e {
            BackendEvent::Timeline(TimelineEvent::ThreadList {
                conversation: c,
                entries,
                ..
            }) if c.0 == chat => entries
                .first()
                .filter(|entry| entry.summary.replies >= replies)
                .cloned(),
            _ => None,
        })
        .await
    }

    fn set_notify(&self, conversation: &str, level: NotifyLevel) {
        self.send(ConversationCommand::SetNotify {
            conversation: self::conversation(conversation),
            level,
        });
    }

    fn open(&self, peer: &str) {
        self.send(ConversationCommand::OpenConversation(conversation(peer)));
    }

    fn say(&self, peer: &str, body: &str) {
        self.send(MessageCommand::SendText {
            conversation: conversation(peer),
            body: body.into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
    }

    /// Sends `body` to `peer` and waits until the server has it.
    async fn say_sent(&self, peer: &str, body: &str) -> Message {
        self.say(peer, body);
        let echo = self
            .message("own echo", peer, |m| m.own && m.body == body)
            .await;
        assert!(echo.encrypted, "{body:?} was not shown as encrypted");
        let id = echo.id.clone();
        self.message("sent", peer, |m| {
            assert_ne!(
                (m.id == id).then_some(m.state),
                Some(MessageState::Failed),
                "{body:?} failed"
            );
            m.id == id
                && matches!(
                    m.state,
                    MessageState::Sent | MessageState::Delivered | MessageState::Read
                )
        })
        .await
    }

    /// The device ids of `owner` in a security view.
    fn devices(security: &ConversationSecurity, owner: &str) -> Vec<String> {
        security
            .devices
            .iter()
            .filter(|d| d.owner == owner && d.active)
            .map(|d| d.device.clone())
            .collect()
    }
}

fn conversation(jid: &str) -> ConversationId {
    ConversationId(jid.into())
}

/// A received message that decrypted.
fn readable(m: &Message, body: &str) -> bool {
    !m.own && m.body == body && m.encrypted && m.kind != MessageKind::Undecryptable
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn contact_requests() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let carol_jid = server.register("carol").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;

    // Alice adds Bob: he is listed at once, as asked, and Bob sees her
    // request.
    alice.send(AccountCommand::AddContact(bob_jid.clone()));
    alice
        .contact("Bob, asked", &bob_jid, |c| {
            c.contact == Some(ContactStatus::Requested)
        })
        .await;
    bob.contact("Alice's request", &alice_jid, |c| {
        c.contact_request && c.contact == Some(ContactStatus::NotAdded)
    })
    .await;

    // The server delivers it again until it is answered.
    let bob = bob.restart().await;
    bob.contact("Alice's request after a restart", &alice_jid, |c| {
        c.contact_request
    })
    .await;

    // Bob accepts, which adds Alice back; Alice accepts that by herself.
    bob.send(AccountCommand::AnswerContactRequest {
        conversation: conversation(&alice_jid),
        accept: true,
    });
    let added = |c: &Conversation| {
        !c.contact_request
            && c.contact == Some(ContactStatus::Added)
            && c.presence == Some(Presence::Online)
    };
    alice.contact("Bob, added", &bob_jid, added).await;
    bob.contact("Alice, added", &alice_jid, added).await;
    assert!(
        !alice.conversations.lock().unwrap()[&bob_jid].contact_request,
        "Alice was asked about Bob"
    );

    // Carol asks Alice, who declines.
    let carol = Vireo::sign_in(&server, &carol_jid);
    carol.online().await;
    carol.send(AccountCommand::AddContact(alice_jid.clone()));
    carol
        .contact("Alice, asked", &alice_jid, |c| {
            c.contact == Some(ContactStatus::Requested)
        })
        .await;
    alice
        .contact("Carol's request", &carol_jid, |c| c.contact_request)
        .await;
    alice.send(AccountCommand::AnswerContactRequest {
        conversation: conversation(&carol_jid),
        accept: false,
    });
    alice
        .contact("Carol, declined", &carol_jid, |c| {
            !c.contact_request && c.contact == Some(ContactStatus::NotAdded)
        })
        .await;
    carol
        .contact("declined by Alice", &alice_jid, |c| {
            c.contact == Some(ContactStatus::NotAdded) && c.presence.is_none()
        })
        .await;

    for session in [alice, bob, carol] {
        session.shutdown().await;
    }
}

/// After a reconnect that cannot resume the stream, contacts who left in
/// the meantime show as offline.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn presence_after_a_reconnect() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice
        .contact("Bob online", &bob_jid, |c| {
            c.presence == Some(Presence::Online)
        })
        .await;

    // Cut Alice off, and keep her off while Bob leaves.
    server.set_password(&alice_jid, "locked-out").await;
    server.kick(&alice_jid).await;
    let lost = alice.expect("the connection lost", |e| {
        matches!(e, BackendEvent::Disconnected(_)).then_some(())
    });
    // At once, also when it was about to send something.
    tokio::time::timeout(Duration::from_secs(5), lost)
        .await
        .expect("the user is told late");
    bob.shutdown().await;

    server.set_password(&alice_jid, PASSWORD).await;
    alice
        .contact("Bob offline", &bob_jid, |c| {
            c.presence == Some(Presence::Offline)
        })
        .await;
    alice.shutdown().await;
}

/// The next run signs in with the token the server gave, not the password
/// (XEP-0484), and gets what was missed from the archive, as the server
/// keeps no offline messages for a session bound with Bind 2 (XEP-0386).
/// What another device read meanwhile is not unread.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn the_next_run_signs_in_with_a_token_and_catches_up() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    bob.open(&alice_jid);
    // Bob encrypts for the devices he knows of. Two that are new at the same
    // moment take each other off the account's list, until they notice.
    let knows = async |count: usize| {
        bob.security("Alice's devices", &alice_jid, |s| {
            Vireo::devices(s, &alice_jid).len() == count
        })
        .await;
    };
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    knows(1).await;
    let tablet = Vireo::sign_in(&server, &alice_jid);
    tablet.online().await;
    knows(2).await;
    for session in [&alice, &tablet] {
        session
            .contact("Bob online", &bob_jid, |c| {
                c.presence == Some(Presence::Online)
            })
            .await;
    }
    bob.say(&alice_jid, "the kettle is on");
    for session in [&alice, &tablet] {
        session
            .message("Bob's message", &bob_jid, |m| m.body == "the kettle is on")
            .await;
    }
    alice
        .contact("one unread", &bob_jid, |c| c.unread == 1)
        .await;

    let (jid, id, dir) = alice.shutdown().await;
    // ejabberd offers tokens over TCP only.
    if !server.address.starts_with("wss://") && !server.address.starts_with("https://") {
        let storage = Storage::new(dir.path(), false).unwrap();
        assert!(storage.secret(&id, "xmpp-token").is_some());
        storage
            .set_secret(&id, "xmpp-password", "not the password")
            .unwrap();
    }

    bob.say(&alice_jid, "tea is ready");
    tablet
        .message("the tea", &bob_jid, |m| m.body == "tea is ready")
        .await;
    tablet.open(&bob_jid);
    tablet.send(ConversationCommand::MarkRead(conversation(&bob_jid)));
    bob.expect("the read receipt", |e| {
        let read = |state: &MessageState| *state == MessageState::Read;
        matches!(e, BackendEvent::Timeline(TimelineEvent::Receipt { state, .. }) if read(state))
            .then_some(())
    })
    .await;
    tablet.send(ConversationCommand::CloseConversation(conversation(
        &bob_jid,
    )));
    for text in ["it is getting cold", "I drank it"] {
        bob.say(&alice_jid, text);
        tablet.message(text, &bob_jid, |m| m.body == text).await;
    }

    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.online().await;
    for text in ["tea is ready", "it is getting cold", "I drank it"] {
        alice.message(text, &bob_jid, |m| m.body == text).await;
    }
    alice
        .contact("two unread", &bob_jid, |c| {
            c.unread == 2 && c.last_message.as_deref() == Some("I drank it")
        })
        .await;
    for session in [alice, tablet, bob] {
        session.shutdown().await;
    }
}

/// A way to the server that can drop its connections, as when the device
/// changes networks. New ones go through at once.
struct Link {
    address: String,
    drops: tokio::sync::watch::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl Link {
    async fn to(server: &Server) -> Self {
        Self::at("127.0.0.1:0", server).await
    }

    async fn at(address: &str, server: &Server) -> Self {
        let target = server.address.clone();
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (drops, dropped) = tokio::sync::watch::channel(());
        let task = tokio::spawn(async move {
            while let Ok((mut near, _)) = listener.accept().await {
                let (target, mut dropped) = (target.clone(), dropped.clone());
                dropped.mark_unchanged();
                tokio::spawn(async move {
                    let mut far = tokio::net::TcpStream::connect(&target).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut near, &mut far) => {}
                        _ = dropped.changed() => {}
                    }
                });
            }
        });
        Self {
            address,
            drops,
            task,
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Chats and their messages show before there is a connection, and what came
/// meanwhile once there is one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn chats_show_without_a_connection() {
    let direct = server();
    if direct.address.contains("://") {
        // The link carries plain TCP only.
        return;
    }
    let alice_jid = direct.register("alice").await;
    let bob_jid = direct.register("bob").await;
    direct.befriend(&alice_jid, &bob_jid).await;
    let bob = Vireo::sign_in(&direct, &bob_jid);
    bob.online().await;
    let link = Link::to(&direct).await;
    let mut linked = server();
    linked.address = link.address.clone();
    let alice = Vireo::sign_in(&linked, &alice_jid);
    alice.online().await;
    for (who, peer) in [(&alice, &bob_jid), (&bob, &alice_jid)] {
        who.open(peer);
        who.security("keys", peer, |s| {
            s.enabled && !Vireo::devices(s, peer).is_empty()
        })
        .await;
    }
    bob.say_sent(&alice_jid, "tea is ready").await;
    alice
        .message("Bob's message", &bob_jid, |m| readable(m, "tea is ready"))
        .await;
    alice.say_sent(&bob_jid, "coming").await;

    let (jid, id, dir) = alice.shutdown().await;
    let address = link.address.clone();
    drop(link);
    bob.say_sent(&alice_jid, "it is getting cold").await;
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice
        .contact("the chat in the list", &bob_jid, |c| {
            c.last_message.as_deref() == Some("coming")
        })
        .await;
    alice.open(&bob_jid);
    alice.send(ConversationCommand::MarkRead(conversation(&bob_jid)));
    let mut waiting = vec!["tea is ready", "coming"];
    alice
        .expect("the messages kept", |e| {
            assert!(!matches!(e, BackendEvent::LoggedIn { .. }), "a connection");
            if let BackendEvent::Timeline(TimelineEvent::MessagesUpserted { messages, .. }) = e {
                waiting.retain(|body| !messages.iter().any(|m| m.body == *body && m.encrypted));
            }
            waiting.is_empty().then_some(())
        })
        .await;

    let _link = Link::at(&address, &direct).await;
    alice.online().await;
    alice
        .message("what came meanwhile", &bob_jid, |m| {
            readable(m, "it is getting cold")
        })
        .await;
}

/// What was said in a room while the user was away fills in up to the
/// messages kept from before, however many pages that takes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn a_room_catches_up_with_the_messages_kept() {
    const MISSED: usize = 70;
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let room = server.private_room("Gap", &alice_jid, &[&bob_jid]).await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    for (who, other) in [(&alice, &bob_jid), (&bob, &alice_jid)] {
        who.send(RoomCommand::Join(room.clone()));
        who.expect("the room joined", ready(&room)).await;
        who.open(&room);
        who.security("encryption", &room, |s| {
            s.enabled && !Vireo::devices(s, other).is_empty()
        })
        .await;
    }
    bob.say(&room, "before");
    alice
        .message("the first message", &room, |m| readable(m, "before"))
        .await;
    let (jid, id, dir) = alice.shutdown().await;
    for i in 0..MISSED {
        let body = format!("missed {i}");
        bob.say(&room, &body);
        bob.message("the reflection", &room, |m| {
            m.body == body && m.state == MessageState::Sent
        })
        .await;
    }

    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.online().await;
    alice.open(&room);
    let mut shown = std::collections::BTreeSet::new();
    alice
        .expect("everything, without asking for more", |e| {
            if let BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation,
                messages,
            }) = e
                && conversation.0 == room
            {
                shown.extend(messages.iter().map(|m| m.body.clone()));
            }
            (shown.len() == MISSED + 1).then_some(())
        })
        .await;
    assert!(
        shown.contains("before") && shown.contains("missed 0"),
        "{shown:?}"
    );
}

/// A connection that drops for a moment resumes its stream. What another
/// device of the user sends while it does is there then, of which ejabberd
/// loses the copy, and what the server does replay does not count twice.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn a_dropout_misses_nothing_from_other_devices() {
    let mut server = server();
    if server.address.contains("://") {
        // The link carries plain TCP only.
        return;
    }
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let tablet = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    let link = Link::to(&server).await;
    server.address = link.address.clone();
    let phone = Vireo::sign_in(&server, &alice_jid);
    for session in [&phone, &tablet, &bob] {
        session.online().await;
    }
    for session in [&phone, &tablet] {
        session
            .contact("Bob online", &bob_jid, |c| {
                c.presence == Some(Presence::Online)
            })
            .await;
    }
    // The others need not learn the phone's keys first.
    for (session, peer) in [(&bob, &alice_jid), (&tablet, &bob_jid)] {
        session.open(peer);
        session
            .security("encryption", peer, |s| s.available && s.enabled)
            .await;
        session.send(EncryptionCommand::SetEncryption {
            conversation: conversation(peer),
            enabled: false,
        });
        session
            .security("encryption off", peer, |s| !s.enabled)
            .await;
    }
    bob.say(&alice_jid, "Are you there?");
    for session in [&phone, &tablet] {
        session
            .message("the question", &bob_jid, |m| m.body == "Are you there?")
            .await;
    }

    for round in 1..=6 {
        link.drops.send_replace(());
        // Resuming takes ejabberd about a second.
        tokio::time::sleep(Duration::from_millis(150 * round)).await;
        let (question, answer) = (format!("Now? {round}"), format!("In {round}"));
        bob.say(&alice_jid, &question);
        tablet.say(&bob_jid, &answer);
        let (mut asked, mut answered) = (false, false);
        phone
            .expect("both messages", |e| {
                if let BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                    messages, ..
                }) = e
                {
                    asked |= messages.iter().any(|m| m.body == question && !m.own);
                    answered |= messages.iter().any(|m| m.body == answer && m.own);
                }
                (asked && answered).then_some(())
            })
            .await;
    }
    bob.say(&alice_jid, "Good");
    phone
        .contact("each of Bob's messages unread once", &bob_jid, |c| {
            assert!(c.unread <= 8, "{} unread", c.unread);
            c.unread == 8 && c.last_message.as_deref() == Some("Good")
        })
        .await;
    for session in [phone, tablet, bob] {
        session.shutdown().await;
    }
}

/// Two sessions of one account on one device bind the same resource, as
/// two copies of Vireo on the same data would. The one pushed off says so
/// and stays off, instead of pushing the other off in turn every second.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn a_session_replaced_on_its_resource_stays_off() {
    let server = server();
    let jid = server.register("twice").await;
    let first = Vireo::sign_in(&server, &jid);
    first.online().await;
    let mode = StartMode::Login(LoginRequest {
        protocol: Protocol::Xmpp,
        user: jid.clone(),
        server: server.address.clone(),
        password: PASSWORD.into(),
        browser: false,
        code: false,
        qr: false,
        register: false,
        token: None,
    });
    let second = Vireo::start(&jid, first.id.clone(), mode, tempfile::tempdir().unwrap());
    second.online().await;
    let reason = first
        .expect("being replaced", |e| match e {
            BackendEvent::Disconnected(reason) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(reason.contains("another connection"), "{reason}");

    // Neither connects again nor is pushed off.
    tokio::time::sleep(Duration::from_secs(5)).await;
    for (name, vireo) in [("first", &first), ("second", &second)] {
        while let Ok((_, event)) = vireo.events.try_recv() {
            assert!(
                !matches!(
                    event,
                    BackendEvent::Disconnected(_) | BackendEvent::LoggedIn { .. }
                ),
                "{name}: {event:?}"
            );
        }
    }
    first.shutdown().await;
    second.shutdown().await;
}

/// A message and a file someone sent go on to another contact as the
/// user's own: the file downloaded, decrypted and uploaded again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn forwarding_messages() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let carol_jid = server.register("carol").await;
    server.befriend(&alice_jid, &bob_jid).await;
    server.befriend(&alice_jid, &carol_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    let carol = Vireo::sign_in(&server, &carol_jid);
    for session in [&alice, &bob, &carol] {
        session.online().await;
    }
    alice.open(&bob_jid);

    bob.say(&alice_jid, "the beans are up");
    let text = alice
        .message("Bob's message", &bob_jid, |m| {
            !m.own && m.body == "the beans are up"
        })
        .await;
    let here = caelum_core::Location::new(52.5163, 13.3777).unwrap();
    bob.send(MessageCommand::SendLocation {
        conversation: conversation(&alice_jid),
        location: here.clone(),
        own: true,
        thread: None,
    });
    let place = alice
        .message("Bob's place", &bob_jid, |m| !m.own && m.place().is_some())
        .await;
    assert_eq!(
        (place.place(), place.preview()),
        (Some(here), "Location".into())
    );
    let file = bob.dir.path().join("plan.txt");
    let contents = b"row 1: beans\n".repeat(50);
    std::fs::write(&file, &contents).unwrap();
    bob.send(MessageCommand::SendFile {
        conversation: conversation(&alice_jid),
        path: file,
        caption: String::new(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let shared = alice
        .message("Bob's file", &bob_jid, |m| {
            !m.own
                && m.attachment
                    .as_ref()
                    .is_some_and(|a| a.name.ends_with(".txt"))
        })
        .await;
    assert!(shared.body.is_empty(), "{shared:?}");

    for message in [&text, &shared] {
        alice.send(MessageCommand::Forward {
            conversation: conversation(&bob_jid),
            message_id: message.id.clone(),
            to: conversation(&carol_jid),
        });
    }
    carol
        .message("the forwarded text", &alice_jid, |m| {
            !m.own && m.body == "the beans are up"
        })
        .await;
    let copy = carol
        .message("the forwarded file", &alice_jid, |m| {
            !m.own
                && m.attachment
                    .as_ref()
                    .is_some_and(|a| a.name.ends_with(".txt"))
        })
        .await;
    carol.send(MediaCommand::FetchMedia {
        conversation: conversation(&alice_jid),
        message_id: copy.id.clone(),
        thumbnail: false,
    });
    let bytes = carol
        .expect("the forwarded file's contents", |e| match e {
            BackendEvent::Media(MediaEvent::Media {
                message_id, result, ..
            }) if *message_id == copy.id => Some(result.clone()),
            _ => None,
        })
        .await
        .expect("download");
    assert_eq!(*bytes, contents);

    for session in [alice, bob, carol] {
        session.shutdown().await;
    }
}

/// The attachments and texts of a conversation, by message, until one says
/// `last`.
async fn shown_until(who: &Vireo, peer: &str, last: &str) -> BTreeMap<String, Message> {
    let mut shown = BTreeMap::new();
    who.expect(last, |e| {
        if let BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
            conversation,
            messages,
        }) = e
            && conversation.0 == peer
        {
            for m in messages {
                shown.insert(m.id.clone(), m.clone());
            }
        }
        shown.values().any(|m| m.body == last).then_some(())
    })
    .await;
    shown.retain(|_, m| m.body != last);
    shown
}

/// People share a name with their contacts, are found in the server's
/// directory, and are listed in groups.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn names_groups_and_finding_people() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let (user, host) = bob_jid.split_once('@').unwrap();
    // A family name of its own, as earlier runs left people there.
    let family = user.trim_start_matches("bob").to_owned();
    server
        .api(
            "set_vcard",
            serde_json::json!({
                "user": user, "host": host, "name": "FN",
                "content": format!("{family} Robert"),
            }),
        )
        .await;
    let mut alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;

    // The directory is found while signing in.
    let found = async |query: &str| {
        for _ in 0..20 {
            alice.send(AccountCommand::SearchUsers(query.to_owned()));
            let users = alice
                .expect("an answer", |e| match e {
                    BackendEvent::Account(AccountEvent::UserMatches {
                        query: q, users, ..
                    }) if q == query => Some(users.clone()),
                    _ => None,
                })
                .await;
            if !users.is_empty() {
                return users;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("nobody found for {query}");
    };
    for query in [&format!("{family} robert"), user] {
        let users = found(query).await;
        assert_eq!(users.len(), 1, "{users:?}");
        assert_eq!(users[0].id, bob_jid);
        assert_eq!(users[0].name, format!("{family} Robert"));
    }

    // A request comes with the name, next to the address of someone the
    // user does not know.
    alice.send(AccountCommand::SetDisplayName("Alice L.".into()));
    alice
        .expect("the name", |e| match e {
            BackendEvent::Account(AccountEvent::OwnName(Some(name))) => {
                (name == "Alice L.").then_some(())
            }
            _ => None,
        })
        .await;
    alice.send(AccountCommand::AddContact(bob_jid.clone()));
    let request = bob
        .contact("the request", &alice_jid, |c| c.contact_request)
        .await;
    assert_eq!(request.name, format!("Alice L. ({alice_jid})"));
    bob.send(AccountCommand::AnswerContactRequest {
        conversation: conversation(&alice_jid),
        accept: true,
    });
    bob.contact("the contact", &alice_jid, |c| c.name == "Alice L.")
        .await;
    bob.send(AccountCommand::SetDisplayName("Bob".into()));
    alice
        .contact("Bob's name", &bob_jid, |c| c.name == "Bob")
        .await;

    // Two changes at once both last, and the name stays theirs.
    for group in ["Friends", "Chess"] {
        alice.send(ConversationCommand::SetTag {
            conversation: conversation(&bob_jid),
            tag: caelum_core::ConversationTag::User(group.into()),
            on: true,
        });
    }
    let grouped = |c: &Conversation| {
        let mut tags = c.tags.clone();
        tags.sort();
        tags == ["Chess", "Friends"] && c.name == "Bob"
    };
    alice.contact("the groups", &bob_jid, grouped).await;
    alice = alice.restart().await;
    alice.contact("them again", &bob_jid, grouped).await;
    alice.send(ConversationCommand::SetTag {
        conversation: conversation(&bob_jid),
        tag: caelum_core::ConversationTag::User("Chess".into()),
        on: false,
    });
    alice
        .contact("one group", &bob_jid, |c| c.tags == ["Friends"])
        .await;
    // Taken back, the name is gone for contacts.
    bob.send(AccountCommand::SetDisplayName(String::new()));
    alice
        .contact("the address", &bob_jid, |c| c.name == bob_jid)
        .await;
    // The user's own name for someone goes first.
    bob.send(AccountCommand::SetDisplayName("Bob".into()));
    alice.send(RoomCommand::Rename {
        conversation: conversation(&bob_jid),
        name: "Bobby".into(),
    });
    alice
        .contact("the user's name for Bob", &bob_jid, |c| {
            c.name == "Bobby" && c.tags == ["Friends"]
        })
        .await;
    for session in [alice, bob] {
        session.shutdown().await;
    }
}

/// A picture larger than a thumbnail: a gradient, as BMP.
fn large_picture() -> Vec<u8> {
    let (width, height) = (800u32, 600u32);
    let size = width * height * 3;
    let mut bmp = b"BM".to_vec();
    for value in [54 + size, 0, 54, 40, width, height, 1 | 24 << 16, 0, size] {
        bmp.extend(value.to_le_bytes());
    }
    bmp.extend([0; 16]);
    for y in 0..height {
        for x in 0..width {
            bmp.extend([(x / 4) as u8, (y / 3) as u8, 90]);
        }
    }
    bmp
}

/// A picture's message holds a small copy, which shows without asking the
/// server the file is at, as for someone outside the contacts.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn pictures_come_with_a_small_copy() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice.open(&bob_jid);
    bob.open(&alice_jid);
    let path = alice.dir.path().join("view.bmp");
    std::fs::write(&path, large_picture()).unwrap();

    for encrypted in [false, true] {
        alice.send(EncryptionCommand::SetEncryption {
            conversation: conversation(&bob_jid),
            enabled: encrypted,
        });
        alice.send(MessageCommand::SendFile {
            conversation: conversation(&bob_jid),
            path: path.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
        // Legacy OMEMO carries nothing beside the link. Bob may have
        // published OMEMO 2 only after Alice first asked for his devices.
        let shared = bob
            .message("the picture", &alice_jid, |m| {
                m.attachment.is_some() && m.encrypted == encrypted
            })
            .await;
        let attachment = shared.attachment.as_ref().unwrap();
        assert!(attachment.has_thumbnail, "encrypted: {encrypted}");
        assert_eq!(attachment.dimensions, Some((800, 600)));
        let load = |thumbnail| {
            bob.send(MediaCommand::FetchMedia {
                conversation: conversation(&alice_jid),
                message_id: shared.id.clone(),
                thumbnail,
            });
        };
        let loaded = |e: &BackendEvent| match e {
            BackendEvent::Media(MediaEvent::Media {
                message_id,
                whole,
                result,
                ..
            }) if *message_id == shared.id => Some((*whole, result.clone())),
            _ => None,
        };
        load(true);
        let (whole, small) = bob.expect("the small copy", loaded).await;
        assert!(!whole);
        let small = small.expect("a picture");
        assert!(small.len() <= 16 * 1024 && small.starts_with(b"\xff\xd8"));
        load(false);
        let (whole, picture) = bob.expect("the picture itself", loaded).await;
        assert!(whole);
        assert_eq!(*picture.expect("download"), large_picture());
    }
    for session in [alice, bob] {
        session.shutdown().await;
    }
}

/// A file with a caption is one message here, encrypted or not, though the
/// link for other clients follows in one of its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn captioned_files_are_one_message() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let mut bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice.open(&bob_jid);
    bob.open(&alice_jid);
    bob.say(&alice_jid, "What is the plan?");
    let question = alice
        .message("Bob's question", &bob_jid, |m| !m.own && !m.body.is_empty())
        .await;
    let path = alice.dir.path().join("plan.txt");
    let contents = b"row 1: beans\n".repeat(50);
    std::fs::write(&path, &contents).unwrap();

    for encrypted in [true, false] {
        alice.send(EncryptionCommand::SetEncryption {
            conversation: conversation(&bob_jid),
            enabled: encrypted,
        });
        alice.send(MessageCommand::SendFile {
            conversation: conversation(&bob_jid),
            path: path.clone(),
            caption: "Beans first".into(),
            reply_to: Some(question.id.clone()),
            mentions: Vec::new(),
            thread: None,
        });
        let sent = alice
            .message("the file sent", &bob_jid, |m| {
                m.own && m.attachment.is_some() && m.state == MessageState::Sent
            })
            .await;
        assert_eq!(sent.body, "Beans first");
        // Uploads take their time, so the text comes after.
        let done = format!("done {encrypted}");
        alice.say(&bob_jid, &done);

        let shown = shown_until(&bob, &alice_jid, &done).await;
        let files: Vec<&Message> = shown.values().filter(|m| !m.own).collect();
        let [file] = files[..] else {
            panic!("{files:?}");
        };
        assert_eq!(file.body, "Beans first");
        assert_eq!(file.encrypted, encrypted);
        assert_eq!(file.attachment.as_ref().unwrap().name, "plan.txt");
        assert_eq!(file.reply_to.as_ref().unwrap().body, "What is the plan?");
        let id = file.id.clone();
        bob.send(MediaCommand::FetchMedia {
            conversation: conversation(&alice_jid),
            message_id: id.clone(),
            thumbnail: false,
        });
        let bytes = bob
            .expect("the file's contents", |e| match e {
                BackendEvent::Media(MediaEvent::Media {
                    message_id, result, ..
                }) if *message_id == id => Some(result.clone()),
                _ => None,
            })
            .await
            .expect("download");
        assert_eq!(*bytes, contents);

        // It is one message in the archive too, and the same as the one kept.
        bob = bob.restart().await;
        bob.open(&alice_jid);
        let mut shown = BTreeMap::new();
        bob.expect("the whole archive", |e| match e {
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted { messages, .. }) => {
                shown.extend(messages.iter().map(|m| (m.id.clone(), m.clone())));
                None
            }
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(_)) => Some(()),
            _ => None,
        })
        .await;
        assert!(shown.values().any(|m| m.body == done));
        let files = shown.values().filter(|m| m.attachment.is_some());
        assert_eq!(files.count(), 1, "{shown:?}");

        // Deleted, the link for other clients goes with it.
        alice.send(MessageCommand::DeleteMessage {
            conversation: conversation(&bob_jid),
            message_id: sent.id.clone(),
        });
        bob.message("the file deleted", &alice_jid, |m| {
            m.kind == MessageKind::Redacted && m.attachment.is_none()
        })
        .await;
    }
    for session in [alice, bob] {
        session.shutdown().await;
    }
}

/// The next list of `who`'s sticker packs that is as wanted.
async fn sticker_packs(
    who: &Vireo,
    what: &str,
    want: impl Fn(&[ImagePack]) -> bool,
) -> Vec<ImagePack> {
    who.expect(what, |e| match e {
        BackendEvent::Media(MediaEvent::ImagePacks { packs, .. }) if want(packs) => {
            Some(packs.clone())
        }
        _ => None,
    })
    .await
}

/// Pictures become a pack, whose stickers go out encrypted or not, and
/// whom they reach can add the pack and use it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn sticker_packs_are_made_sent_and_passed_on() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice.open(&bob_jid);
    bob.open(&alice_jid);

    // By the time this is there, the server's services are known.
    bob.say(&alice_jid, "Any stickers?");
    alice
        .message("Bob's question", &bob_jid, |m| !m.own && !m.body.is_empty())
        .await;

    alice.send(MediaCommand::ListImagePacks(conversation(&bob_jid)));
    sticker_packs(&alice, "no packs yet", |p| p.is_empty()).await;
    let pictures = tempfile::tempdir().unwrap();
    let picture = |name: &str, extra: &[u8]| {
        let path = pictures.path().join(name);
        std::fs::write(&path, [&pixel_png(), extra].concat()).unwrap();
        path
    };
    let change = |pack: &str, change| MediaCommand::ChangePack {
        conversation: conversation(&bob_jid),
        pack: pack.to_owned(),
        change,
    };
    alice.send(MediaCommand::CreatePack {
        conversation: conversation(&bob_jid),
        name: "Drawn".into(),
        pictures: vec![picture("cat_wave.png", b""), picture("tea.png", b"2")],
    });
    let first = sticker_packs(&alice, "two stickers", |p| {
        p.iter().any(|p| p.images.len() == 2)
    })
    .await;
    // Three changes at once: each starts from what the last one left,
    // though all name the pack as it was.
    let first = first[0].id.clone();
    for change_to in [
        PackChange::AddPictures(vec![picture("rain.png", b"3"), picture("x.png", b"4")]),
        PackChange::Rename("Mine".into()),
        PackChange::RemovePicture("x".into()),
    ] {
        alice.send(change(&first, change_to));
    }
    let packs = sticker_packs(&alice, "the changed pack alone", |p| {
        p.len() == 1 && p[0].images.len() == 3 && p[0].name == "Mine"
    })
    .await;
    let pack = packs[0].clone();
    assert_ne!(pack.id, first);
    assert!(pack.images.iter().all(|i| i.sticker && !i.emoticon));

    for (encrypted, shortcode) in [(true, "cat wave"), (false, "rain")] {
        alice.send(EncryptionCommand::SetEncryption {
            conversation: conversation(&bob_jid),
            enabled: encrypted,
        });
        alice.send(MessageCommand::SendSticker {
            conversation: conversation(&bob_jid),
            pack: pack.id.clone(),
            shortcode: shortcode.into(),
            thread: None,
        });
        let got = bob
            .message("the sticker", &alice_jid, |m| {
                m.attachment.as_ref().is_some_and(|a| a.name == shortcode)
            })
            .await;
        let attachment = got.attachment.as_ref().unwrap();
        assert!(attachment.sticker);
        assert_eq!(attachment.sticker_pack.as_ref(), Some(&pack.id));
        assert_eq!(attachment.dimensions, Some((1, 1)));
        assert_eq!((got.body.as_str(), got.encrypted), ("", encrypted));
        bob.send(MediaCommand::FetchMedia {
            conversation: conversation(&alice_jid),
            message_id: got.id.clone(),
            thumbnail: false,
        });
        let bytes = bob
            .expect("the picture", |e| match e {
                BackendEvent::Media(MediaEvent::Media {
                    message_id, result, ..
                }) if *message_id == got.id => Some(result.clone()),
                _ => None,
            })
            .await
            .expect("download");
        assert!(bytes.starts_with(&pixel_png()));
        if encrypted {
            bob.send(MediaCommand::AddStickerPack {
                conversation: conversation(&alice_jid),
                message_id: got.id,
            });
        }
    }
    let added = sticker_packs(&bob, "Alice's pack", |p| !p.is_empty()).await;
    assert_eq!(added, packs);
    let key = &pack.images[1].key;
    bob.send(MediaCommand::FetchImage(key.clone()));
    let bytes = bob
        .expect("a picture of the pack", |e| match e {
            BackendEvent::Media(MediaEvent::Avatar { key: k, result }) if k == key => {
                Some(result.clone())
            }
            _ => None,
        })
        .await
        .expect("download");
    assert!(bytes.starts_with(&pixel_png()));
    bob.send(MessageCommand::SendSticker {
        conversation: conversation(&alice_jid),
        pack: pack.id.clone(),
        shortcode: "tea".into(),
        thread: None,
    });
    alice
        .message("Bob's sticker", &bob_jid, |m| {
            !m.own && m.attachment.as_ref().is_some_and(|a| a.sticker)
        })
        .await;

    // The server has the one pack, until it is removed.
    let alice = alice.restart().await;
    alice.open(&bob_jid);
    alice.send(MediaCommand::ListImagePacks(conversation(&bob_jid)));
    let kept = sticker_packs(&alice, "the pack kept", |_| true).await;
    assert_eq!(kept, packs);
    // A second pack goes before the first, also after a restart.
    alice.send(MediaCommand::CreatePack {
        conversation: conversation(&bob_jid),
        name: "Later".into(),
        pictures: vec![picture("sun.png", b"5")],
    });
    let two = sticker_packs(&alice, "two packs", |p| p.len() == 2).await;
    assert_eq!(two[1].name, "Later");
    alice.send(change(&two[1].id, PackChange::MoveUp));
    sticker_packs(&alice, "the other order", |p| p[0].name == "Later").await;
    let alice = alice.restart().await;
    alice.open(&bob_jid);
    alice.send(MediaCommand::ListImagePacks(conversation(&bob_jid)));
    sticker_packs(&alice, "the order kept", |p| {
        assert_eq!((p.len(), p[0].name.as_str()), (2, "Later"));
        true
    })
    .await;
    // The pack goes with its last sticker.
    alice.send(change(
        &two[1].id,
        PackChange::RenamePicture {
            shortcode: "sun".into(),
            to: "dawn".into(),
        },
    ));
    alice.send(change(&two[1].id, PackChange::RemovePicture("dawn".into())));
    sticker_packs(&alice, "the first pack", |p| {
        p.len() == 1 && p[0].name == "Mine"
    })
    .await;
    alice.send(change(&pack.id, PackChange::Remove));
    sticker_packs(&alice, "the pack removed", |p| p.is_empty()).await;
    alice.send(MediaCommand::ListImagePacks(conversation(&bob_jid)));
    for _ in 0..2 {
        sticker_packs(&alice, "no packs", |p| {
            assert!(p.is_empty());
            true
        })
        .await;
    }
    for session in [alice, bob] {
        session.shutdown().await;
    }
}

/// In the background the server holds back typing and presence (XEP-0352)
/// but not messages, and hands over what it held once the app is back (or a
/// message comes, which it keeps in order).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn the_server_holds_back_chatter_in_the_background() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice
        .contact("Bob online", &bob_jid, |c| {
            c.presence == Some(Presence::Online)
        })
        .await;

    alice.send(BackendCommand::SetInForeground(false));
    // Wait until the server has it: a ping through the same stream.
    alice.send(AccountCommand::SetPresence(caelum_core::OwnPresence {
        presence: Presence::Online,
        status: None,
    }));
    bob.contact("Alice still online", &alice_jid, |c| {
        c.presence == Some(Presence::Online)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Bob's typing waits for Alice to come back.
    bob.send(ConversationCommand::SetTyping {
        conversation: conversation(&alice_jid),
        typing: true,
    });
    let quiet = tokio::time::timeout(
        Duration::from_secs(2),
        alice.expect("held back", |e| match e {
            BackendEvent::Timeline(TimelineEvent::Typing { users, .. }) if !users.is_empty() => {
                Some(())
            }
            _ => None,
        }),
    )
    .await;
    assert!(quiet.is_err(), "Bob's typing came while Alice was away");
    alice.send(BackendCommand::SetInForeground(true));
    alice
        .expect("Bob's typing, once back", |e| match e {
            BackendEvent::Timeline(TimelineEvent::Typing { users, .. }) if !users.is_empty() => {
                Some(())
            }
            _ => None,
        })
        .await;

    // Messages come at once in the background too.
    alice.send(BackendCommand::SetInForeground(false));
    tokio::time::sleep(Duration::from_millis(500)).await;
    bob.say(&alice_jid, "are you there?");
    alice
        .message("Bob's message", &bob_jid, |m| m.body == "are you there?")
        .await;

    for session in [alice, bob] {
        session.shutdown().await;
    }
}

/// The user's availability and status message reach their contacts, and
/// stay chosen in the next run.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn setting_availability_and_status() {
    use caelum_core::OwnPresence;
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    bob.contact("Alice online", &alice_jid, |c| {
        c.presence == Some(Presence::Online) && c.status.is_none()
    })
    .await;

    alice.send(AccountCommand::SetPresence(OwnPresence {
        presence: Presence::Busy,
        status: Some("  In a meeting ".into()),
    }));
    alice
        .expect("Alice's own availability", |e| match e {
            BackendEvent::Account(AccountEvent::OwnPresence(p))
                if p.presence == Presence::Busy && p.status.as_deref() == Some("In a meeting") =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    bob.contact("Alice busy", &alice_jid, |c| {
        c.presence == Some(Presence::Busy) && c.status.as_deref() == Some("In a meeting")
    })
    .await;

    // XMPP has no invisibility to offer.
    alice.send(AccountCommand::SetPresence(OwnPresence {
        presence: Presence::Offline,
        status: None,
    }));
    alice.error("going invisible").await;

    // Away, without a message.
    alice.send(AccountCommand::SetPresence(OwnPresence {
        presence: Presence::Away,
        status: None,
    }));
    bob.contact("Alice away", &alice_jid, |c| {
        c.presence == Some(Presence::Away) && c.status.is_none()
    })
    .await;

    // The next run starts with what she chose, also on a new stream when
    // the server no longer has the one she left it.
    let (jid, id, dir) = alice.shutdown().await;
    server.kick(&alice_jid).await;
    bob.contact("Alice gone", &alice_jid, |c| {
        c.presence == Some(Presence::Offline)
    })
    .await;
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice
        .expect("Alice's availability kept", |e| match e {
            BackendEvent::Account(AccountEvent::OwnPresence(p)) if p.presence == Presence::Away => {
                Some(())
            }
            _ => None,
        })
        .await;
    alice.online().await;
    bob.contact("Alice away again", &alice_jid, |c| {
        c.presence == Some(Presence::Away)
    })
    .await;

    for session in [alice, bob] {
        session.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn omemo_between_vireo_users() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;

    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;

    // Encryption turns on by itself once Bob's device list is known.
    alice.open(&bob_jid);
    bob.open(&alice_jid);
    let view = alice
        .security("Bob's devices", &bob_jid, |s| s.available && s.enabled)
        .await;
    let bob_device = Vireo::devices(&view, &bob_jid);
    assert_eq!(bob_device.len(), 1, "{view:?}");

    // Alice starts the session with a prekey message; Bob answers on it.
    let sent = alice.say_sent(&bob_jid, "hello bob").await;
    let first = bob
        .message("Alice's first message", &alice_jid, |m| {
            readable(m, "hello bob")
        })
        .await;
    bob.say_sent(&alice_jid, "hi alice").await;
    alice
        .message("Bob's reply", &bob_jid, |m| readable(m, "hi alice"))
        .await;

    // A correction is encrypted like the message.
    alice.send(MessageCommand::EditMessage {
        conversation: conversation(&bob_jid),
        message_id: sent.id.clone(),
        body: "hello, bob".into(),
    });
    bob.message("the correction", &alice_jid, |m| {
        m.id == first.id && m.body == "hello, bob" && m.edited
    })
    .await;

    // Files are encrypted before upload, under a random name. Bob learns
    // the real one, inside the encrypted message.
    let file = alice.dir.path().join("notes.txt");
    let contents = b"OMEMO media sharing works\n".repeat(100);
    std::fs::write(&file, &contents).unwrap();
    alice.send(MessageCommand::SendFile {
        conversation: conversation(&bob_jid),
        path: file,
        caption: String::new(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let shared = bob
        .message("the shared file", &alice_jid, |m| {
            !m.own && m.attachment.is_some()
        })
        .await;
    assert!(shared.encrypted);
    let attachment = shared.attachment.as_ref().unwrap();
    assert_eq!(attachment.name, "notes.txt");
    assert_eq!(attachment.size, Some(contents.len() as u64));
    bob.send(MediaCommand::FetchMedia {
        conversation: conversation(&alice_jid),
        message_id: shared.id.clone(),
        thumbnail: false,
    });
    let bytes = bob
        .expect("the file's contents", |e| match e {
            BackendEvent::Media(MediaEvent::Media {
                message_id, result, ..
            }) if *message_id == shared.id => Some(result.clone()),
            _ => None,
        })
        .await
        .expect("download");
    assert_eq!(*bytes, contents);

    // After a restart, the encrypted messages read before are found before
    // any of them loads, corrected as they were.
    let alice = alice.restart().await;
    for (query, found) in [("hello", "hello, bob"), ("hi", "hi alice")] {
        alice.send(ConversationCommand::Search {
            conversation: conversation(&bob_jid),
            query: query.into(),
        });
        let messages = alice
            .expect("search results", |e| match e {
                BackendEvent::Timeline(TimelineEvent::SearchResults {
                    query: q, messages, ..
                }) if q == query => Some(messages.clone()),
                _ => None,
            })
            .await;
        let bodies: Vec<&str> = messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, [found]);
    }

    // History from the archive is still readable too: Alice's own messages
    // and Bob's alike.
    alice.open(&bob_jid);
    let mut want = vec!["hello, bob", "hi alice"];
    alice
        .expect("readable history", |e| {
            if let BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: c,
                messages,
            })
            | BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation: c,
                messages,
            }) = e
                && c.0 == bob_jid
            {
                for m in messages {
                    assert_ne!(m.kind, MessageKind::Undecryptable, "{m:?}");
                    want.retain(|w| *w != m.body);
                }
            }
            want.is_empty().then_some(())
        })
        .await;

    // Alice verifies Bob's device. Bob's new device is then not trusted
    // until she verifies it too (blind trust before verification).
    alice.send(EncryptionCommand::SetKeyTrust {
        conversation: conversation(&bob_jid),
        owner: bob_jid.clone(),
        device: bob_device[0].clone(),
        trust: KeyTrust::Verified,
    });
    alice
        .security("Bob's device verified", &bob_jid, |s| {
            s.devices
                .iter()
                .any(|d| d.device == bob_device[0] && d.trust == KeyTrust::Verified)
        })
        .await;
    let bob2 = Vireo::sign_in(&server, &bob_jid);
    bob2.online().await;
    bob2.open(&alice_jid);
    let view = alice
        .security("Bob's second device", &bob_jid, |s| {
            Vireo::devices(s, &bob_jid).len() == 2
        })
        .await;
    let bob2_device = Vireo::devices(&view, &bob_jid)
        .into_iter()
        .find(|d| *d != bob_device[0])
        .unwrap();
    let new = view
        .devices
        .iter()
        .find(|d| d.device == bob2_device)
        .unwrap();
    assert_eq!(new.trust, KeyTrust::Undecided, "{view:?}");

    alice.say_sent(&bob_jid, "only for verified devices").await;
    bob.message("a message for the verified device", &alice_jid, |m| {
        readable(m, "only for verified devices")
    })
    .await;
    bob2.message("a message not encrypted for it", &alice_jid, |m| {
        !m.own && m.kind == MessageKind::Undecryptable
    })
    .await;

    // Once verified, the new device is encrypted for too.
    alice.send(EncryptionCommand::SetKeyTrust {
        conversation: conversation(&bob_jid),
        owner: bob_jid.clone(),
        device: bob2_device.clone(),
        trust: KeyTrust::Verified,
    });
    alice.say_sent(&bob_jid, "for both of you").await;
    bob.message("a message for both devices", &alice_jid, |m| {
        readable(m, "for both of you")
    })
    .await;
    bob2.message("a message for both devices", &alice_jid, |m| {
        readable(m, "for both of you")
    })
    .await;

    // Bob's own devices read each other's messages, through carbons. A
    // device lists only the user's other devices.
    bob.security("Bob's other device", &alice_jid, |s| {
        Vireo::devices(s, &bob_jid) == [bob2_device.clone()]
    })
    .await;
    bob.say_sent(&alice_jid, "sent from my first device").await;
    bob2.message("a carbon of Bob's own message", &alice_jid, |m| {
        m.own && m.body == "sent from my first device" && m.encrypted
    })
    .await;
    alice
        .message("Bob's message", &bob_jid, |m| {
            readable(m, "sent from my first device")
        })
        .await;

    // Turned off, messages go unencrypted.
    alice.send(EncryptionCommand::SetEncryption {
        conversation: conversation(&bob_jid),
        enabled: false,
    });
    alice
        .security("encryption off", &bob_jid, |s| !s.enabled)
        .await;
    alice.say(&bob_jid, "in the clear");
    let plain = bob
        .message("an unencrypted message", &alice_jid, |m| {
            !m.own && m.body == "in the clear"
        })
        .await;
    assert!(!plain.encrypted);

    for session in [alice, bob, bob2] {
        session.shutdown().await;
    }
}

/// The echo bot in `omemo_echo_bot.py`, on slixmpp-omemo.
struct EchoBot {
    child: tokio::process::Child,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

/// The namespace the bot names in its output for each OMEMO version.
fn bot_namespace(legacy_only: bool) -> &'static str {
    if legacy_only {
        "eu.siacs.conversations.axolotl"
    } else {
        "urn:xmpp:omemo:2"
    }
}

impl EchoBot {
    /// Starts the bot, in `room` if given, with legacy OMEMO only or with
    /// both versions (so Vireo picks OMEMO 2).
    async fn start(
        server: &Server,
        python: &str,
        jid: &str,
        room: Option<&str>,
        legacy_only: bool,
    ) -> Self {
        let (host, port) = server.address.rsplit_once(':').unwrap();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/omemo_echo_bot.py");
        let mut command = tokio::process::Command::new(python);
        command
            .arg("-I")
            .arg(script)
            .args([jid, PASSWORD, host, port])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        if let Some(room) = room {
            command.env("OMEMO_BOT_ROOM", room);
        }
        if legacy_only {
            command.env("OMEMO_BOT_VERSIONS", "legacy");
        }
        if let Ok(ca) = std::env::var("SSL_CERT_FILE") {
            command.arg(ca);
        }
        let mut child = command.spawn().expect("start the echo bot");
        let stdout = child.stdout.take().unwrap();
        let mut bot = Self {
            child,
            lines: tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(stdout)),
        };
        bot.expect("READY").await;
        bot
    }

    /// Waits for a line of the bot's output that starts with `prefix`.
    async fn expect(&mut self, prefix: &str) -> String {
        let mut seen = Vec::new();
        let found = tokio::time::timeout(STEP, async {
            while let Some(line) = self.lines.next_line().await.unwrap() {
                assert!(!line.starts_with("DECRYPT-FAILED"), "the bot: {line}");
                if line.starts_with(prefix) {
                    return Some(line);
                }
                seen.push(line);
            }
            None
        })
        .await;
        match found {
            Ok(Some(line)) => line,
            _ => panic!("the bot never said {prefix:?}; it said {seen:#?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server and slixmpp-omemo; see the module docs"]
async fn omemo_with_slixmpp_omemo() {
    omemo_with_python(true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server and slixmpp-omemo; see the module docs"]
async fn omemo_2_with_python_omemo() {
    omemo_with_python(false).await;
}

/// Chats with the echo bot, in legacy OMEMO or (when the bot speaks both)
/// OMEMO 2.
async fn omemo_with_python(legacy_only: bool) {
    let server = server();
    let python = std::env::var("CAELUM_OMEMO_PYTHON")
        .expect("set CAELUM_OMEMO_PYTHON to a Python with slixmpp-omemo");
    let me_jid = server.register("me").await;
    let bot_jid = server.register("bot").await;
    server.befriend(&me_jid, &bot_jid).await;

    let mut bot = EchoBot::start(&server, &python, &bot_jid, None, legacy_only).await;
    let me = Vireo::sign_in(&server, &me_jid);
    me.online().await;
    me.open(&bot_jid);
    me.security("the bot's devices", &bot_jid, |s| s.available && s.enabled)
        .await;

    // Vireo starts the session; the bot answers on it.
    me.say_sent(&bot_jid, "ping 1").await;
    let got = bot.expect("GOT").await;
    assert!(got.contains(bot_namespace(legacy_only)), "{got}");
    me.message("the bot's echo", &bot_jid, |m| readable(m, "echo: ping 1"))
        .await;
    me.say_sent(&bot_jid, "ping 2").await;
    me.message("the second echo", &bot_jid, |m| readable(m, "echo: ping 2"))
        .await;

    // A file Vireo shares comes back as the bot's own aesgcm:// share,
    // which Vireo downloads and decrypts.
    let file = me.dir.path().join("picture.png");
    let contents: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(&file, &contents).unwrap();
    me.send(MessageCommand::SendFile {
        conversation: conversation(&bot_jid),
        path: file,
        caption: String::new(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    bot.expect("SENT aesgcm://").await;
    let shared = me
        .message("the bot's file", &bot_jid, |m| {
            !m.own
                && m.attachment
                    .as_ref()
                    .is_some_and(|a| a.name.ends_with(".png"))
        })
        .await;
    me.send(MediaCommand::FetchMedia {
        conversation: conversation(&bot_jid),
        message_id: shared.id.clone(),
        thumbnail: false,
    });
    let bytes = me
        .expect("the file's contents", |e| match e {
            BackendEvent::Media(MediaEvent::Media {
                message_id, result, ..
            }) if *message_id == shared.id => Some(result.clone()),
            _ => None,
        })
        .await
        .expect("download");
    assert_eq!(*bytes, contents);

    // On a second device of mine, the bot starts the session: its next
    // echo reaches it as a prekey message from python-omemo. My message
    // reaches it too, as a carbon.
    let me2 = Vireo::sign_in(&server, &me_jid);
    me2.online().await;
    me2.open(&bot_jid);
    me.security("my other device", &bot_jid, |s| {
        Vireo::devices(s, &me_jid).len() == 1
    })
    .await;
    me.say_sent(&bot_jid, "ping 3").await;
    me2.message("my message, by carbon", &bot_jid, |m| {
        m.own && m.body == "ping 3" && m.encrypted
    })
    .await;
    me2.message("an echo on a session the bot started", &bot_jid, |m| {
        readable(m, "echo: ping 3")
    })
    .await;

    for session in [me, me2] {
        session.shutdown().await;
    }
    let _ = bot.child.kill().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn notification_reply_on_startup() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice.open(&bob_jid);
    bob.open(&alice_jid);
    alice
        .security("Bob's devices", &bob_jid, |s| s.available && s.enabled)
        .await;
    bob.security("Alice's devices", &alice_jid, |s| s.available && s.enabled)
        .await;
    bob.send(ConversationCommand::SetTyping {
        conversation: conversation(&alice_jid),
        typing: true,
    });
    alice
        .expect("Bob is typing", |event| match event {
            BackendEvent::Timeline(TimelineEvent::Typing {
                conversation,
                users,
            }) if conversation.0 == bob_jid && !users.is_empty() => Some(()),
            _ => None,
        })
        .await;
    alice.send(ConversationCommand::CloseConversation(conversation(
        &bob_jid,
    )));
    let sent = bob.say_sent(&alice_jid, "Lunch?").await;
    let n = alice
        .notification("Bob's encrypted message", &bob_jid)
        .await;
    assert!(n.actionable);
    assert_eq!(n.text, "Lunch?");

    // A notification action can start a new session before it is online.
    let (jid, id, dir) = alice.shutdown().await;
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.send(ConversationCommand::ReplyToNotification {
        conversation: conversation(&bob_jid),
        thread: None,
        body: "Yes!".into(),
    });
    alice.online().await;
    let mut read = false;
    let mut answered = false;
    bob.expect("encrypted answer and displayed marker", |event| {
        match event {
            BackendEvent::Timeline(TimelineEvent::Receipt {
                message_id,
                state: MessageState::Read,
                ..
            }) if *message_id == sent.id => read = true,
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted { messages, .. }) => {
                answered |= messages.iter().any(|m| readable(m, "Yes!"));
            }
            _ => {}
        }
        (read && answered).then_some(())
    })
    .await;

    let next = bob.say_sent(&alice_jid, "Noon?").await;
    alice.notification("Bob's second message", &bob_jid).await;
    let (jid, id, dir) = alice.shutdown().await;
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.send(ConversationCommand::MarkNotificationRead {
        conversation: conversation(&bob_jid),
        thread: None,
    });
    bob.expect("displayed marker without a reply", |event| match event {
        BackendEvent::Timeline(TimelineEvent::Receipt {
            message_id,
            state: MessageState::Read,
            ..
        }) if *message_id == next.id => Some(()),
        _ => None,
    })
    .await;
    alice.shutdown().await;
    bob.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn notifications() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let room = server.private_room("Plans", &alice_jid, &[&bob_jid]).await;
    let local = |jid: &str| jid.split_once('@').unwrap().0.to_owned();
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;

    // A message from Bob notifies Alice, under his name.
    alice
        .contact("Bob in the roster", &bob_jid, |c| c.name == local(&bob_jid))
        .await;
    bob.say(&alice_jid, "Lunch?");
    let n = alice.notification("Bob's message", &bob_jid).await;
    assert_eq!(n.title, local(&bob_jid));
    assert_eq!((n.sender.as_deref(), n.text.as_str()), (None, "Lunch?"));

    // Off silences his chat, also after a restart.
    alice.set_notify(&bob_jid, NotifyLevel::Off);
    alice
        .contact("notifications off", &bob_jid, |c| {
            c.notify == NotifyLevel::Off
        })
        .await;
    let alice = alice.restart().await;
    alice
        .contact("still off", &bob_jid, |c| c.notify == NotifyLevel::Off)
        .await;
    bob.say(&alice_jid, "Pizza?");
    alice
        .quietly("the silenced message", &bob_jid, "Pizza?")
        .await;
    alice.set_notify(&bob_jid, NotifyLevel::Default);
    alice
        .contact("notifications back", &bob_jid, |c| {
            c.notify == NotifyLevel::Default
        })
        .await;
    bob.say(&alice_jid, "Pasta?");
    let n = alice.notification("the next message", &bob_jid).await;
    assert_eq!(n.text, "Pasta?");

    // An invitation notifies Bob.
    alice.send(RoomCommand::Join(room.clone()));
    alice.expect("the room joined", ready(&room)).await;
    server.invite(&room, &[&bob_jid]).await;
    let n = bob.notification("the invitation", &room).await;
    assert!(!n.actionable);
    assert!(n.text.contains("invited you"), "{n:?}");
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    bob.open(&room);
    bob.security("encryption for Alice", &room, |s| {
        s.enabled && !Vireo::devices(s, &alice_jid).is_empty()
    })
    .await;

    // With Mentions, only a message naming Alice's nickname notifies her,
    // as Bob in the room's name.
    alice.set_notify(&room, NotifyLevel::Mentions);
    alice
        .contact("mentions only", &room, |c| {
            c.notify == NotifyLevel::Mentions
        })
        .await;
    bob.say(&room, "Who is coming?");
    alice
        .quietly("the message without a mention", &room, "Who is coming?")
        .await;
    // Bob finds Alice among the room's occupants by her nickname.
    let query = local(&alice_jid)[..3].to_owned();
    bob.send(RoomCommand::FindMembers {
        conversation: conversation(&room),
        query: query.clone(),
    });
    let found = bob
        .expect("Alice found", |e| match e {
            BackendEvent::Room(RoomEvent::MemberMatches {
                conversation: c,
                query: q,
                members,
            }) if c.0 == room && *q == query => Some(members.clone()),
            _ => None,
        })
        .await;
    let names: Vec<&str> = found.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, [local(&alice_jid)]);
    let mention = format!("{}, are you coming?", local(&alice_jid).to_uppercase());
    bob.say(&room, &mention);
    let n = alice.notification("the mention", &room).await;
    assert!(n.mention, "{n:?}");
    assert_eq!(n.title, "Plans");
    assert_eq!(n.sender.as_deref(), Some(local(&bob_jid).as_str()));
    assert_eq!(n.text, mention);
}

fn removed(room: &str) -> impl Fn(&BackendEvent) -> Option<()> + '_ {
    move |e| {
        matches!(e, BackendEvent::Room(RoomEvent::ConversationRemoved(c)) if c.0 == room)
            .then_some(())
    }
}

fn ready(room: &str) -> impl Fn(&BackendEvent) -> Option<()> + '_ {
    move |e| {
        matches!(e, BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0 == room)
            .then_some(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn private_group_chats() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let room = server
        .private_room("Book club", &alice_jid, &[&bob_jid])
        .await;
    // Bob first, so his keys are published by the time Alice joins.
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;

    // Alice joins: the room has its name, and encrypts for Bob.
    alice.send(RoomCommand::Join(room.clone()));
    alice.expect("the room joined", ready(&room)).await;
    alice
        .contact("the room's name", &room, |c| c.name == "Book club")
        .await;
    alice.open(&room);
    alice
        .security("encryption for Bob", &room, |s| {
            s.enabled && !Vireo::devices(s, &bob_jid).is_empty()
        })
        .await;

    // Bob accepts an invitation, and his side encrypts for Alice.
    server.invite(&room, &[&bob_jid]).await;
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    bob.open(&room);
    bob.security("encryption for Alice", &room, |s| {
        s.enabled && !Vireo::devices(s, &alice_jid).is_empty()
    })
    .await;

    // Messages go both ways, encrypted; Alice's own shows once the room
    // reflects it.
    alice.say(&room, "Shall we read Dune?");
    alice
        .message("the room's reflection", &room, |m| {
            m.own && m.body == "Shall we read Dune?" && m.encrypted && m.state == MessageState::Sent
        })
        .await;
    bob.message("Alice's message", &room, |m| {
        readable(m, "Shall we read Dune?")
    })
    .await;
    bob.say(&room, "Yes, the first one");
    alice
        .message("Bob's answer", &room, |m| readable(m, "Yes, the first one"))
        .await;

    // A message sent while Bob is away, by Alice who has gone by the time
    // he is back, decrypts from the room's archive: it names her address.
    let (bob_jid, bob_id, bob_dir) = bob.shutdown().await;
    alice.say(&room, "Chapter one tonight");
    alice
        .message("the reflection", &room, |m| {
            m.own && m.body == "Chapter one tonight" && m.state == MessageState::Sent
        })
        .await;
    let (alice_jid, alice_id, alice_dir) = alice.shutdown().await;
    let bob = Vireo::start(&bob_jid, bob_id, StartMode::Restore, bob_dir);
    bob.online().await;
    bob.contact("the room again", &room, |c| c.name == "Book club")
        .await;
    bob.open(&room);
    bob.message("Alice's message from the archive", &room, |m| {
        readable(m, "Chapter one tonight")
    })
    .await;
    let alice = Vireo::start(&alice_jid, alice_id, StartMode::Restore, alice_dir);
    alice.online().await;

    // Alice's second device joins the room from her bookmarks.
    let alice_phone = Vireo::sign_in(&server, &alice_jid);
    alice_phone.online().await;
    alice_phone
        .contact("the bookmarked room", &room, |c| c.name == "Book club")
        .await;

    // Leaving on one device leaves on the other.
    alice_phone.send(ConversationCommand::LeaveConversation(conversation(&room)));
    alice_phone.expect("the room left", removed(&room)).await;
    alice
        .expect("the room left on the other device", removed(&room))
        .await;
    let alice = alice.restart().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !alice.conversations.lock().unwrap().contains_key(&room),
        "the left room came back"
    );

    // An invitation can be declined.
    let chess = server.private_room("Chess", &alice_jid, &[&bob_jid]).await;
    server.invite(&chess, &[&bob_jid]).await;
    bob.contact("the second invitation", &chess, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&chess),
        accept: false,
    });
    bob.expect("the invitation declined", removed(&chess)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server and slixmpp-omemo; see the module docs"]
async fn group_omemo_with_slixmpp_omemo() {
    for legacy_only in [true, false] {
        group_omemo_with_python(legacy_only).await;
    }
}

async fn group_omemo_with_python(legacy_only: bool) {
    let server = server();
    let python = std::env::var("CAELUM_OMEMO_PYTHON")
        .expect("set CAELUM_OMEMO_PYTHON to a Python with slixmpp-omemo");
    let me_jid = server.register("me").await;
    let bot_jid = server.register("bot").await;
    let room = server.private_room("Echo room", &me_jid, &[&bot_jid]).await;
    let mut bot = EchoBot::start(&server, &python, &bot_jid, Some(&room), legacy_only).await;
    let me = Vireo::sign_in(&server, &me_jid);
    me.online().await;
    me.send(RoomCommand::Join(room.clone()));
    me.expect("the room joined", ready(&room)).await;
    me.open(&room);
    me.security("encryption for the bot", &room, |s| {
        s.enabled && !Vireo::devices(s, &bot_jid).is_empty()
    })
    .await;

    me.say(&room, "ping the room");
    let got = bot.expect("GOT-GROUP").await;
    assert!(got.ends_with("ping the room"), "{got}");
    assert!(got.contains(bot_namespace(legacy_only)), "{got}");
    bot.expect("SENT-GROUP").await;
    me.message("the bot's echo", &room, |m| {
        readable(m, "echo: ping the room")
    })
    .await;
}

/// Alice creates a private room for Bob, names it, gives it a topic, and
/// invites Carol to it; then she renames Bob in her contacts and removes
/// him.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn managing_rooms_and_contacts() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let carol_jid = server.register("carol").await;
    server.befriend_in(&alice_jid, &bob_jid, &["Friends"]).await;
    // Carol and Bob first, so their keys are published when Alice makes
    // them members.
    let carol = Vireo::sign_in(&server, &carol_jid);
    carol.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    alice
        .contact("Bob in the roster", &bob_jid, |c| {
            bob_jid.starts_with(&c.name)
        })
        .await;

    // Alice creates the room, inviting Bob, and it opens.
    alice.send(RoomCommand::CreateRoom {
        name: "Garden club".into(),
        private: true,
        invite: vec![bob_jid.clone()],
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c))
                if c.0.starts_with("garden-club-") =>
            {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    assert!(
        room.ends_with(&format!("@conference.{}", server.domain)),
        "{room}"
    );
    alice.open(&room);
    alice
        .details("Alice's rights", &room, |d| {
            d.can_rename && d.can_set_topic && d.can_invite && !d.can_remove
        })
        .await;
    // It is private, so it encrypts for Bob, its member.
    alice
        .security("encryption for Bob", &room, |s| {
            s.enabled && !Vireo::devices(s, &bob_jid).is_empty()
        })
        .await;

    // Bob is invited, joins, and finds the room's name.
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    bob.contact("the room's name", &room, |c| c.name == "Garden club")
        .await;
    bob.open(&room);
    bob.details("Bob's rights", &room, |d| !d.can_rename && !d.can_invite)
        .await;

    // Alice gives it a topic and a new name, which Bob sees.
    alice.send(RoomCommand::SetTopic {
        conversation: conversation(&room),
        topic: "Tomatoes and beans".into(),
    });
    bob.details("the topic", &room, |d| {
        d.topic.as_deref() == Some("Tomatoes and beans")
    })
    .await;
    alice.send(RoomCommand::Rename {
        conversation: conversation(&room),
        name: "Allotment".into(),
    });
    bob.contact("the new name", &room, |c| c.name == "Allotment")
        .await;
    alice
        .contact("the new name", &room, |c| c.name == "Allotment")
        .await;

    // Alice, its owner, gives it a picture, which Bob sees, then removes it.
    alice
        .details("the right to set its picture", &room, |d| d.can_set_avatar)
        .await;
    bob.details("no right to set its picture", &room, |d| !d.can_set_avatar)
        .await;
    let png = alice.dir.path().join("room.png");
    std::fs::write(&png, pixel_png()).unwrap();
    alice.send(RoomCommand::SetRoomAvatar {
        conversation: conversation(&room),
        path: Some(png),
    });
    bob.contact("the room's picture", &room, |c| c.avatar.is_some())
        .await;
    alice.send(RoomCommand::SetRoomAvatar {
        conversation: conversation(&room),
        path: None,
    });
    bob.contact("the picture removed", &room, |c| c.avatar.is_none())
        .await;

    // Alice invites Carol, who joins; messages to the room are encrypted
    // for her too.
    alice.send(RoomCommand::Invite {
        conversation: conversation(&room),
        address: carol_jid.clone(),
    });
    carol
        .contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    carol.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    carol.expect("the room joined", ready(&room)).await;
    carol
        .contact("the room's name", &room, |c| c.name == "Allotment")
        .await;
    alice
        .security("encryption for Carol", &room, |s| {
            !Vireo::devices(s, &carol_jid).is_empty()
        })
        .await;
    alice.say(&room, "Seedlings on Sunday");
    carol
        .message("Alice's message", &room, |m| {
            readable(m, "Seedlings on Sunday")
        })
        .await;

    // Alice renames Bob in her contacts, which keeps his group.
    alice.open(&bob_jid);
    alice
        .details("Bob's details", &bob_jid, |d| d.can_rename && d.can_remove)
        .await;
    alice.send(RoomCommand::Rename {
        conversation: conversation(&bob_jid),
        name: "Bobby".into(),
    });
    alice
        .contact("Bob renamed", &bob_jid, |c| c.name == "Bobby")
        .await;
    let (user, host) = alice_jid.split_once('@').unwrap();
    let roster = server
        .api(
            "get_roster",
            serde_json::json!({"user": user, "host": host}),
        )
        .await;
    let roster: serde_json::Value = serde_json::from_str(&roster).unwrap();
    let item = roster
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["jid"] == bob_jid.as_str())
        .unwrap_or_else(|| panic!("Bob is not in {roster}"));
    assert_eq!(item["nick"], "Bobby", "{item}");
    assert_eq!(item["groups"], serde_json::json!(["Friends"]), "{item}");

    // Then removes him, which ends the subscriptions both ways.
    alice.send(AccountCommand::RemoveContact(conversation(&bob_jid)));
    alice.expect("Bob removed", removed(&bob_jid)).await;
    bob.contact("Alice gone", &alice_jid, |c| {
        c.contact != Some(ContactStatus::Added) && c.presence.is_none()
    })
    .await;

    for session in [alice, bob, carol] {
        session.shutdown().await;
    }
}

/// The key the stand-in app server says it signs pushes with (RFC 8292's
/// example).
const VAPID_KEY: &str =
    "BA1Hxzyi1RUM1b5wjxsn7nGxAszw2u61m164i3MrAIxHF6YK5h4SDYic-dRuU_RCPCfA5aq9ojSwk5Y2EmClBPs";

/// A stand-in for caelum-push, connected to the test server as the
/// component `push.localhost` in raw XML (XEP-0114): it registers any
/// endpoint under a node named after it, and reports what is published.
struct AppServer {
    // Two components with this same address would get each other's IQs.
    _exclusive: tokio::sync::MutexGuard<'static, ()>,
    registered: tokio::sync::mpsc::UnboundedReceiver<String>,
    published: tokio::sync::mpsc::UnboundedReceiver<String>,
    task: tokio::task::JoinHandle<()>,
}

const APP_SERVER: &str = "push.localhost";

impl AppServer {
    async fn start() -> Self {
        use sha1::Digest as _;
        use tokio::io::AsyncWriteExt as _;
        static COMPONENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let exclusive = COMPONENT.lock().await;
        let mut socket = tokio::net::TcpStream::connect("127.0.0.1:5347")
            .await
            .expect("a component port for push.localhost on 127.0.0.1:5347");
        let mut buffer = String::new();
        socket
            .write_all(
                format!(
                    "<stream:stream xmlns='jabber:component:accept' \
                     xmlns:stream='http://etherx.jabber.org/streams' to='{APP_SERVER}'>"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        read_through(&mut socket, &mut buffer, "<stream:stream").await;
        let header = read_through(&mut socket, &mut buffer, ">").await;
        let id = attribute(&header, "id").expect("a stream id");
        let digest = sha1::Sha1::digest(format!("{id}vireo-test"));
        let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        socket
            .write_all(format!("<handshake>{digest}</handshake>").as_bytes())
            .await
            .unwrap();
        read_through(&mut socket, &mut buffer, "<handshake").await;
        let (registered_tx, registered) = tokio::sync::mpsc::unbounded_channel();
        let (published_tx, published) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut nodes = 0;
            loop {
                let iq = next_iq(&mut socket, &mut buffer).await;
                let tag = &iq[..iq.find('>').unwrap()];
                let (Some(from), Some(id)) = (attribute(tag, "from"), attribute(tag, "id")) else {
                    continue;
                };
                let kind = attribute(tag, "type").unwrap_or_default();
                let reply = if kind == "get" && iq.contains("disco#info") {
                    format!(
                        "<query xmlns='http://jabber.org/protocol/disco#info'>\
                           <identity category='pubsub' type='push'/>\
                           <feature var='https://caelum.im/protocol/push'/>\
                           <x xmlns='jabber:x:data' type='result'>\
                             <field var='FORM_TYPE' type='hidden'>\
                               <value>https://caelum.im/protocol/push</value></field>\
                             <field var='vapid'><value>{VAPID_KEY}</value></field></x></query>"
                    )
                } else if kind == "set" && iq.contains("<register") {
                    let endpoint = attribute(&iq, "endpoint").unwrap();
                    assert!(attribute(&iq, "p256dh").is_some() && attribute(&iq, "auth").is_some());
                    // A new one each time, as caelum-push gives.
                    nodes += 1;
                    let node = format!("node-{}-{nodes}", endpoint.rsplit('/').next().unwrap());
                    registered_tx.send(endpoint).ok();
                    format!("<registered xmlns='https://caelum.im/protocol/push' node='{node}'/>")
                } else if kind == "set" && iq.contains("<publish") {
                    published_tx.send(attribute(&iq, "node").unwrap()).ok();
                    String::new()
                } else if kind == "get" || kind == "set" {
                    String::new()
                } else {
                    continue;
                };
                let answer = format!(
                    "<iq type='result' from='{APP_SERVER}' to='{from}' id='{id}'>{reply}</iq>"
                );
                if socket.write_all(answer.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        Self {
            _exclusive: exclusive,
            registered,
            published,
            task,
        }
    }

    async fn registered(&mut self) -> String {
        tokio::time::timeout(STEP, self.registered.recv())
            .await
            .expect("a registration in time")
            .unwrap()
    }

    async fn published(&mut self) -> String {
        tokio::time::timeout(STEP, self.published.recv())
            .await
            .expect("a push in time")
            .unwrap()
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads until the buffer holds `needle`, and takes everything through it.
async fn read_through(
    socket: &mut tokio::net::TcpStream,
    buffer: &mut String,
    needle: &str,
) -> String {
    use tokio::io::AsyncReadExt as _;
    loop {
        if let Some(at) = buffer.find(needle) {
            return buffer.drain(..at + needle.len()).collect();
        }
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the server closed the component stream");
        buffer.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
}

/// The next whole IQ on the stream, as text.
async fn next_iq(socket: &mut tokio::net::TcpStream, buffer: &mut String) -> String {
    use tokio::io::AsyncReadExt as _;
    loop {
        if let Some(start) = buffer.find("<iq")
            && let Some(tag_end) = buffer[start..].find('>').map(|i| i + start)
        {
            let end = if buffer[..tag_end].ends_with('/') {
                Some(tag_end + 1)
            } else {
                buffer[tag_end..].find("</iq>").map(|i| tag_end + i + 5)
            };
            if let Some(end) = end {
                let iq = buffer[start..end].to_owned();
                buffer.drain(..end);
                return iq;
            }
        }
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the server closed the component stream");
        buffer.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
}

/// The value of an attribute in a bit of XML.
fn attribute(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!(" {name}="))? + name.len() + 2;
    let quote = xml[start..].chars().next()?;
    let value = &xml[start + 1..];
    Some(value[..value.find(quote)?].to_owned())
}

#[tokio::test]
#[ignore = "needs a local XMPP server; see the module docs"]
async fn push_wakes_for_messages_that_wait() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let mut app_server = AppServer::start().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    // Alice tells the app the key the app server signs pushes with, for
    // the UnifiedPush distributor.
    let key = alice
        .expect("the push key", |e| match e {
            BackendEvent::Account(AccountEvent::PushKey(key)) => Some(key.clone()),
            _ => None,
        })
        .await;
    assert_eq!(key.as_deref(), Some(VAPID_KEY));
    let saved = Storage::new(alice.dir.path(), false)
        .unwrap()
        .account_dir(&alice.id)
        .unwrap()
        .join("xmpp-push.json");

    // The server offers the app server among its services, so Alice
    // registers there and enables push with the node she got.
    let endpoint = PushEndpoint {
        url: "https://up.example.net/alice".into(),
        keys: Some(PushKeys {
            p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        }),
        gateway: None,
    };
    alice.send(BackendCommand::SetPush(Some(endpoint.clone())));
    assert_eq!(
        app_server.registered().await,
        "https://up.example.net/alice"
    );
    tokio::time::timeout(STEP, async {
        while !saved.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("push enabled and saved");

    // Away, Alice's server pushes for Bob's message.
    let (jid, id, dir) = alice.shutdown().await;
    bob.say(&alice_jid, "Are you awake?");
    assert_eq!(app_server.published().await, "node-alice-1");

    // Woken by the push long after, Alice still hears of it. Over BOSH the
    // server only sees the session left when it times out, and ejabberd
    // may push more than once until then.
    tokio::time::sleep(Duration::from_secs(62)).await;
    while app_server.published.try_recv().is_ok() {}
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.send(BackendCommand::Pushed(b"{\"wake\":true}".to_vec()));
    let n = alice.notification("Bob's waiting message", &bob_jid).await;
    assert_eq!(n.text, "Are you awake?");

    // Each run of the app registers anew, in case the app server lost the
    // key it sealed the node with. This one starts a new session, which
    // enables the node it has until the app knows its endpoint.
    let (jid, id, dir) = alice.shutdown().await;
    std::fs::remove_file(saved.with_file_name("xmpp-session.json")).expect("a session saved");
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.online().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    alice.send(BackendCommand::SetPush(Some(endpoint)));
    assert_eq!(
        app_server.registered().await,
        "https://up.example.net/alice"
    );
    tokio::time::timeout(STEP, async {
        while !std::fs::read_to_string(&saved).is_ok_and(|s| s.contains("node-alice-2")) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the new node saved");
    // Its pushes come: dropping the node before left it in place.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (jid, id, dir) = alice.shutdown().await;
    while app_server.published.try_recv().is_ok() {}
    bob.say(&alice_jid, "Asleep again?");
    assert_eq!(app_server.published().await, "node-alice-2");
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.online().await;

    // Without an endpoint, push stops.
    alice.send(BackendCommand::SetPush(None));
    tokio::time::timeout(STEP, async {
        while saved.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("push disabled");
    alice.shutdown().await;
    bob.say(&alice_jid, "Never mind");
    let more = tokio::time::timeout(Duration::from_secs(5), app_server.published.recv()).await;
    assert!(more.is_err(), "pushed after push was disabled");
    bob.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local XMPP server; see the module docs"]
async fn sessions_left_to_the_server_push_for_group_chats() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let room = server
        .private_room("Night shift", &alice_jid, &[&bob_jid])
        .await;
    let mut app_server = AppServer::start().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    alice.send(RoomCommand::Join(room.clone()));
    alice.expect("the room joined", ready(&room)).await;
    bob.send(RoomCommand::Join(room.clone()));
    bob.expect("the room joined", ready(&room)).await;
    alice
        .contact("Bob online", &bob_jid, |c| {
            c.presence == Some(Presence::Online)
        })
        .await;

    let endpoint = PushEndpoint {
        url: "https://up.example.net/alice".into(),
        keys: Some(PushKeys {
            p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        }),
        gateway: None,
    };
    alice.send(BackendCommand::SetPush(Some(endpoint.clone())));
    app_server.registered().await;
    let account_dir = Storage::new(alice.dir.path(), false)
        .unwrap()
        .account_dir(&alice.id)
        .unwrap();
    tokio::time::timeout(STEP, async {
        while !account_dir.join("xmpp-push.json").exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("push enabled and saved");
    // Let the enable answer arrive before stopping.
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Stopping with push leaves the session to the server, in the room.
    let (jid, id, dir) = alice.shutdown().await;
    assert!(
        account_dir.join("xmpp-session.json").exists(),
        "the session was saved for resuming"
    );

    // Inactive, Alice is not woken for presence: Bob leaving and coming
    // back, to the room as well.
    let (bob_id_jid, bob_id, bob_dir) = bob.shutdown().await;
    let bob = Vireo::start(&bob_id_jid, bob_id, StartMode::Restore, bob_dir);
    bob.online().await;
    bob.send(RoomCommand::Join(room.clone()));
    bob.expect("the room joined again", ready(&room)).await;
    let early = tokio::time::timeout(Duration::from_secs(5), app_server.published.recv()).await;
    assert!(early.is_err(), "pushed for presence");

    // A message in the room wakes her.
    bob.open(&room);
    bob.say(&room, "Anyone up?");
    assert_eq!(app_server.published().await, "node-alice-1");

    // Woken, she resumes the session: the message is there, and she is
    // still in the room without joining it again.
    let alice = Vireo::start(&jid, id, StartMode::Restore, dir);
    alice.send(BackendCommand::Pushed(b"{\"wake\":true}".to_vec()));
    let n = alice.notification("the room message", &room).await;
    assert_eq!(n.text, "Anyone up?");
    assert!(
        !account_dir.join("xmpp-session.json").exists(),
        "a saved session is taken once"
    );
    alice.open(&room);
    alice.say(&room, "Me");
    bob.message("Alice's answer", &room, |m| m.body == "Me")
        .await;
    alice
        .contact("Bob still online", &bob_jid, |c| {
            c.presence == Some(Presence::Online)
        })
        .await;

    // Without push, stopping ends the session.
    alice.send(BackendCommand::SetPush(None));
    tokio::time::timeout(STEP, async {
        while account_dir.join("xmpp-push.json").exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("push disabled");
    alice.shutdown().await;
    assert!(!account_dir.join("xmpp-session.json").exists());
    // The message also let out the presence held back for Alice, each
    // stanza with a push of its own.
    while app_server.published.try_recv().is_ok() {}
    bob.say(&room, "Night then");
    let more = tokio::time::timeout(Duration::from_secs(5), app_server.published.recv()).await;
    assert!(more.is_err(), "pushed after push was disabled");
    bob.shutdown().await;
}

/// A one-pixel PNG, as a picture to publish.
const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn pixel_png() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(PIXEL_PNG)
        .unwrap()
}

#[tokio::test]
#[ignore = "needs a test XMPP server"]
async fn blocking_pictures_password_and_closing_the_account() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    // Nobody is blocked to begin with.
    alice
        .expect("the block list", |e| match e {
            BackendEvent::Account(AccountEvent::IgnoredUsers(list)) => {
                list.is_empty().then_some(())
            }
            _ => None,
        })
        .await;

    // Alice blocks Bob, and the server drops what he sends.
    alice.send(AccountCommand::SetIgnored {
        user: bob_jid.clone(),
        ignored: true,
    });
    alice
        .expect("Bob blocked", |e| match e {
            BackendEvent::Account(AccountEvent::IgnoredUsers(list)) => {
                (list == std::slice::from_ref(&bob_jid)).then_some(())
            }
            _ => None,
        })
        .await;
    bob.say(&alice_jid, "can you hear me?");
    bob.message("Bob's message taken by the server", &alice_jid, |m| {
        m.own && m.body == "can you hear me?" && m.state != MessageState::Sending
    })
    .await;
    // Past the server's routing of it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Unblocked, his next message arrives, and the blocked one never did.
    alice.send(AccountCommand::SetIgnored {
        user: bob_jid.clone(),
        ignored: false,
    });
    alice
        .expect("Bob unblocked", |e| match e {
            BackendEvent::Account(AccountEvent::IgnoredUsers(list)) => {
                list.is_empty().then_some(())
            }
            _ => None,
        })
        .await;
    bob.say(&alice_jid, "and now?");
    let received = alice
        .message("Bob's message after unblocking", &bob_jid, |m| !m.own)
        .await;
    assert_eq!(received.body, "and now?");

    // Reporting Bob blocks him too.
    alice.send(AccountCommand::Report {
        target: caelum_core::ReportTarget::User(bob_jid.clone()),
        reason: "testing reports".into(),
    });
    // The server's push of the block may come before its answer.
    let (mut reported, mut blocked) = (false, false);
    alice
        .expect("the report taken, and Bob blocked", |e| {
            match e {
                BackendEvent::Done(text) => reported |= text.contains("Reported"),
                BackendEvent::Account(AccountEvent::IgnoredUsers(list)) => {
                    blocked |= list.contains(&bob_jid)
                }
                _ => {}
            }
            (reported && blocked).then_some(())
        })
        .await;
    alice.send(AccountCommand::SetIgnored {
        user: bob_jid.clone(),
        ignored: false,
    });

    // Alice publishes a picture, which she and Bob see.
    let png = alice.dir.path().join("me.png");
    std::fs::write(&png, pixel_png()).unwrap();
    alice.send(AccountCommand::SetOwnAvatar(Some(png)));
    let hash = alice
        .expect("her own picture", |e| match e {
            BackendEvent::Account(AccountEvent::OwnAvatar(Some(hash))) => Some(hash.clone()),
            _ => None,
        })
        .await;
    bob.contact("Alice's picture", &alice_jid, |c| {
        c.avatar.as_ref() == Some(&hash)
    })
    .await;
    bob.send(MediaCommand::FetchAvatar(hash.clone()));
    let content = bob
        .expect("the picture's content", |e| match e {
            BackendEvent::Media(MediaEvent::Avatar { key, result }) if key == &hash => {
                Some(result.clone())
            }
            _ => None,
        })
        .await;
    assert!(content.is_ok_and(|b| b.starts_with(b"\x89PNG")));
    // It comes with the notifications of her messages.
    alice.say(&bob_jid, "Do you like my picture?");
    let n = bob
        .notification("a message with her picture", &alice_jid)
        .await;
    assert_eq!(n.avatar.as_ref(), Some(&hash));
    assert!(n.picture.is_some_and(|b| b.starts_with(b"\x89PNG")));
    // Removed, it goes for both.
    alice.send(AccountCommand::SetOwnAvatar(None));
    alice
        .expect("no picture", |e| {
            matches!(e, BackendEvent::Account(AccountEvent::OwnAvatar(None))).then_some(())
        })
        .await;
    bob.contact("Alice without a picture", &alice_jid, |c| {
        c.avatar.is_none()
    })
    .await;

    // A wrong current password changes nothing.
    alice.send(AccountCommand::ChangePassword {
        current: "not it".into(),
        new: "a-new-password".into(),
    });
    alice
        .expect("the wrong password refused", |e| match e {
            BackendEvent::Account(AccountEvent::PasswordChanged(Err(_))) => Some(()),
            _ => None,
        })
        .await;
    alice.send(AccountCommand::ChangePassword {
        current: PASSWORD.into(),
        new: "a-new-password".into(),
    });
    alice
        .expect("the password changed", |e| match e {
            BackendEvent::Account(AccountEvent::PasswordChanged(result)) => Some(result.clone()),
            _ => None,
        })
        .await
        .unwrap();
    // After the server ends her session, Alice signs in again with the
    // new password, and can still write to Bob.
    server.kick(&alice_jid).await;
    alice.say(&bob_jid, "still here");
    let received = bob
        .message("Alice's message after the kick", &alice_jid, |m| {
            !m.own && m.body == "still here"
        })
        .await;
    assert!(!received.own);
    // The new password is stored for the next start.
    let alice = alice.restart().await;

    // Closing the account asks for the password, then logs out for good.
    alice.send(AccountCommand::DeleteAccount {
        password: PASSWORD.into(),
    });
    alice
        .expect("the old password refused", |e| match e {
            BackendEvent::Account(AccountEvent::DeleteFailed(_)) => Some(()),
            _ => None,
        })
        .await;
    alice.send(AccountCommand::DeleteAccount {
        password: "a-new-password".into(),
    });
    alice
        .expect("logged out", |e| {
            matches!(e, BackendEvent::LoggedOut).then_some(())
        })
        .await;
    // Nobody can sign in to it any more.
    let again = Vireo::start(
        &alice_jid,
        AccountId::generate(Protocol::Xmpp),
        StartMode::Login(LoginRequest {
            protocol: Protocol::Xmpp,
            user: alice_jid.clone(),
            server: server.address.clone(),
            password: "a-new-password".into(),
            browser: false,
            code: false,
            qr: false,
            register: false,
            token: None,
        }),
        tempfile::tempdir().unwrap(),
    );
    let failed = tokio::time::timeout(STEP, async {
        loop {
            match again.events.recv().await.unwrap().1 {
                BackendEvent::LoginFailed(_) => return true,
                BackendEvent::LoggedIn { .. } => return false,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(failed, "signed in to a closed account");
}

#[tokio::test]
#[ignore = "needs a test XMPP server"]
async fn creating_an_account_at_sign_in() {
    let server = server();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let jid = format!("newcomer{nanos:x}@{}", server.domain);
    let created = Vireo::create(&server, &jid);
    created.online().await;
    created.shutdown().await;

    // The name is someone's now.
    let reason = Vireo::create(&server, &jid).refused().await;
    assert!(reason.contains("taken"), "{reason}");
    // The account signs in like any other.
    Vireo::sign_in(&server, &jid).online().await;
}

#[tokio::test]
#[ignore = "needs a test XMPP server"]
async fn reading_on_one_device_clears_the_others() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let laptop = Vireo::sign_in(&server, &alice_jid);
    laptop.online().await;
    let phone = Vireo::sign_in(&server, &alice_jid);
    phone.online().await;

    // A message from Bob is unread on both of Alice's devices; reading it
    // on the laptop clears it on the phone.
    bob.say(&alice_jid, "Lunch?");
    for device in [&laptop, &phone] {
        device
            .contact("Bob's message unread", &bob_jid, |c| c.unread == 1)
            .await;
    }
    laptop.open(&bob_jid);
    laptop.send(ConversationCommand::MarkRead(conversation(&bob_jid)));
    phone
        .contact("read on the laptop", &bob_jid, |c| c.unread == 0)
        .await;

    // The same in a room, whose archive names the messages.
    laptop.send(RoomCommand::CreateRoom {
        name: "Lunch club".into(),
        private: false,
        invite: vec![bob_jid.clone()],
        space: None,
    });
    let room = laptop
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c))
                if c.0.starts_with("lunch-club-") =>
            {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    laptop.send(ConversationCommand::CloseConversation(conversation(&room)));
    // The phone joins through the bookmark.
    phone.contact("the room", &room, |_| true).await;
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    bob.say(&room, "Pizza on Friday");
    for device in [&laptop, &phone] {
        device
            .contact("Bob's room message unread", &room, |c| c.unread == 1)
            .await;
    }
    laptop.open(&room);
    laptop.send(ConversationCommand::MarkRead(conversation(&room)));
    phone
        .contact("the room read on the laptop", &room, |c| c.unread == 0)
        .await;
}

#[tokio::test]
#[ignore = "needs a test XMPP server"]
async fn moderating_a_room() {
    use caelum_core::{Membership, OWNER_POWER};
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let carol_jid = server.register("carol").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let carol = Vireo::sign_in(&server, &carol_jid);
    carol.online().await;

    alice.send(RoomCommand::CreateRoom {
        name: "Book club".into(),
        private: false,
        invite: vec![bob_jid.clone(), carol_jid.clone()],
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c))
                if c.0.starts_with("book-club-") =>
            {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    for guest in [&bob, &carol] {
        guest
            .contact("the invitation", &room, |c| c.invite.is_some())
            .await;
        guest.send(ConversationCommand::AnswerInvite {
            conversation: conversation(&room),
            accept: true,
        });
        guest.expect("the room joined", ready(&room)).await;
    }
    alice.open(&room);
    alice.send(RoomCommand::ListMembers(conversation(&room)));
    let everyone = alice.members("all three", &room, |m| m.len() == 3).await;
    let occupant = |jid: &str| {
        let nick = jid.split('@').next().unwrap();
        everyone
            .iter()
            .find(|m| m.name.starts_with(nick))
            .unwrap_or_else(|| panic!("{jid} not in {everyone:?}"))
            .id
            .clone()
    };
    let (bob_id, carol_id) = (occupant(&bob_jid), occupant(&carol_jid));
    let power_of = |members: &[caelum_core::Member], id: &str| {
        members.iter().find(|m| m.id == id).map(|m| m.power)
    };
    // The user is listed by their own address.
    assert_eq!(power_of(&everyone, &alice_jid), Some(OWNER_POWER));
    assert_eq!(power_of(&everyone, &bob_id), Some(0));
    alice
        .details("Alice's rights", &room, |d| {
            d.room.as_ref().is_some_and(|r| r.own_power == OWNER_POWER)
        })
        .await;

    // Alice makes Bob a moderator, then an admin.
    for level in [50, 100] {
        alice.send(RoomCommand::SetPowerLevel {
            conversation: conversation(&room),
            user: bob_id.clone(),
            level,
        });
        alice
            .members("Bob's new rank", &room, |m| {
                power_of(m, &bob_id) == Some(level)
            })
            .await;
    }
    bob.open(&room);
    bob.details("Bob's rights", &room, |d| {
        d.room.as_ref().is_some_and(|r| r.own_power == 100)
    })
    .await;

    // Bob removes Carol, who is told why, and may come back.
    bob.send(RoomCommand::Kick {
        conversation: conversation(&room),
        user: carol_id.clone(),
        reason: Some("Off topic".into()),
    });
    let notice = carol.error("removal").await;
    assert!(
        notice.contains("removed") && notice.contains("Off topic"),
        "{notice}"
    );
    carol.send(RoomCommand::Join(room.clone()));
    carol.expect("back in the room", ready(&room)).await;
    alice
        .members("Carol back", &room, |m| power_of(m, &carol_id).is_some())
        .await;

    // Alice bans her, and lists her as banned until she lets her back.
    alice.send(RoomCommand::Ban {
        conversation: conversation(&room),
        user: carol_id.clone(),
        reason: None,
    });
    let notice = carol.error("ban").await;
    assert!(notice.contains("banned"), "{notice}");
    alice
        .members("Carol banned", &room, |m| {
            m.iter()
                .any(|m| m.id == carol_jid && m.membership == Membership::Banned)
        })
        .await;
    alice.send(RoomCommand::Unban {
        conversation: conversation(&room),
        user: carol_jid.clone(),
    });
    alice
        .members("Carol let back", &room, |m| {
            !m.iter().any(|m| m.membership == Membership::Banned)
        })
        .await;
    carol.send(RoomCommand::Join(room.clone()));
    carol.expect("back again", ready(&room)).await;
}

/// In a private room everyone sees who read how far; reactions follow the
/// person, not the nickname.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn readers_and_reactions_in_a_room() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let room = server
        .private_room("Readers", &alice_jid, &[&bob_jid])
        .await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    // Alice first, as Bob's keys are published by now.
    for (who, other) in [(&alice, &bob_jid), (&bob, &alice_jid)] {
        who.send(RoomCommand::Join(room.clone()));
        who.expect("the room joined", ready(&room)).await;
        who.open(&room);
        // By then the room is known to be private.
        who.security("encryption", &room, |s| {
            s.enabled && !Vireo::devices(s, other).is_empty()
        })
        .await;
    }
    alice.say(&room, "Who has read this?");
    let sent = alice
        .message("the reflection", &room, |m| {
            m.own && m.state == MessageState::Sent
        })
        .await;
    assert!(sent.read_by.is_empty());
    let got = bob
        .message("Alice's message", &room, |m| m.body == "Who has read this?")
        .await;
    bob.send(ConversationCommand::MarkRead(conversation(&room)));
    let bob_nick = bob_jid.split('@').next().unwrap().to_owned();
    alice
        .message("Bob reading it", &room, |m| {
            m.id == sent.id && m.read_by.iter().any(|r| r.name == bob_nick)
        })
        .await;

    // Bob answers, which moves him past it.
    bob.say(&room, "Me");
    alice
        .message("Bob gone from it", &room, |m| {
            m.id == sent.id && m.read_by.is_empty()
        })
        .await;

    // Bob reacts, takes another nickname, and takes the reaction back.
    let react = || {
        bob.send(MessageCommand::ToggleReaction {
            conversation: conversation(&room),
            message_id: got.id.clone(),
            key: "👍".into(),
        })
    };
    react();
    alice
        .message("the reaction", &room, |m| {
            m.id == sent.id && m.reactions.len() == 1
        })
        .await;
    bob.send(RoomCommand::SetNickname {
        conversation: conversation(&room),
        nickname: "Robert".into(),
    });
    bob.details("the new nickname", &room, |d| {
        d.nickname.as_deref() == Some("Robert")
    })
    .await;
    react();
    alice
        .message("the reaction gone", &room, |m| {
            m.id == sent.id && m.reactions.is_empty()
        })
        .await;
}

/// Someone who may only read asks to write; then the owner closes the room.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn asking_to_write_and_closing_a_room() {
    use caelum_core::{Membership, Voice};
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;
    alice.send(RoomCommand::CreateRoom {
        name: "Lecture".into(),
        private: false,
        invite: Vec::new(),
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) => Some(c.0.clone()),
            _ => None,
        })
        .await;
    alice.open(&room);
    alice
        .details("Alice's rights", &room, |d| {
            d.can_destroy && d.can_configure
        })
        .await;
    alice.send(RoomCommand::SaveSettingsForm {
        conversation: conversation(&room),
        changes: vec![
            ("muc#roomconfig_moderatedroom".into(), vec!["1".into()]),
            ("members_by_default".into(), vec!["0".into()]),
        ],
    });
    alice
        .expect("the room moderated", |e| match e {
            BackendEvent::Room(RoomEvent::SettingsSaved { result, .. }) => {
                assert_eq!(*result, Ok(()));
                Some(())
            }
            _ => None,
        })
        .await;

    bob.send(RoomCommand::Join(room.clone()));
    bob.expect("the room joined", ready(&room)).await;
    bob.open(&room);
    let bob_details = bob
        .details("only reading", &room, |d| d.voice == Voice::Missing)
        .await;
    assert!(!bob_details.can_destroy);
    bob.send(RoomCommand::AskToWrite(conversation(&room)));
    bob.details("asked", &room, |d| d.voice == Voice::Asked)
        .await;
    let members = alice
        .members("Bob asking", &room, |m| {
            m.iter().any(|m| m.membership == Membership::AsksToWrite)
        })
        .await;
    alice.send(RoomCommand::AnswerAskToWrite {
        conversation: conversation(&room),
        user: members[0].id.clone(),
        allow: true,
    });
    bob.details("leave to write", &room, |d| d.voice == Voice::Granted)
        .await;
    alice
        .members("nobody asking", &room, |m| {
            m.len() == 2 && m.iter().all(|m| m.membership == Membership::Joined)
        })
        .await;
    bob.say(&room, "Thank you");
    alice
        .message("Bob's message", &room, |m| m.body == "Thank you")
        .await;

    // Taken away and given back without his asking.
    for voice in [false, true] {
        alice.send(RoomCommand::SetVoice {
            conversation: conversation(&room),
            user: members[0].id.clone(),
            voice,
        });
        let expected = if voice {
            Voice::Granted
        } else {
            Voice::Missing
        };
        bob.details("the change", &room, |d| d.voice == expected)
            .await;
        alice
            .members("Bob's rights", &room, |m| {
                m.len() == 2 && m.iter().any(|m| m.only_reads) != voice
            })
            .await;
    }

    alice.send(RoomCommand::DestroyRoom(conversation(&room)));
    alice.expect("the room gone", removed(&room)).await;
    let notice = bob.error("the room closed").await;
    assert!(
        notice.contains("Lecture") && notice.contains("closed"),
        "{notice}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn browsing_public_rooms() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;

    // A word only these rooms have, as the server keeps earlier runs' rooms.
    let tag = alice_jid
        .split('@')
        .next()
        .unwrap()
        .trim_start_matches("alice");
    let mut rooms = Vec::new();
    for (name, private) in [
        (format!("Chess {tag}"), false),
        (format!("Secret {tag}"), true),
    ] {
        alice.send(RoomCommand::CreateRoom {
            name: name.clone(),
            private,
            invite: Vec::new(),
            space: None,
        });
        let slug = name.to_lowercase().replace(' ', "-");
        let room = alice
            .expect("the room created", |e| match e {
                BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0.starts_with(&slug) => {
                    Some(c.0.clone())
                }
                _ => None,
            })
            .await;
        rooms.push(room);
    }
    let public = rooms[0].clone();

    let listed = |server_name: Option<String>, query: &str| {
        let query = query.to_owned();
        bob.send(RoomCommand::ListPublicRooms {
            server: server_name.clone(),
            query: query.clone(),
            more: false,
        });
        let bob = &bob;
        async move {
            bob.expect("the public rooms", |e| match e {
                BackendEvent::Room(RoomEvent::PublicRooms {
                    server: s,
                    query: q,
                    rooms,
                    error,
                    ..
                }) if *s == server_name && *q == query => {
                    assert_eq!(*error, None);
                    Some(rooms.clone())
                }
                _ => None,
            })
            .await
        }
    };

    // The account's own service, searched by a word of the name.
    let found = listed(None, tag).await;
    assert_eq!(found.len(), 1, "{found:?}");
    let chess = &found[0];
    assert_eq!(chess.id.0, public);
    assert_eq!(chess.name, format!("Chess {tag}"));
    assert_eq!(chess.members, 1);
    assert!(!chess.joined);
    // ejabberd shows no subject, and the room has no description.
    assert_eq!(chess.topic, None);
    // Through the server's domain rather than the service's address, and
    // by part of the room's address; the private room is not listed.
    let found = listed(Some(server.domain.clone()), &format!("secret-{tag}")).await;
    assert!(found.is_empty(), "{found:?}");
    let found = listed(Some(server.domain.clone()), &format!("chess-{tag}")).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].id.0, public);
    // A server without a group chat service.
    bob.send(RoomCommand::ListPublicRooms {
        server: Some("nowhere.invalid".into()),
        query: String::new(),
        more: false,
    });
    bob.expect("no service", |e| match e {
        BackendEvent::Room(RoomEvent::PublicRooms { error: Some(_), .. }) => Some(()),
        _ => None,
    })
    .await;

    // A room found joins.
    bob.send(RoomCommand::Join(public.clone()));
    bob.expect("the room joined", ready(&public)).await;
    let found = listed(None, tag).await;
    assert!(found[0].joined);
    assert_eq!(found[0].members, 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn moderating_messages() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;

    alice.send(RoomCommand::CreateRoom {
        name: "Market".into(),
        private: false,
        invite: vec![bob_jid.clone()],
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0.starts_with("market-") => {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    alice.open(&room);
    bob.open(&room);
    // The owner may delete others' messages, and Bob may not.
    alice
        .details("Alice's rights", &room, |d| {
            d.room.as_ref().is_some_and(|r| r.can_delete_others())
        })
        .await;
    bob.details("Bob's rights", &room, |d| {
        d.room.as_ref().is_some_and(|r| !r.can_delete_others())
    })
    .await;

    bob.say(&room, "Cheap watches!");
    let spam = alice
        .message("Bob's message", &room, |m| m.body == "Cheap watches!")
        .await;
    alice.say(&room, "Welcome");
    let welcome = bob
        .message("Alice's message", &room, |m| m.body == "Welcome")
        .await;

    bob.send(MessageCommand::DeleteMessage {
        conversation: conversation(&room),
        message_id: welcome.id.clone(),
    });
    let refused = bob.error("deleting Alice's message").await;
    assert!(refused.contains("moderators"), "{refused}");

    alice.send(MessageCommand::DeleteMessage {
        conversation: conversation(&room),
        message_id: spam.id.clone(),
    });
    for who in [&alice, &bob] {
        let removed = who
            .message("the message removed", &room, |m| {
                m.kind == caelum_core::MessageKind::Redacted
            })
            .await;
        assert_eq!(removed.body, "Removed by a moderator");
        assert_ne!(removed.id, welcome.id);
        if who.jid == alice_jid {
            assert_eq!(removed.id, spam.id);
        }
    }

    // A file with a caption goes with the link that followed it.
    let path = bob.dir.path().join("watches.txt");
    std::fs::write(&path, "tick").unwrap();
    bob.send(MessageCommand::SendFile {
        conversation: conversation(&room),
        path,
        caption: "Our watches".into(),
        reply_to: None,
        mentions: Vec::new(),
        thread: None,
    });
    let advert = bob
        .message("Bob's file", &room, |m| {
            m.attachment.is_some() && m.state == MessageState::Sent
        })
        .await;
    assert_eq!(advert.body, "Our watches");
    bob.say(&room, "That is all");
    let shown = shown_until(&alice, &room, "That is all").await;
    let files: Vec<&Message> = shown.values().filter(|m| m.attachment.is_some()).collect();
    let [file] = files[..] else {
        panic!("{files:?}");
    };
    alice.send(MessageCommand::DeleteMessage {
        conversation: conversation(&room),
        message_id: file.id.clone(),
    });
    bob.message("the file removed", &room, |m| {
        m.id == advert.id && m.kind == MessageKind::Redacted
    })
    .await;
    // The room's archive has it removed too.
    let laptop = Vireo::sign_in(&server, &alice_jid);
    laptop.online().await;
    laptop.send(RoomCommand::Join(room.clone()));
    laptop.expect("the room joined", ready(&room)).await;
    laptop.open(&room);
    // ejabberd drops it from the archive; others keep a tombstone, shown
    // as a removed message.
    let mut welcomed = false;
    laptop
        .expect("the room's history", |e| match e {
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation,
                messages,
            })
            | BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) if conversation.0 == room => {
                assert!(
                    !messages
                        .iter()
                        .any(|m| m.body.contains("watches") || m.attachment.is_some()),
                    "{messages:?}"
                );
                welcomed |= messages.iter().any(|m| m.body == "Welcome");
                None
            }
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(c)) if c.0 == room => Some(()),
            _ => None,
        })
        .await;
    assert!(welcomed);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn changing_nicknames() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;

    alice.send(RoomCommand::CreateRoom {
        name: "Porch".into(),
        private: false,
        invite: vec![bob_jid.clone()],
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0.starts_with("porch-") => {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    alice.open(&room);
    bob.open(&room);
    let alice_nick = alice_jid.split('@').next().unwrap().to_owned();
    let bob_nick = bob_jid.split('@').next().unwrap().to_owned();
    bob.details("Bob's nickname", &room, |d| {
        d.nickname.as_deref() == Some(bob_nick.as_str())
    })
    .await;

    bob.say(&room, "helo");
    let typo = bob
        .message("Bob's message, sent", &room, |m| {
            m.own && m.body == "helo" && m.state == MessageState::Sent
        })
        .await;
    alice
        .message("Bob's message", &room, |m| m.body == "helo")
        .await;

    // Someone else's nickname is refused.
    bob.send(RoomCommand::SetNickname {
        conversation: conversation(&room),
        nickname: alice_nick.clone(),
    });
    let refused = bob.error("taking Alice's nickname").await;
    assert!(
        refused.contains("someone there has that nickname"),
        "{refused}"
    );

    bob.send(RoomCommand::SetNickname {
        conversation: conversation(&room),
        nickname: "Robert".into(),
    });
    bob.details("the new nickname", &room, |d| {
        d.nickname.as_deref() == Some("Robert")
    })
    .await;
    alice.send(RoomCommand::ListMembers(conversation(&room)));
    alice
        .members("Bob renamed", &room, |m| {
            m.iter().any(|m| m.name == "Robert") && !m.iter().any(|m| m.name == bob_nick)
        })
        .await;

    // His messages go by the new name, and the one from before is still
    // his to correct: the room knows him by his occupant id.
    bob.say(&room, "Call me Robert");
    let renamed = alice
        .message("Robert's message", &room, |m| m.body == "Call me Robert")
        .await;
    assert_eq!(renamed.sender_name, "Robert");
    bob.send(MessageCommand::EditMessage {
        conversation: conversation(&room),
        message_id: typo.id.clone(),
        body: "hello".into(),
    });
    alice
        .message("the correction", &room, |m| m.body == "hello" && m.edited)
        .await;

    // Another device of Bob's, reading the room's archive, knows his
    // messages under either nickname as his: whichever it goes by, one
    // of them is known by his occupant id alone.
    let tablet = Vireo::sign_in(&server, &bob_jid);
    tablet.online().await;
    tablet.send(RoomCommand::Join(room.clone()));
    tablet.expect("the room joined", ready(&room)).await;
    tablet.open(&room);
    let (mut before, mut after) = (None, None);
    tablet
        .message("Bob's messages", &room, |m| {
            match m.body.as_str() {
                "hello" => before = Some(m.own),
                "Call me Robert" => after = Some(m.own),
                _ => {}
            }
            before.is_some() && after.is_some()
        })
        .await;
    assert_eq!((before, after), (Some(true), Some(true)));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn private_messages_in_a_room() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let bob = Vireo::sign_in(&server, &bob_jid);
    bob.online().await;

    alice.send(RoomCommand::CreateRoom {
        name: "Lobby".into(),
        private: false,
        invite: vec![bob_jid.clone()],
        space: None,
    });
    let room = alice
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0.starts_with("lobby-") => {
                Some(c.0.clone())
            }
            _ => None,
        })
        .await;
    bob.contact("the invitation", &room, |c| c.invite.is_some())
        .await;
    bob.send(ConversationCommand::AnswerInvite {
        conversation: conversation(&room),
        accept: true,
    });
    bob.expect("the room joined", ready(&room)).await;
    let alice_nick = alice_jid.split('@').next().unwrap().to_owned();
    let bob_nick = bob_jid.split('@').next().unwrap().to_owned();

    // From the members list: the occupant's address in the room.
    let to_alice = |bob: &Vireo| {
        bob.send(AccountCommand::AddContact(format!("{room}/{alice_nick}")));
    };
    to_alice(&bob);
    let chat = bob
        .expect("the private chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0 != room => Some(c.0.clone()),
            _ => None,
        })
        .await;
    // Named after the room once its name is known; not a contact to add.
    let named = bob
        .contact("its name", &chat, |c| {
            c.name == format!("{alice_nick} (Lobby)")
        })
        .await;
    assert_eq!(named.contact, None);
    bob.open(&chat);
    bob.say(&chat, "psst");
    bob.message("sent", &chat, |m| {
        m.own && m.body == "psst" && m.state == MessageState::Sent
    })
    .await;

    // Alice gets it apart from the room, in a chat of her own with Bob's
    // occupant address, and answers.
    let with_bob = alice
        .expect("the private chat listed", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationUpserted(c))
                if c.name == format!("{bob_nick} (Lobby)") && c.unread == 1 =>
            {
                assert_eq!(c.last_message.as_deref(), Some("psst"));
                Some(c.id.0.clone())
            }
            _ => None,
        })
        .await;
    assert_ne!(with_bob, room);
    alice.open(&with_bob);
    let heard = alice
        .message("the private message", &with_bob, |m| m.body == "psst")
        .await;
    assert_eq!(heard.sender_name, bob_nick);
    assert!(!heard.own);
    alice.say(&with_bob, "what?");
    bob.message("the answer", &chat, |m| m.body == "what?" && !m.own)
        .await;

    // Another device of Bob's reads the chat from his archive.
    let tablet = Vireo::sign_in(&server, &bob_jid);
    tablet.online().await;
    tablet.send(RoomCommand::Join(room.clone()));
    tablet.expect("the room joined", ready(&room)).await;
    to_alice(&tablet);
    tablet
        .expect("the private chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) if c.0 == chat => Some(()),
            _ => None,
        })
        .await;
    tablet.open(&chat);
    let (mut asked, mut answered) = (false, false);
    tablet
        .message("the archived chat", &chat, |m| {
            asked |= m.own && m.body == "psst";
            answered |= !m.own && m.body == "what?";
            asked && answered
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server"]
async fn room_settings_and_notifications_follow_the_user() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let laptop = Vireo::sign_in(&server, &alice_jid);
    laptop.online().await;
    laptop.send(RoomCommand::CreateRoom {
        name: "Workshop".into(),
        private: false,
        invite: Vec::new(),
        space: None,
    });
    let room = laptop
        .expect("the room created", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(c)) => Some(c.0.clone()),
            _ => None,
        })
        .await;
    let phone = Vireo::sign_in(&server, &alice_jid);
    phone
        .contact("the room on the phone", &room, |_| true)
        .await;

    // What notifies the user is the same on both devices.
    for (from, to, level) in [
        (&laptop, &phone, NotifyLevel::Off),
        (&phone, &laptop, NotifyLevel::All),
        (&laptop, &phone, NotifyLevel::Default),
        (&laptop, &phone, NotifyLevel::Mentions),
    ] {
        from.set_notify(&room, level);
        to.contact("the level set on the other device", &room, |c| {
            c.notify == level
        })
        .await;
    }
    // Also what changed while a device was away.
    let (phone_jid, phone_id, phone_dir) = phone.shutdown().await;
    laptop.set_notify(&room, NotifyLevel::Off);
    laptop
        .contact("silenced", &room, |c| c.notify == NotifyLevel::Off)
        .await;

    // The owner changes the room through its own form: a password, which
    // the user's other device joins with.
    laptop.open(&room);
    laptop
        .details("an owner's rights", &room, |d| d.can_configure)
        .await;
    let form = async |what: &str| -> SettingsForm {
        laptop.send(RoomCommand::FetchSettingsForm(conversation(&room)));
        laptop
            .expect(what, |e| match e {
                BackendEvent::Room(RoomEvent::SettingsForm {
                    conversation,
                    result,
                }) if conversation.0 == room => Some(result.clone().unwrap()),
                _ => None,
            })
            .await
    };
    let input = |form: &SettingsForm, name: &str| {
        form.fields
            .iter()
            .find(|f| f.name == format!("muc#roomconfig_{name}"))
            .unwrap_or_else(|| panic!("no {name} in {form:?}"))
            .input
            .clone()
    };
    let before = form("the room's settings").await;
    assert_eq!(
        input(&before, "passwordprotectedroom"),
        SettingsInput::Switch(false)
    );
    let set = |name: &str, value: &str| {
        let name = format!("muc#roomconfig_{name}");
        (name, vec![value.to_owned()])
    };
    laptop.send(RoomCommand::SaveSettingsForm {
        conversation: conversation(&room),
        changes: vec![
            set("passwordprotectedroom", "1"),
            set("roomsecret", "sesame"),
            set("roomname", "Workshop two"),
        ],
    });
    laptop
        .expect("the settings saved", |e| match e {
            BackendEvent::Room(RoomEvent::SettingsSaved { result, .. }) => Some(result.clone()),
            _ => None,
        })
        .await
        .unwrap();
    laptop
        .contact("the new name", &room, |c| c.name == "Workshop two")
        .await;
    let after = form("the changed settings").await;
    assert_eq!(
        input(&after, "roomsecret"),
        SettingsInput::Secret("sesame".into())
    );
    assert_eq!(
        input(&after, "persistentroom"),
        input(&before, "persistentroom")
    );

    let phone = Vireo::start(&phone_jid, phone_id, StartMode::Restore, phone_dir);
    phone
        .contact("silenced while away", &room, |c| {
            c.notify == NotifyLevel::Off
        })
        .await;
    // A device that never saw the room joins it from the bookmark alone.
    let tablet = Vireo::sign_in(&server, &alice_jid);
    tablet
        .contact("the room behind its password", &room, |c| {
            c.name == "Workshop two" && c.notify == NotifyLevel::Off
        })
        .await;
    tablet.open(&room);
    tablet
        .details("joined with the password", &room, |d| d.nickname.is_some())
        .await;
    for device in [laptop, phone, tablet] {
        device.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn a_contacts_notification_level_follows_the_user() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let here = Vireo::sign_in(&server, &alice_jid);
    here.online().await;
    let there = Vireo::sign_in(&server, &alice_jid);
    there.online().await;
    // Until the contacts are there, a change shows with them.
    for device in [&here, &there] {
        device.contact("Bob", &bob_jid, |_| true).await;
    }
    let is = |level: NotifyLevel| {
        let bob = bob_jid.clone();
        move |e: &BackendEvent| match e {
            BackendEvent::Room(RoomEvent::ConversationUpserted(c))
                if c.id.0 == bob && c.notify == level =>
            {
                Some(())
            }
            _ => None,
        }
    };
    let set = |level| ConversationCommand::SetNotify {
        conversation: conversation(&bob_jid),
        level,
    };
    here.send(set(NotifyLevel::Off));
    there.expect("Bob muted", is(NotifyLevel::Off)).await;
    there.send(set(NotifyLevel::Default));
    here.expect("Bob muted here", is(NotifyLevel::Off)).await;
    here.expect("Bob back to normal", is(NotifyLevel::Default))
        .await;

    // On a device that was away, and one that is new. It first hears that
    // its own change was saved: one that was not wins once it is back.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (jid, id, dir) = there.shutdown().await;
    here.send(set(NotifyLevel::Mentions));
    here.expect("the level here", is(NotifyLevel::Mentions))
        .await;
    let there = Vireo::start(&jid, id, StartMode::Restore, dir);
    there.expect("missed", is(NotifyLevel::Mentions)).await;
    let new = Vireo::sign_in(&server, &alice_jid);
    new.expect("the level", is(NotifyLevel::Mentions)).await;
}

/// Answering messages in threads, in a direct chat and in a room, both
/// encrypted.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server; see the module docs"]
async fn threads_start_at_a_message_and_stay_together() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let room = server
        .private_room("Threads", &alice_jid, &[&bob_jid])
        .await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    let bob = Vireo::sign_in(&server, &bob_jid);
    alice.online().await;
    bob.online().await;
    alice.open(&bob_jid);
    bob.open(&alice_jid);
    for (who, other) in [(&alice, &bob_jid), (&bob, &alice_jid)] {
        who.security("encryption", other, |s| s.available && s.enabled)
            .await;
        who.send(RoomCommand::Join(room.clone()));
        who.expect("the room joined", ready(&room)).await;
        who.open(&room);
        who.security("the room's encryption", &room, |s| {
            s.enabled && !Vireo::devices(s, other).is_empty()
        })
        .await;
    }
    let open_thread = |who: &Vireo, chat: &str, root: &str| {
        who.send(ThreadCommand::OpenThread {
            conversation: conversation(chat),
            root: root.into(),
        });
        who.send(ThreadCommand::LoadOlderInThread(conversation(chat)));
    };
    let answer = |who: &Vireo, chat: &str, root: &str, body: &str| {
        who.send(MessageCommand::SendText {
            conversation: conversation(chat),
            body: body.into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: Some(root.into()),
        });
    };
    let thread = async |who: &Vireo, chat: &str, last: &str| {
        who.expect("the thread", |e| match e {
            BackendEvent::Timeline(TimelineEvent::ThreadReset {
                conversation: c,
                messages,
                ..
            }) if c.0 == chat && messages.last().is_some_and(|m| m.body == last) => {
                Some(messages.iter().map(|m| m.body.clone()).collect::<Vec<_>>())
            }
            _ => None,
        })
        .await
    };
    let whole = ["Lunch?", "Where?", "Here", "Good"];
    for (to_alice, to_bob) in [(&bob_jid, &alice_jid), (&room, &room)] {
        alice.say(to_alice, "Lunch?");
        alice.say(to_alice, "And the weather?");
        let question = bob
            .message("the question", to_bob, |m| m.body == "Lunch?")
            .await;
        bob.message("the other one", to_bob, |m| m.body == "And the weather?")
            .await;
        open_thread(&bob, to_bob, &question.id);
        assert_eq!(thread(&bob, to_bob, "Lunch?").await, ["Lunch?"]);
        answer(&bob, to_bob, &question.id, "Where?");
        let sent = alice
            .message("the question's thread", to_alice, |m| m.thread.is_some())
            .await;
        assert_eq!((sent.body.as_str(), sent.own), ("Lunch?", true));
        assert_eq!(sent.thread.as_ref().unwrap().replies, 1);
        assert_eq!(thread(&bob, to_bob, "Where?").await, whole[..2]);

        open_thread(&alice, to_alice, &sent.id);
        assert_eq!(thread(&alice, to_alice, "Where?").await, whole[..2]);
        answer(&alice, to_alice, &sent.id, "Here");
        assert_eq!(thread(&bob, to_bob, "Here").await, whole[..3]);
        answer(&bob, to_bob, &question.id, "Good");
        assert_eq!(thread(&alice, to_alice, "Good").await, whole);
    }

    // Bob stops following one, and hears of what is new in it no more; it is
    // marked as having something new.
    bob.send(ConversationCommand::CloseConversation(conversation(
        &alice_jid,
    )));
    alice.say(&bob_jid, "Outside");
    bob.notification("a message outside the thread", &alice_jid)
        .await;
    let root = bob.first_thread(&alice_jid, 3).await.root;
    bob.send(ThreadCommand::FollowThread {
        conversation: conversation(&alice_jid),
        root: root.clone(),
        follow: false,
    });
    let followed = |e: &BackendEvent| match e {
        BackendEvent::Timeline(TimelineEvent::ThreadFollowed {
            root: r, followed, ..
        }) if *r == root => Some(*followed),
        _ => None,
    };
    while bob.expect("no longer followed", followed).await {}
    let mine = alice.first_thread(&bob_jid, 3).await.root;
    answer(&alice, &bob_jid, &mine, "Quietly");
    bob.quietly("a reply in the thread", &alice_jid, "Quietly")
        .await;
    bob.expect("something new in a thread", |e| match e {
        BackendEvent::Timeline(TimelineEvent::UnreadThreads {
            conversation: c,
            any,
        }) => (c.0 == alice_jid && *any).then_some(()),
        _ => None,
    })
    .await;
    let entry = bob.first_thread(&alice_jid, 4).await;
    assert_eq!((entry.unread, entry.summary.replies), (1, 4));

    // This device knows the threads before any history is loaded, and that
    // Bob does not follow the one.
    let bob = bob.restart().await;
    let entry = bob.first_thread(&alice_jid, 4).await;
    assert_eq!((entry.body.as_str(), entry.summary.replies), ("Lunch?", 4));
    open_thread(&bob, &alice_jid, &entry.root);
    assert_eq!(
        thread(&bob, &alice_jid, "Quietly").await,
        ["Lunch?", "Where?", "Here", "Good", "Quietly"]
    );
    bob.send(ThreadCommand::CloseThread(conversation(&alice_jid)));
    answer(&alice, &bob_jid, &mine, "Still quiet");
    bob.quietly("another reply", &alice_jid, "Still quiet")
        .await;

    // With the archive too, the threads are as they were.
    let bob = bob.restart().await;
    bob.expect("the room", |e| match e {
        BackendEvent::Room(RoomEvent::ConversationUpserted(c)) => {
            (c.id.0 == room && c.encrypted).then_some(())
        }
        _ => None,
    })
    .await;
    let quiet = ["Lunch?", "Where?", "Here", "Good", "Quietly", "Still quiet"];
    for (chat, whole) in [(&alice_jid, &quiet[..]), (&room, &whole[..])] {
        bob.open(chat);
        bob.send(ThreadCommand::ListThreads {
            conversation: conversation(chat),
            more: false,
        });
        let entries = bob
            .expect("the threads", |e| match e {
                BackendEvent::Timeline(TimelineEvent::ThreadList {
                    conversation: c,
                    entries,
                    ..
                }) if c.0 == *chat && !entries.is_empty() => Some(entries.clone()),
                _ => None,
            })
            .await;
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].body, "Lunch?");
        assert_eq!(entries[0].summary.replies as usize, whole.len() - 1);
        open_thread(&bob, chat, &entries[0].root);
        assert_eq!(thread(&bob, chat, whole[whole.len() - 1]).await, whole);
        bob.expect("all of the thread", |e| match e {
            BackendEvent::Timeline(TimelineEvent::ThreadExhausted {
                conversation: c, ..
            }) => (c.0 == *chat).then_some(()),
            _ => None,
        })
        .await;
    }
}

/// A client that speaks plain XML over BOSH (XEP-0206), as another client of
/// the user would, for what Vireo itself never says or shows.
struct Raw {
    http: reqwest::Client,
    url: String,
    rid: u64,
    sid: String,
}

impl Raw {
    async fn sign_in(server: &Server, jid: &str) -> Self {
        use base64::Engine as _;
        let (user, domain) = jid.split_once('@').unwrap();
        let mut raw = Self {
            http: reqwest::Client::new(),
            url: server.api.replace("/api", "/bosh"),
            rid: 1000,
            sid: String::new(),
        };
        let opened = raw
            .post(
                &format!(
                    "to='{domain}' ver='1.6' wait='5' hold='1' xmpp:version='1.0' \
                     xmlns:xmpp='urn:xmpp:xbosh'"
                ),
                "",
            )
            .await;
        raw.sid = attribute(&opened, "sid").expect("a BOSH session");
        let plain =
            base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{PASSWORD}"));
        raw.ask(
            &format!(
                "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{plain}</auth>"
            ),
            "<success",
        )
        .await;
        raw.post(
            &format!("to='{domain}' xmpp:restart='true' xmlns:xmpp='urn:xmpp:xbosh'"),
            "",
        )
        .await;
        raw.ask(
            "<iq xmlns='jabber:client' type='set' id='bind'>\
             <bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></iq>",
            "<jid>",
        )
        .await;
        raw
    }

    async fn post(&mut self, attributes: &str, content: &str) -> String {
        self.rid += 1;
        let sid = match self.sid.as_str() {
            "" => String::new(),
            sid => format!("sid='{sid}'"),
        };
        let body = format!(
            "<body xmlns='http://jabber.org/protocol/httpbind' rid='{}' {sid} {attributes}>\
             {content}</body>",
            self.rid
        );
        let request = self
            .http
            .post(&self.url)
            .header("content-type", "text/xml; charset=utf-8")
            .body(body);
        request.send().await.unwrap().text().await.unwrap()
    }

    /// Sends `stanza` and waits until what came back has `answer` in it.
    async fn ask(&mut self, stanza: &str, answer: &str) -> String {
        let mut came = self.post("", stanza).await;
        for _ in 0..10 {
            if came.contains(answer) {
                return came;
            }
            assert!(!came.contains("type='terminate'"), "{came}");
            came += &self.post("", "").await;
        }
        panic!("no {answer} in {came}");
    }

    /// Asks the user's own account, and returns the answer.
    async fn iq(&mut self, kind: &str, payload: &str) -> String {
        let id = format!("raw{}", self.rid);
        self.ask(
            &format!("<iq xmlns='jabber:client' type='{kind}' id='{id}'>{payload}</iq>"),
            &format!("id='{id}'"),
        )
        .await
    }

    /// Asks until the answer is one `want` accepts.
    async fn until(&mut self, what: &str, payload: &str, want: impl Fn(&str) -> bool) -> String {
        for _ in 0..60 {
            let answer = self.iq("get", payload).await;
            if want(&answer) {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("{what}: {}", self.iq("get", payload).await);
    }
}

const LEGACY_PEP: &str = "<pubsub xmlns='http://jabber.org/protocol/pubsub'>\
    <items node='storage:bookmarks'/></pubsub>";
const VCARD: &str = "<vCard xmlns='vcard-temp'/>";

/// On a server that converts nothing, Vireo keeps the vCard's picture and
/// the older list of bookmarks itself, for clients that know only those.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server"]
async fn older_clients_see_the_picture_and_the_rooms() {
    let mut server = server();
    server.domain = "plain.localhost".into();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let mut older = Raw::sign_in(&server, &alice_jid).await;
    older
        .iq(
            "set",
            "<vCard xmlns='vcard-temp'><FN>Alice Liddell</FN></vCard>",
        )
        .await;
    older
        .iq(
            "set",
            "<pubsub xmlns='http://jabber.org/protocol/pubsub'>\
             <publish node='storage:bookmarks'><item id='current'>\
             <storage xmlns='storage:bookmarks'>\
             <conference jid='quiet@conference.plain.localhost' name='Quiet'/>\
             </storage></item></publish><publish-options>\
             <x xmlns='jabber:x:data' type='submit'><field var='FORM_TYPE' type='hidden'>\
             <value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
             <field var='pubsub#access_model'><value>whitelist</value></field>\
             </x></publish-options></pubsub>",
        )
        .await;
    let mut contact = Raw::sign_in(&server, &bob_jid).await;
    contact.post("", "<presence xmlns='jabber:client'/>").await;

    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let png = alice.dir.path().join("me.png");
    std::fs::write(&png, pixel_png()).unwrap();
    alice.send(AccountCommand::SetOwnAvatar(Some(png)));
    let hash = alice
        .expect("her own picture", |e| match e {
            BackendEvent::Account(AccountEvent::OwnAvatar(Some(hash))) => Some(hash.clone()),
            _ => None,
        })
        .await;
    let vcard = older
        .until("the picture in the vCard", VCARD, |a| a.contains("BINVAL"))
        .await;
    assert!(vcard.contains("Alice Liddell"), "{vcard}");
    contact.ask("", &format!("<photo>{hash}</photo>")).await;

    let room = "tea@conference.plain.localhost".to_owned();
    alice.send(RoomCommand::Join(room.clone()));
    alice.expect("the room joined", ready(&room)).await;
    let list = older
        .until("the room in the list", LEGACY_PEP, |a| a.contains(&room))
        .await;
    assert!(list.contains("quiet@") && list.contains("Quiet"), "{list}");
    assert!(list.contains("autojoin='true'"), "{list}");

    alice.send(ConversationCommand::LeaveConversation(conversation(&room)));
    alice.expect("the room left", removed(&room)).await;
    let list = older
        .until("the room gone from the list", LEGACY_PEP, |a| {
            !a.contains(&room)
        })
        .await;
    assert!(list.contains("quiet@"), "{list}");

    alice.send(AccountCommand::SetOwnAvatar(None));
    let vcard = older
        .until("no picture in the vCard", VCARD, |a| !a.contains("BINVAL"))
        .await;
    assert!(vcard.contains("Alice Liddell"), "{vcard}");
    contact.ask("", "<photo/>").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a test XMPP server"]
async fn messages_encrypted_in_another_way_say_so() {
    let server = server();
    let alice_jid = server.register("alice").await;
    let bob_jid = server.register("bob").await;
    server.befriend(&alice_jid, &bob_jid).await;
    let alice = Vireo::sign_in(&server, &alice_jid);
    alice.online().await;
    let mut bob = Raw::sign_in(&server, &bob_jid).await;
    bob.post(
        "",
        &format!(
            "<message xmlns='jabber:client' type='chat' id='pgp' to='{alice_jid}'>\
             <body>I sent you an OpenPGP encrypted message.</body>\
             <encryption xmlns='urn:xmpp:eme:0' namespace='jabber:x:encrypted'/>\
             <x xmlns='jabber:x:encrypted'>hQEM</x></message>"
        ),
    )
    .await;
    let message = alice.message("the message", &bob_jid, |m| !m.own).await;
    assert_eq!(message.kind, caelum_core::MessageKind::Undecryptable);
    assert_eq!(
        message.body,
        "Encrypted with OpenPGP, which Vireo cannot read."
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an XMPP server"]
async fn two_people_call_each_other() {
    let server = server();
    let (ann, bob) = (server.register("ann").await, server.register("bob").await);
    server.befriend(&ann, &bob).await;
    // Bob's other device rings as well.
    let devices = [&ann, &bob, &bob].map(|jid| Vireo::sign_in(&server, jid));
    for device in &devices {
        device
            .expect("the contact", |e| match e {
                BackendEvent::Room(RoomEvent::ConversationsReset(list)) if !list.is_empty() => {
                    Some(())
                }
                _ => None,
            })
            .await;
    }
    let mut phones = devices
        .each_ref()
        .map(|d| Phone::new(d.handle.clone(), d.events.clone()));
    call_each_other(&mut phones, conversation(&bob), conversation(&ann)).await;
    // Nobody's servers could have listened in.
    for phone in &phones[..2] {
        let vouched = |e: &caelum_core::CallEvent| {
            let key = caelum_core::Voucher::Key(KeyTrust::Blind);
            matches!(e, caelum_core::CallEvent::Vouched { by, .. } if *by == key)
        };
        assert!(phone.events.iter().any(vouched), "{:?}", phone.events);
    }
    let [ann_app, bob_app, _] = &devices;
    calls_are_kept(&ann_app.handle, &ann_app.events, conversation(&bob)).await;
    calls_are_kept(&bob_app.handle, &bob_app.events, conversation(&ann)).await;
    // The archive has it all for a device that was not there.
    let new = Vireo::sign_in(&server, &bob);
    new.online().await;
    calls_are_kept(&new.handle, &new.events, conversation(&ann)).await;
    new.shutdown().await;
    for device in devices {
        device.shutdown().await;
    }
}
