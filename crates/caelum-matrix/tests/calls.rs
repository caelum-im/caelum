// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls between accounts of a real homeserver, with sound and pictures.
//!
//! They need the servers `scripts/test-live.sh matrix` starts, so they are
//! ignored by default.

// matrix-sdk's nested futures exceed the default limit.
#![recursion_limit = "256"]

mod common;

use std::time::Duration;

use caelum_call::testing::{Phone, call_each_other, calls_are_kept, until};
use caelum_core::{
    AccountCommand, AccountId, BackendEvent, CallEvent, ConversationCommand, ConversationId,
    LoginRequest, MessageCommand, Protocol, RoomCommand, RoomEvent, StartMode,
};
use common::{Anemo, login};

const PASSWORD: &str = "anemo-test-password";

/// Someone signed in.
struct Person {
    anemo: Anemo,
    user: String,
    _dir: tempfile::TempDir,
}

impl Person {
    /// Signs in as `user`, who is new if `register`.
    async fn sign_in(user: &str, register: bool) -> Self {
        let server = std::env::var("CAELUM_TEST_HOMESERVER")
            .expect("set CAELUM_TEST_HOMESERVER to a homeserver with open registration");
        Self::sign_in_at(&server, user, register).await
    }

    async fn sign_in_at(server: &str, user: &str, register: bool) -> Self {
        let _ = env_logger::builder().is_test(true).try_init();
        let dir = tempfile::tempdir().unwrap();
        let mode = StartMode::Login(LoginRequest {
            password: PASSWORD.into(),
            register,
            ..login(server, user)
        });
        let account = AccountId::generate(Protocol::Matrix);
        let anemo = Anemo::start(dir.path(), account, mode, false);
        let user = anemo
            .expect("signing in", |e| match e {
                BackendEvent::LoggedIn { user_id } => Some(user_id.clone()),
                _ => None,
            })
            .await;
        Self {
            anemo,
            user,
            _dir: dir,
        }
    }

    fn phone(&self) -> Phone {
        Phone::new(self.anemo.handle.clone(), self.anemo.events.clone())
    }
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}{nanos:x}")
}

/// An encrypted chat between two.
async fn chat(ann: &Person, bob: &Person) -> ConversationId {
    ann.anemo
        .handle
        .send(AccountCommand::AddContact(bob.user.clone()));
    let room = ann
        .anemo
        .expect("the new chat", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        })
        .await;
    join(bob, &room).await;
    room
}

