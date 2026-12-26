// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Group calls through a real LiveKit server (see scripts/test-live.sh).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use caelum_call::testing::{Ears, devices};
use caelum_call::{CallKey, Event, Group, GroupSetup, MediaRoom, Picture};
use hmac::{Hmac, KeyInit as _, Mac as _};

struct Someone {
    name: &'static str,
    group: Group,
    happens: async_channel::Receiver<Event>,
    events: Vec<Event>,
    ears: Ears,
}

fn token(room: &str, identity: &str) -> String {
    let encode = |part: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(part);
    let expires = caelum_core::now_ms() / 1000 + 3600;
    let key = std::env::var("CAELUM_TEST_LIVEKIT_KEY").expect("CAELUM_TEST_LIVEKIT_KEY");
    let claims = format!(
        r#"{{"iss":"{key}","sub":"{identity}","exp":{expires},"video":{{"roomJoin":true,"room":"{room}"}}}}"#
    );
    let signed = format!(
        "{}.{}",
        encode(br#"{"alg":"HS256","typ":"JWT"}"#),
        encode(claims.as_bytes())
    );
    let secret = std::env::var("CAELUM_TEST_LIVEKIT_SECRET").expect("CAELUM_TEST_LIVEKIT_SECRET");
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(signed.as_bytes());
    format!("{signed}.{}", encode(&mac.finalize().into_bytes()))
}

impl Someone {
    fn join(name: &'static str, room: &str, pictures: bool, encrypted: bool) -> Self {
        let ears: Ears = Arc::default();
        let (events, happens) = async_channel::unbounded();
        let setup = GroupSetup {
            sound: true,
            pictures,
        };
        let (group, running) = Group::new(devices(ears.clone()), setup, events);
        tokio::spawn(running);
        group.join(MediaRoom {
            id: "the server".into(),
            url: std::env::var("CAELUM_TEST_LIVEKIT").expect("CAELUM_TEST_LIVEKIT"),
            token: token(room, name),
            sends: true,
            encrypted,
        });
        Self {
            name,
            group,
            happens,
            events: Vec::new(),
            ears,
        }
    }

    fn know(&self, whose: &str, key: u8) {
        self.group.set_key(CallKey {
            identity: whose.into(),
            own: whose == self.name,
            index: 1,
            key: vec![key; 32],
        });
    }

    fn hears(&self) -> bool {
        *self.ears.lock().unwrap() > 0.1
    }

    fn picture(&self, whom: &str) -> Option<Picture> {
        let people = self.group.people();
        let person = people.iter().find(|p| p.identity == whom)?;
        person.view.as_ref()?.take()
    }

    /// Whether they see their camera, which sees red.
    fn sees(&self, whom: &str) -> bool {
        self.picture(whom)
            .is_some_and(|p| p.bgra[2] > 190 && p.bgra[0] < 60)
    }

    /// Whether they see their screen, which is blue.
    fn sees_screen(&self, whom: &str) -> bool {
        let people = self.group.people();
        people.iter().any(|p| p.identity == whom && p.screen)
            && self
                .picture(whom)
                .is_some_and(|p| p.bgra[0] > 190 && p.bgra[2] < 60)
    }
}

async fn until(what: &str, people: &mut [Someone], mut done: impl FnMut(&[Someone]) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while !done(people) {
        for one in people.iter_mut() {
            while let Ok(event) = one.happens.try_recv() {
                assert!(!matches!(event, Event::Ended(Some(_))), "{event:?}");
                one.events.push(event);
            }
        }
        if tokio::time::Instant::now() > deadline {
            let seen: Vec<_> = people.iter().map(|p| (p.name, &p.events)).collect();
            panic!("timed out waiting for {what}; saw {seen:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn a_room() -> String {
    format!("room-{}", caelum_core::CallId::generate())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit server"]
async fn three_people_talk_and_only_those_with_the_key_understand() {
    let _ = env_logger::builder().is_test(true).try_init();
    let room = a_room();
    let mut people = [
        Someone::join("ann", &room, false, true),
        Someone::join("bo", &room, true, true),
        Someone::join("eve", &room, false, true),
    ];
    for one in &people[..2] {
        one.know("ann", 1);
        one.know("bo", 2);
    }
    // Eve has a key of another time.
    people[2].know("bo", 9);
    until("ann and bo to talk", &mut people, |p| {
        p[0].hears() && p[1].hears()
    })
    .await;
    until("bo's picture", &mut people, |p| p[0].sees("bo")).await;
    until("everyone", &mut people, |p| {
        p.iter().all(|p| p.group.people().len() == 2)
    })
    .await;
    assert!(!people[2].hears());
    assert!(!people[2].sees("bo"));

    // A camera that comes on during the call, a microphone that goes off.
    people[0].group.set_camera(true);
    people[1].group.set_sound(false);
    until("ann's picture", &mut people, |p| p[1].sees("ann")).await;
    until("bo's silence", &mut people, |p| {
        let people = p[0].group.people();
        people.iter().any(|p| p.identity == "bo" && p.muted)
    })
    .await;
    people[1].group.set_camera(false);
    until("no more of bo's pictures", &mut people, |p| {
        let people = p[0].group.people();
        people.iter().any(|p| p.identity == "bo" && !p.pictures)
    })
    .await;

    // Who leaves is gone at once.
    let mut people = Vec::from(people);
    drop(people.remove(1));
    until("bo to be gone", &mut people, |p| {
        p[0].group.people().iter().all(|p| p.identity != "bo")
    })
    .await;
}

/// The camera goes out in several sizes, of which the server passes on the
/// one that each picture is shown in.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit server"]
async fn who_sees_more_people_gets_smaller_pictures() {
    let _ = env_logger::builder().is_test(true).try_init();
    let room = a_room();
    let mut people = [
        Someone::join("ann", &room, false, true),
        Someone::join("bo", &room, true, true),
        Someone::join("cy", &room, false, true),
    ];
    for one in &people {
        for (whose, key) in [("ann", 1), ("bo", 2), ("cy", 3)] {
            one.know(whose, key);
        }
    }
    let width = |of: &Someone, whom| of.picture(whom).map(|p| p.width);
    until("a large picture of bo", &mut people, |p| {
        width(&p[0], "bo") == Some(1280)
    })
    .await;
    people[2].group.set_camera(true);
    until("a smaller one of each", &mut people, |p| {
        width(&p[0], "bo") == Some(640) && width(&p[0], "cy").is_some_and(|w| w <= 640)
    })
    .await;
}

/// Someone who is muted shares a screen besides their camera, which stands
/// still but plays something, and then no longer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit server"]
async fn a_screen_shows_instead_of_who_shares_it() {
    let _ = env_logger::builder().is_test(true).try_init();
    let room = a_room();
    let mut people = vec![
        Someone::join("ann", &room, true, true),
        Someone::join("bo", &room, false, true),
    ];
    for one in &people {
        one.know("ann", 1);
        one.know("bo", 2);
    }
    until("ann's camera", &mut people, |p| p[1].sees("ann")).await;
    let muted = |of: &Someone| {
        let people = of.group.people();
        people.iter().any(|p| p.identity == "ann" && p.muted)
    };
    people[0].group.set_sound(false);
    until("ann's silence", &mut people, |p| muted(&p[1])).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    *people[1].ears.lock().unwrap() = 0.;
    people[0].group.set_screen(true);
    until("ann's screen", &mut people, |p| p[1].sees_screen("ann")).await;
    until("what ann's screen plays", &mut people, |p| p[1].hears()).await;
    assert!(muted(&people[1]), "that is not their voice");
    assert!(people[0].events.contains(&Event::Screen(Ok(true))));
    // Who comes later sees it too, though it does not change.
    people.push(Someone::join("cy", &room, false, true));
    people[2].know("ann", 1);
    people[2].know("cy", 3);
    until("ann's screen for cy", &mut people, |p| {
        p[2].sees_screen("ann")
    })
    .await;
    people[0].group.set_screen(false);
    until("ann's camera again", &mut people, |p| {
        p[1].sees("ann") && p[2].sees("ann")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit server"]
async fn who_joins_late_hears_and_sees_too() {
    let _ = env_logger::builder().is_test(true).try_init();
    let room = a_room();
    let mut people = vec![Someone::join("ann", &room, true, false)];
    until("ann to be there", &mut people, |p| {
        p[0].events.contains(&Event::Connected)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    people.push(Someone::join("bo", &room, false, false));
    until("bo to hear and see ann", &mut people, |p| {
        p[1].hears() && p[1].sees("ann")
    })
    .await;
    assert!(people[1].events.contains(&Event::Connected));
}
