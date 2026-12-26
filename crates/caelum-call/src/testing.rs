// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A microphone, speakers and a camera that are not there, and someone who
//! takes calls with them, for tests over real servers.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_channel::Receiver;
use caelum_core::{
    AccountHandle, AccountId, BackendEvent, CallCommand, CallEnd, CallEvent, CallId, CallOutcome,
    CallRecord, ConversationCommand, ConversationId, Message, MessageKind, TimelineEvent,
};

use crate::picture::{Camera, I420, Listen};
use crate::sound::{self, Io, Open, Opened};
use crate::{Call, Devices, Event, Group, GroupSetup, Network, Picture, Setup, View};

/// The loudest that the speakers played.
pub type Ears = Arc<Mutex<f32>>;

/// A microphone that hums, and speakers that listen for a hum.
struct Hum(Ears);

struct Humming(Arc<AtomicBool>);

impl Open for Humming {}

impl Drop for Humming {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl sound::Devices for Hum {
    fn open(&self, io: Arc<Io>) -> Opened {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, heard) = (stop.clone(), self.0.clone());
        std::thread::spawn(move || {
            let mut at = 0;
            while !stopped.load(Ordering::Relaxed) {
                io.heard((0..480).map(|i| ((at + i) as f32 * 0.05).sin() * 0.4));
                at += 480;
                let mut loudest = 0f32;
                io.play(480, |s| loudest = loudest.max(s.abs()));
                let mut heard = lock(&heard);
                *heard = heard.max(loudest);
                drop(heard);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Opened {
            open: Some(Box::new(Humming(stop))),
            problem: None,
        }
    }

    fn cancel_echo(&self) -> bool {
        true
    }
}

/// A camera that sees nothing but red.
struct Red;

impl Camera for Red {
    fn next(&mut self, _: Duration) -> Result<Option<I420>, String> {
        std::thread::sleep(Duration::from_millis(33));
        let bgra = [30, 30, 220, 255].repeat(1280 * 720);
        Ok(I420::from_bgra(1280, 720, &bgra).ok())
    }
}

/// A screen that is blue, and stays as it is. What it plays is louder than
/// [`Hum`].
struct Blue(u32, Option<Humming>);

impl Camera for Blue {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        if self.0 == 0 {
            std::thread::sleep(wait);
            return Ok(None);
        }
        self.0 -= 1;
        let bgra = [220, 30, 30, 255].repeat(1920 * 1080);
        Ok(I420::from_bgra(1920, 1080, &bgra).ok())
    }

    fn listen(&mut self, to: Listen) -> bool {
        let stop = Arc::new(AtomicBool::new(false));
        self.1 = Some(Humming(stop.clone()));
        std::thread::spawn(move || {
            let mut at = 0;
            while !stop.load(Ordering::Relaxed) {
                let piece = [0; 480].map(|_| {
                    at += 1;
                    (at as f32 * 0.03).sin() * 0.9
                });
                to(&piece);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        true
    }
}

/// Devices of a call that reaches only this machine.
pub fn devices(ears: Ears) -> Devices {
    Devices {
        sound: Arc::new(Hum(ears)),
        camera: Some(Arc::new(|| Ok(Box::new(Red)))),
        screen: Some(Arc::new(|| Ok(Some(Box::new(Blue(1, None)))))),
        network: Network::loopback(),
        relayed: false,
    }
}

/// Someone who calls and is called, between their account and the call, as
/// the UI is.
pub struct Phone {
    account: AccountHandle,
    /// What the account tells, for no one else to take meanwhile.
    tells: Receiver<(AccountId, BackendEvent)>,
    /// What it told about calls.
    pub events: Vec<CallEvent>,
    pub relayed: bool,
    pub id: Option<CallId>,
    /// It calls by the older kind of call.
    pub legacy: bool,
    /// This side called.
    calls: bool,
    camera: bool,
    screen: bool,
    call: Option<(Talk, Receiver<Event>)>,
    ears: Ears,
}

enum Talk {
    Two(Call),
    Group(Group),
}

impl Phone {
    pub fn new(account: AccountHandle, tells: Receiver<(AccountId, BackendEvent)>) -> Self {
        Self {
            account,
            tells,
            events: Vec::new(),
            relayed: false,
            id: None,
            legacy: false,
            calls: false,
            camera: false,
            screen: false,
            call: None,
            ears: Ears::default(),
        }
    }

    pub fn call(&mut self, conversation: ConversationId) {
        let call = CallId::generate();
        self.id = Some(call.clone());
        self.calls = true;
        self.account.send(CallCommand::Start {
            call,
            conversation,
            video: false,
            legacy: self.legacy,
        });
    }

    /// Takes what rings.
    pub fn accept(&mut self) {
        let call = self.id.clone().expect("a call rings");
        self.account.send(CallCommand::Accept(call));
    }

    pub fn set_camera(&mut self, on: bool) {
        match self.talk() {
            Talk::Two(call) => call.set_camera(on),
            Talk::Group(group) => group.set_camera(on),
        }
        self.camera = on;
        self.tell_sending();
    }

    pub fn set_screen(&mut self, on: bool) {
        match self.talk() {
            Talk::Two(call) => call.set_screen(on),
            Talk::Group(group) => group.set_screen(on),
        }
        self.screen = on;
        self.tell_sending();
    }

    fn talk(&self) -> &Talk {
        &self.call.as_ref().expect("a call").0
    }

    fn tell_sending(&self) {
        self.account.send(CallCommand::SetSending {
            call: self.id.clone().expect("a call"),
            sound: true,
            pictures: self.camera,
            screen: self.screen,
        });
    }

    /// Whether a screen can be shared beside the camera.
    pub fn shares_beside(&self) -> bool {
        let told = |e: &CallEvent| matches!(e, CallEvent::TakesScreen(_));
        matches!(self.talk(), Talk::Group(_)) || self.events.iter().any(told)
    }

    pub fn hang_up(&mut self) {
        self.call = None;
        (self.camera, self.screen) = (false, false);
        if let Some(call) = self.id.take() {
            self.account.send(CallCommand::HangUp {
                call,
                failed: false,
            });
        }
    }

    /// Whether the other side was heard.
    pub fn hears(&self) -> bool {
        *lock(&self.ears) > 0.1
    }

    /// Whether another side's camera was seen since this was last asked.
    pub fn sees(&self) -> bool {
        let views = match self.call.as_ref().map(|(call, _)| call) {
            Some(Talk::Two(call)) => vec![call.theirs().clone()],
            Some(Talk::Group(group)) => (group.people().into_iter())
                .filter_map(|p| p.view)
                .collect(),
            None => Vec::new(),
        };
        shows(&views, |p| p.bgra[2] > 190 && p.bgra[0] < 60)
    }

    /// The same of a screen that is not in the camera's place.
    pub fn sees_screen(&self) -> bool {
        let views = match self.call.as_ref().map(|(call, _)| call) {
            Some(Talk::Two(call)) => vec![call.their_screen().clone()],
            Some(Talk::Group(group)) => (group.people().into_iter())
                .filter(|p| p.screen)
                .filter_map(|p| p.view)
                .collect(),
            None => Vec::new(),
        };
        shows(&views, |p| p.bgra[0] > 190 && p.bgra[2] < 60)
    }

    /// Whether the other of two said last that camera and screen are on.
    pub fn knows_of_both(&self) -> bool {
        let told = self.events.iter().rev().find_map(|event| match event {
            CallEvent::Sending {
                pictures, screen, ..
            } => Some(*pictures && *screen),
            _ => None,
        });
        matches!(self.talk(), Talk::Group(_)) || told == Some(true)
    }

    /// Whether another side said that its camera is on.
    pub fn knows_of_a_camera(&self) -> bool {
        if let Some((Talk::Group(group), _)) = &self.call {
            return group.people().iter().any(|p| p.pictures);
        }
        let told = |e: &CallEvent| matches!(e, CallEvent::Sending { pictures: true, .. });
        self.events.iter().any(told)
    }

    /// How many others are in the group call.
    pub fn others(&self) -> usize {
        let told = self.events.iter().rev().find_map(|event| match event {
            CallEvent::Members { members, .. } => Some(members.len()),
            _ => None,
        });
        told.unwrap_or(1) - 1
    }

    /// Who is in the call that goes on in a conversation.
    pub fn ongoing(&self) -> Vec<String> {
        let told = self.events.iter().rev().find_map(|event| match event {
            CallEvent::Ongoing { names, .. } => Some(names.clone()),
            _ => None,
        });
        told.unwrap_or_default()
    }

    /// Forgets what was heard.
    pub fn stop_listening(&self) {
        *lock(&self.ears) = 0.;
    }

    /// Whether someone calls.
    pub fn rings(&self) -> bool {
        let last = self.events.iter().rev().find(|event| {
            matches!(
                event,
                CallEvent::Incoming(_)
                    | CallEvent::Connect { .. }
                    | CallEvent::Join { .. }
                    | CallEvent::Ended { .. }
            )
        });
        matches!(last, Some(CallEvent::Incoming(_)))
    }

    /// How the latest call ended, if it did.
    pub fn ended(&self) -> Option<&CallEnd> {
        self.events.iter().rev().find_map(|event| match event {
            CallEvent::Ended { reason, .. } => Some(reason),
            _ => None,
        })
    }

    /// Declines what rings.
    pub fn decline(&mut self) {
        let call = self.id.take().expect("a call rings");
        self.account.send(CallCommand::Decline(call));
    }

    /// Lets the account and the call do what they have to.
    fn work(&mut self) {
        while let Ok((_, event)) = self.tells.try_recv() {
            match event {
                BackendEvent::Call(event) => {
                    self.told(&event);
                    self.events.push(event);
                }
                BackendEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
        self.carry();
    }

    /// The account tells something about calls.
    fn told(&mut self, event: &CallEvent) {
        match event.clone() {
            CallEvent::Incoming(call) => self.id = Some(call.call),
            CallEvent::Connect { servers, .. } => {
                let (events, happens) = async_channel::unbounded();
                let setup = Setup {
                    servers,
                    offers: self.calls,
                    sound: true,
                    pictures: false,
                };
                let mut devices = devices(self.ears.clone());
                devices.relayed = self.relayed;
                let (call, running) = Call::new(devices, setup, events);
                tokio::spawn(running);
                self.call = Some((Talk::Two(call), happens));
            }
            CallEvent::Described { description, .. } => {
                self.two().describe(description);
            }
            CallEvent::Candidates { candidates, .. } => {
                self.two().add_candidates(candidates);
            }
            CallEvent::TakesScreen(_) => self.two().take_screen(),
            CallEvent::Join { room, .. } => self.group().join(room),
            CallEvent::Key { key, .. } => self.group().set_key(key),
            CallEvent::Ended { .. } => self.call = None,
            _ => {}
        }
    }

    fn two(&self) -> &Call {
        match &self.call {
            Some((Talk::Two(call), _)) => call,
            _ => panic!("no call between two"),
        }
    }

    fn group(&mut self) -> &Group {
        let (talk, _) = self.call.get_or_insert_with(|| {
            let (events, happens) = async_channel::unbounded();
            let setup = GroupSetup {
                sound: true,
                pictures: false,
            };
            let (group, running) = Group::new(devices(self.ears.clone()), setup, events);
            tokio::spawn(running);
            (Talk::Group(group), happens)
        });
        match talk {
            Talk::Group(group) => group,
            Talk::Two(_) => panic!("a call between two"),
        }
    }

    /// Tells the account what the call has for the other side.
    fn carry(&mut self) {
        while let Some(event) = self.call.as_ref().and_then(|(_, h)| h.try_recv().ok()) {
            let call = self.id.clone().expect("a call");
            match event {
                Event::Description(description) => {
                    self.account
                        .send(CallCommand::Describe { call, description });
                }
                Event::Candidates { candidates, last } => {
                    self.account.send(CallCommand::Candidates {
                        call,
                        candidates,
                        last,
                    });
                }
                Event::Ended(Some(why)) => panic!("the call broke: {why}"),
                _ => {}
            }
        }
    }
}

/// Whether one of the views has a new picture that looks like this.
fn shows(views: &[Arc<View>], like: impl Fn(&Picture) -> bool) -> bool {
    // All are taken, so that none is left for the next time.
    let pictures = views.iter().filter_map(|view| view.take());
    pictures.filter(like).count() > 0
}

/// Lets everyone go on until `done`.
pub async fn until(what: &str, phones: &mut [Phone], mut done: impl FnMut(&[Phone]) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        phones.iter_mut().for_each(Phone::work);
        if done(phones) {
            return;
        }
        if tokio::time::Instant::now() > deadline {
            let seen: Vec<_> = phones.iter().map(|p| &p.events).collect();
            panic!("timed out waiting for {what}; saw {seen:#?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Has the first of three phones call the person with the other two, talk
/// and show pictures with one of them, and be called back in vain.
pub async fn call_each_other(phones: &mut [Phone; 3], bob: ConversationId, ann: ConversationId) {
    // Everything through the server's relay.
    phones[0].relayed = true;
    phones[0].call(bob);
    until("ringing", phones, |p| p[1].rings() && p[2].rings()).await;
    phones[1].accept();
    until("talking", phones, |p| p[0].hears() && p[1].hears()).await;
    until("the other device to stop ringing", phones, |p| {
        p[2].ended() == Some(&CallEnd::Elsewhere)
    })
    .await;
    // Whoever was called turns a camera on.
    phones[1].set_camera(true);
    until("a picture", phones, |p| p[0].sees()).await;
    until("word of the camera", phones, |p| p[0].knows_of_a_camera()).await;
    // And shares a screen beside it.
    until("word of screens", phones, |p| p[1].shares_beside()).await;
    phones[1].set_screen(true);
    until("a screen", phones, |p| p[0].sees_screen()).await;
    until("word of both", phones, |p| p[0].knows_of_both()).await;
    phones[0].hang_up();
    until("the end", phones, |p| {
        p[1].ended() == Some(&CallEnd::HungUp)
    })
    .await;

    // The other way round, and declined.
    phones[1].call(ann);
    until("ringing back", phones, |p| p[0].rings()).await;
    phones[0].decline();
    until("no", phones, |p| p[1].ended() == Some(&CallEnd::Declined)).await;
}

/// Opens a conversation after [`call_each_other`] and waits until it says how
/// the two calls went.
pub async fn calls_are_kept(
    account: &AccountHandle,
    events: &Receiver<(AccountId, BackendEvent)>,
    conversation: ConversationId,
) {
    let mut shown: BTreeMap<String, Message> = BTreeMap::new();
    // It may be open already, and say nothing new.
    account.send(ConversationCommand::CloseConversation(conversation.clone()));
    account.send(ConversationCommand::OpenConversation(conversation.clone()));
    // It may start with only the newest events, after the first call.
    let older = || account.send(ConversationCommand::LoadOlder(conversation.clone()));
    older();
    let kept = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let (_, event) = events.recv().await.expect("the account goes on");
            let messages = match event {
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: of,
                    messages,
                }) if of == conversation => {
                    shown.clear();
                    messages
                }
                BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                    conversation: of,
                    messages,
                }) if of == conversation => messages,
                BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                    conversation: of,
                    error: None,
                    ..
                }) if of == conversation => {
                    older();
                    continue;
                }
                _ => continue,
            };
            shown.extend(messages.into_iter().map(|m| (m.id.clone(), m)));
            let mut calls: Vec<(i64, CallRecord)> = shown
                .values()
                .filter_map(|m| match m.kind {
                    MessageKind::Call(call) => Some((m.timestamp_ms, call)),
                    _ => None,
                })
                .collect();
            calls.sort_by_key(|(at, _)| *at);
            let outcomes: Vec<CallOutcome> = calls.iter().map(|(_, c)| c.outcome).collect();
            if matches!(
                outcomes[..],
                [
                    CallOutcome::Taken { lasted: Some(1..) },
                    CallOutcome::Declined
                ]
            ) {
                return;
            }
        }
    });
    let kept = kept.await;
    let shown: Vec<_> = shown.values().map(|m| (&m.body, m.kind)).collect();
    assert!(kept.is_ok(), "the calls are not kept: {shown:#?}");
}