/// Waits until a device that just signed in reads what `writer` sends to
/// `room`. Before `writer` knows its keys it cannot, and what rings is
/// encrypted as well.
async fn reads(device: &Person, writer: &Person, room: &ConversationId) {
    for n in 0..20 {
        let text = format!("hello {n}");
        writer.anemo.handle.send(MessageCommand::SendText {
            conversation: room.clone(),
            body: text.clone(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        });
        let read = device.anemo.expect("a message it can read", |e| match e {
            BackendEvent::Room(RoomEvent::ConversationsReset(list)) => list
                .iter()
                .filter(|c| c.id == *room)
                .filter_map(|c| c.last_message.as_ref())
                .any(|last| last.contains(&text))
                .then_some(()),
            _ => None,
        });
        if tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .is_ok()
        {
            return;
        }
    }
    panic!("the new device reads nothing");
}

async fn join(person: &Person, room: &ConversationId) {
    let invited = |e: &BackendEvent, invited: bool| match e {
        BackendEvent::Room(RoomEvent::ConversationsReset(list)) => list
            .iter()
            .any(|c| c.id == *room && c.invite.is_some() == invited)
            .then_some(()),
        _ => None,
    };
    person
        .anemo
        .expect("the invitation", |e| invited(e, true))
        .await;
    person.anemo.handle.send(ConversationCommand::AnswerInvite {
        conversation: room.clone(),
        accept: true,
    });
    person.anemo.expect("joining", |e| invited(e, false)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a homeserver"]
async fn two_people_call_each_other() {
    let ann = Person::sign_in(&unique("ann"), true).await;
    let name = unique("bob");
    let bob = Person::sign_in(&name, true).await;
    let room = chat(&ann, &bob).await;
    // Bob's other device rings as well.
    let laptop = Person::sign_in(&name, false).await;
    reads(&laptop, &ann, &room).await;
    let mut phones = [ann.phone(), bob.phone(), laptop.phone()];
    phones.iter_mut().for_each(|phone| phone.legacy = true);
    call_each_other(&mut phones, room.clone(), room.clone()).await;
    for person in [&ann, &bob, &laptop] {
        calls_are_kept(&person.anemo.handle, &person.anemo.events, room.clone()).await;
    }
    for person in [ann, bob, laptop] {
        person.anemo.stop().await;
    }
}

/// Homeservers with a media server: they give out tokens for it themselves,
/// or have a service that does.
fn with_media_servers() -> Vec<String> {
    let servers = std::env::var("CAELUM_TEST_RTC_HOMESERVERS")
        .expect("set CAELUM_TEST_RTC_HOMESERVERS to homeservers with a media server");
    servers.split_whitespace().map(ToOwned::to_owned).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a homeserver with a media server"]
async fn two_people_call_each_other_through_a_media_server() {
    for server in with_media_servers() {
        let ann = Person::sign_in_at(&server, &unique("ann"), true).await;
        let name = unique("bob");
        let bob = Person::sign_in_at(&server, &name, true).await;
        let room = chat(&ann, &bob).await;
        let laptop = Person::sign_in_at(&server, &name, false).await;
        reads(&laptop, &ann, &room).await;
        let mut phones = [ann.phone(), bob.phone(), laptop.phone()];
        call_each_other(&mut phones, room.clone(), room.clone()).await;
        for person in [&ann, &bob, &laptop] {
            calls_are_kept(&person.anemo.handle, &person.anemo.events, room.clone()).await;
        }
        for phone in &phones {
            let direct = |e: &CallEvent| matches!(e, CallEvent::Connect { .. });
            assert!(!phone.events.iter().any(direct));
        }
        for person in [ann, bob, laptop] {
            person.anemo.stop().await;
        }
    }
}

/// Another app of `user`, which says with sticky events alone that it is in
/// the call of a room.
struct Other {
    http: reqwest::Client,
    server: String,
    token: String,
    user: String,
    device: String,
}

impl Other {
    async fn sign_in(server: &str, user: &str) -> Self {
        let http = reqwest::Client::new();
        let login = serde_json::json!({
            "type": "m.login.password", "password": PASSWORD,
            "identifier": { "type": "m.id.user", "user": user },
        });
        let answer = http
            .post(format!("{server}/_matrix/client/v3/login"))
            .body(login.to_string());
        let answer = answer.send().await.unwrap().error_for_status().unwrap();
        let answer: serde_json::Value = answer.json().await.unwrap();
        Self {
            http,
            server: server.to_owned(),
            token: answer["access_token"].as_str().unwrap().to_owned(),
            user: user.to_owned(),
            device: answer["device_id"].as_str().unwrap().to_owned(),
        }
    }

    async fn says(&self, room: &ConversationId, membership: &str) {
        let content = serde_json::json!({
            "slot_id": "m.call#ROOM",
            "application": { "type": "m.call", "m.call.intent": "audio" },
            "member": {
                "id": self.device, "user_id": self.user, "device_id": self.device,
                "membership": membership,
            },
            "transports": {
                "published": [{ "type": "m.livekit", "url": "wss://sfu.example.org" }],
                "can_subscribe": ["m.livekit"],
            },
            "msc4354_sticky_key": self.device,
        });
        let (server, transaction) = (&self.server, unique("sticky"));
        let room = room.0.replace('!', "%21").replace(':', "%3A");
        let lasts = "org.matrix.msc4354.sticky_duration_ms=600000";
        let path = format!("rooms/{room}/send/m.rtc.member/{transaction}?{lasts}");
        let sent = self
            .http
            .put(format!("{server}/_matrix/client/v3/{path}"))
            .bearer_auth(&self.token)
            .body(content.to_string());
        let sent = sent.send().await.unwrap();
        assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a homeserver with a media server"]
async fn who_says_so_with_sticky_events_is_in_the_call() {
    for server in with_media_servers() {
        let ann = Person::sign_in_at(&server, &unique("ann"), true).await;
        let bob = Person::sign_in_at(&server, &unique("bob"), true).await;
        let room = chat(&ann, &bob).await;
        let other = Other::sign_in(&server, &bob.user).await;
        let there = |wanted: usize| {
            let room = room.clone();
            move |e: &BackendEvent| match e {
                BackendEvent::Call(CallEvent::Ongoing {
                    conversation,
                    names,
                }) if *conversation == room && names.len() == wanted => Some(()),
                _ => None,
            }
        };
        other.says(&room, "join").await;
        ann.anemo.expect("word of the call", there(1)).await;
        other.says(&room, "leave").await;
        ann.anemo.expect("the end of it", there(0)).await;
        for person in [ann, bob] {
            person.anemo.stop().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a homeserver with a media server"]
async fn a_group_talks() {
    for server in with_media_servers() {
        let ann = Person::sign_in_at(&server, &unique("ann"), true).await;
        let bob = Person::sign_in_at(&server, &unique("bob"), true).await;
        // Cat's app can stop from one moment to the next.
        let app = tokio::runtime::Runtime::new().unwrap();
        let at = server.clone();
        let cat = app.spawn(async move { Person::sign_in_at(&at, &unique("cat"), true).await });
        let cat = cat.await.unwrap();
        ann.anemo.handle.send(RoomCommand::CreateRoom {
            name: "Friends".into(),
            private: true,
            invite: vec![bob.user.clone(), cat.user.clone()],
            space: None,
        });
        let ready = |e: &BackendEvent| match e {
            BackendEvent::Room(RoomEvent::ConversationReady(id)) => Some(id.clone()),
            _ => None,
        };
        let room = ann.anemo.expect("the new room", ready).await;
        join(&bob, &room).await;
        join(&cat, &room).await;

        let mut phones = [ann.phone(), bob.phone(), cat.phone()];
        phones[0].call(room.clone());
        until("word of the call", &mut phones, |p| {
            p.iter().all(|p| p.ongoing().len() == 1)
        })
        .await;
        // Groups are told, but do not ring.
        assert!(!phones[1].rings());
        phones[1].call(room.clone());
        until("two to talk", &mut phones, |p| p[0].hears() && p[1].hears()).await;
        phones[1].set_camera(true);
        phones[2].call(room.clone());
        until("three to talk", &mut phones, |p| {
            p.iter().all(|p| p.others() == 2) && p[2].hears()
        })
        .await;
        until("the picture", &mut phones, |p| p[2].sees()).await;

        phones[0].hang_up();
        until("ann to leave", &mut phones, |p| {
            p[1].others() == 1 && p[2].others() == 1 && p[0].ongoing().len() == 2
        })
        .await;
        // The others go on, with new keys.
        phones.iter().for_each(Phone::stop_listening);
        until("those who are left", &mut phones, |p| {
            p[1].hears() && p[2].hears()
        })
        .await;
        assert_eq!(phones[1].ended(), None);
        // Someone whose device is gone is not in the call for ever.
        app.shutdown_background();
        until("cat to be gone", &mut phones, |p| p[1].others() == 0).await;
        assert_eq!(phones[1].ended(), None);
        for person in [ann, bob] {
            person.anemo.stop().await;
        }
    }
}
